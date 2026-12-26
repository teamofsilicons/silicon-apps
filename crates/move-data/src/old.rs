//! The old database. It is copied to a private scratch folder first and only
//! the copy is opened, because opening a SQLite database can write next to it
//! (the `-wal` and `-shm` files), even for reading.

use crate::{
    tables::{Kind, Later, TABLES, Table},
    value::{Value, row_name},
};
use anyhow::{Context as _, Result, bail};
use rusqlite::{Connection, types::ValueRef};
use sha2::{Digest as _, Sha256};
use std::{
    fs::File,
    io::{Read as _, Write as _},
    path::{Path, PathBuf},
};

/// The database file, the changes not merged into it yet, and an unfinished change.
const PARTS: [&str; 3] = ["", "-wal", "-journal"];

pub struct Old {
    file: PathBuf,
    /// SHA-256 of each part when it was copied, or `None` when there was none.
    parts: [Option<String>; 3],
    connection: Connection,
    tables: Vec<Found>,
    pub notes: Vec<String>,
    _scratch: tempfile::TempDir,
}
/// How to read one table, or `None` when the old database is too old to have it.
struct Found {
    table: &'static Table,
    select: Option<String>,
}

fn part(file: &Path, ending: &str) -> PathBuf {
    let mut name = file.as_os_str().to_owned();
    name.push(ending);
    name.into()
}
/// SHA-256 of a file, written to `copy` on the way. `None` when there is no file.
fn read_part(path: &Path, mut copy: Option<&mut File>) -> Result<Option<String>> {
    let mut file = match File::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e).with_context(|| format!("cannot read {}", path.display())),
    };
    let mut hash = Sha256::new();
    let mut buffer = vec![0; 1024 * 1024];
    loop {
        let n = file
            .read(&mut buffer)
            .with_context(|| format!("cannot read {}", path.display()))?;
        if n == 0 {
            return Ok(Some(hex::encode(hash.finalize())));
        }
        hash.update(&buffer[..n]);
        if let Some(copy) = &mut copy {
            copy.write_all(&buffer[..n])
                .context("cannot write the scratch copy of the old database (see TMPDIR)")?;
        }
    }
}

impl Old {
    pub fn open(file: &Path) -> Result<Self> {
        let scratch = tempfile::Builder::new()
            .prefix("apps-move-data-")
            .tempdir()
            .context("cannot create a scratch folder (see TMPDIR)")?;
        let copy = scratch.path().join("apps.sqlite");
        let mut parts = [None, None, None];
        let mut notes = vec![];
        for (index, ending) in PARTS.iter().enumerate() {
            let from = part(file, ending);
            if !from.exists() {
                continue;
            }
            let mut to = File::create_new(part(&copy, ending))
                .context("cannot write the scratch copy of the old database (see TMPDIR)")?;
            parts[index] = read_part(&from, Some(&mut to))?;
            if index > 0 {
                notes.push(format!(
                    "{} is there: the old server still runs or was not stopped cleanly. Its changes are included.",
                    from.display()
                ));
            }
        }
        if parts[0].is_none() {
            bail!("there is no database at {}", file.display());
        }
        let connection = Connection::open(&copy).context("cannot open the old database")?;
        connection
            .execute_batch("PRAGMA query_only=ON; BEGIN;")
            .context("cannot read the old database")?;
        let mut old = Self {
            file: file.into(),
            parts,
            connection,
            tables: vec![],
            notes,
            _scratch: scratch,
        };
        old.check_unchanged()?;
        old.check_health()?;
        old.find_tables()?;
        Ok(old)
    }
    /// The SHA-256 of the database file, or `None` when it has changes next to it.
    pub fn database_sha256(&self) -> Option<&str> {
        match &self.parts {
            [Some(sha256), None, None] => Some(sha256),
            _ => None,
        }
    }
    /// The old database must be the same from the first to the last moment.
    pub fn check_unchanged(&self) -> Result<()> {
        for (ending, before) in PARTS.iter().zip(&self.parts) {
            if read_part(&part(&self.file, ending), None)? != *before {
                bail!(
                    "{} changed while it was read. Stop the old server, or use a backup copy, and start again",
                    self.file.display()
                );
            }
        }
        Ok(())
    }
    fn check_health(&self) -> Result<()> {
        let found: String = self
            .connection
            .query_row("PRAGMA integrity_check(1)", [], |r| r.get(0))
            .context("the old database cannot be checked")?;
        if found != "ok" {
            bail!("the old database is damaged: {found}");
        }
        let mut broken = self.connection.prepare("PRAGMA foreign_key_check")?;
        let mut rows = broken.query([])?;
        if let Some(row) = rows.next()? {
            let (table, id, parent): (String, Option<i64>, String) =
                (row.get(0)?, row.get(1)?, row.get(2)?);
            bail!(
                "the old database is damaged: table {table}, rowid {} points to a row of {parent} that does not exist",
                id.map_or("?".into(), |id| id.to_string())
            );
        }
        Ok(())
    }
    fn find_tables(&mut self) -> Result<()> {
        let names: Vec<String> = self
            .connection
            .prepare("SELECT name FROM sqlite_schema WHERE type='table' ORDER BY name")?
            .query_map([], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        for name in &names {
            if !name.starts_with("sqlite_") && !TABLES.iter().any(|t| t.name == name) {
                bail!("the old database has a table that this program does not know: {name}");
            }
        }
        for table in TABLES {
            if !names.iter().any(|name| name == table.name) {
                if table.name == "catalog" {
                    bail!("the old database has no catalog, so it is not from Silicon Apps");
                }
                self.notes.push(format!(
                    "The old database has no table {}, so it counts as empty.",
                    table.name
                ));
                self.tables.push(Found {
                    table,
                    select: None,
                });
                continue;
            }
            // table_xinfo also names generated and hidden columns.
            let columns: Vec<String> = self
                .connection
                .prepare("SELECT name FROM pragma_table_xinfo(?1)")?
                .query_map([table.name], |r| r.get(0))?
                .collect::<rusqlite::Result<_>>()?;
            for column in &columns {
                if !table.columns.iter().any(|c| c.name == column) {
                    bail!(
                        "table {} has a column that this program does not know: {column}",
                        table.name
                    );
                }
            }
            let mut select = vec![];
            for column in table.columns {
                select.push(if columns.iter().any(|name| name == column.name) {
                    format!("\"{}\"", column.name)
                } else {
                    let (value, words) = match column.later {
                        Some(Later::Null) => ("NULL", "no value"),
                        Some(Later::EmptyText) => ("''", "an empty text"),
                        None => bail!("table {} has no column {}", table.name, column.name),
                    };
                    self.notes.push(format!(
                        "Table {} has no column {} yet. Its rows get {words}, as the old server did.",
                        table.name, column.name
                    ));
                    value.into()
                });
            }
            let key: Vec<_> = table.columns[..table.key]
                .iter()
                .map(|c| format!("\"{}\"", c.name))
                .collect();
            self.tables.push(Found {
                table,
                select: Some(format!(
                    "SELECT {} FROM \"{}\" ORDER BY {}",
                    select.join(","),
                    table.name,
                    key.join(",")
                )),
            });
        }
        Ok(())
    }
    pub fn statement(&self, table: &'static Table) -> Result<Statement<'_>> {
        let found = self.tables.iter().find(|f| f.table.name == table.name);
        Ok(Statement {
            table,
            statement: found
                .and_then(|f| f.select.as_deref())
                .map(|sql| self.connection.prepare(sql))
                .transpose()?,
        })
    }
    /// Every row of a small table.
    pub fn all(&self, table: &'static Table) -> Result<Vec<Vec<Value>>> {
        let mut statement = self.statement(table)?;
        let mut rows = statement.rows()?;
        let mut all = vec![];
        while let Some(row) = rows.next()? {
            all.push(row);
        }
        Ok(all)
    }
    /// The highest event number ever given, also when that event is gone.
    pub fn last_event_number(&self) -> Result<i64> {
        let counter: bool = self.connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='sqlite_sequence')",
            [],
            |r| r.get(0),
        )?;
        let mut last = 0;
        if counter {
            last = self.connection.query_row(
                "SELECT coalesce(max(seq),0) FROM sqlite_sequence WHERE name='events'",
                [],
                |r| r.get(0),
            )?;
        }
        if self
            .tables
            .iter()
            .any(|f| f.table.name == "events" && f.select.is_some())
        {
            last = last.max(self.connection.query_row(
                "SELECT coalesce(max(seq),0) FROM events",
                [],
                |r| r.get(0),
            )?);
        }
        Ok(last)
    }
}

pub struct Statement<'a> {
    table: &'static Table,
    statement: Option<rusqlite::Statement<'a>>,
}
impl Statement<'_> {
    pub fn rows(&mut self) -> Result<Rows<'_>> {
        Ok(Rows {
            table: self.table,
            rows: self.statement.as_mut().map(|s| s.query([])).transpose()?,
            place: 0,
        })
    }
}
/// The rows of one table in key order, each value checked and unchanged.
pub struct Rows<'a> {
    table: &'static Table,
    rows: Option<rusqlite::Rows<'a>>,
    place: u64,
}
impl Rows<'_> {
    pub fn next(&mut self) -> Result<Option<Vec<Value>>> {
        let Some(row) = self.rows.as_mut().map(|r| r.next()).transpose()?.flatten() else {
            return Ok(None);
        };
        self.place += 1;
        let mut values = Vec::with_capacity(self.table.columns.len());
        for (index, column) in self.table.columns.iter().enumerate() {
            let value = match (row.get_ref(index)?, column.kind) {
                (ValueRef::Null, _) => Ok(Value::Null),
                (ValueRef::Integer(v), Kind::Integer) => Ok(Value::Integer(v)),
                (ValueRef::Blob(v), Kind::Blob) => Ok(Value::Blob(v.into())),
                (ValueRef::Text(v), Kind::Text) => match std::str::from_utf8(v) {
                    Ok(v) if v.contains('\0') => {
                        Err("has a NUL character, which Postgres cannot hold".into())
                    }
                    Ok(v) => Ok(Value::Text(v.into())),
                    Err(_) => Err("is not valid UTF-8, which Postgres cannot hold".into()),
                },
                (other, kind) => Err(format!(
                    "holds a value of type {}, not {kind:?}",
                    other.data_type()
                )),
            };
            values.push(match value {
                Ok(value) => value,
                Err(problem) => {
                    let known = &values[..values.len().min(self.table.key)];
                    let row = if known.len() == self.table.key {
                        row_name(self.table, known, self.place)
                    } else {
                        format!(
                            "table {}, row number {} in key order",
                            self.table.name, self.place
                        )
                    };
                    bail!(
                        "{row}: column {} {problem}. Nothing was changed",
                        column.name
                    );
                }
            });
        }
        Ok(Some(values))
    }
}
