//! The new database: copy rows in, and compare them with the old ones.

use crate::{
    old::Old,
    tables::{Kind, TABLES, Table},
    value::{Checksum, Value, row_name},
};
use anyhow::{Result, anyhow, bail};
use futures_util::TryStreamExt as _;
use silicon_apps_storage::database;
use sqlx::{AssertSqlSafe, PgConnection, Row as _, postgres::PgRow};

/// Rows go over in groups of about this size. A larger row goes alone.
const GROUP_BYTES: usize = 8 * 1024 * 1024;
const GROUP_ROWS: usize = 1000;
/// What `migrate` puts into the catalog.
const EMPTY_CATALOG: &str = r#"{"apps":{},"invites":[],"reports":[]}"#;

/// One table after both sides were read and found the same.
pub struct Same {
    pub name: String,
    pub old: u64,
    pub new: u64,
    pub checksum: String,
}

/// Postgres can quote a value in its message, so only its code and the names
/// of the table and rule are shown.
pub fn postgres(error: sqlx::Error) -> anyhow::Error {
    let sqlx::Error::Database(e) = &error else {
        return match error {
            sqlx::Error::Io(e) => anyhow!("Postgres does not answer: {e}"),
            sqlx::Error::PoolTimedOut => anyhow!("Postgres does not answer"),
            sqlx::Error::Configuration(_) => anyhow!("DATABASE_URL is not a Postgres address"),
            sqlx::Error::Tls(_) => anyhow!("Postgres does not accept a secure connection"),
            _ => anyhow!("Postgres stopped answering in the middle"),
        };
    };
    let code = e.code().unwrap_or_default().into_owned();
    let mut text = format!("Postgres says {code}");
    text += match code.as_str() {
        "28P01" | "28000" => ": wrong user or password",
        "3D000" => ": there is no such database",
        "42501" => ": this user may not do that",
        "55P03" => {
            ": something else is using the tables. Stop the server and any other move, then start again"
        }
        "53100" => ": its disk is full",
        _ => "",
    };
    if let Some(table) = e.table() {
        text += &format!(", table {table}");
    }
    if let Some(rule) = e.constraint() {
        text += &format!(", rule {rule}");
    }
    anyhow!(text)
}
async fn run(connection: &mut PgConnection, sql: String) -> Result<()> {
    sqlx::raw_sql(AssertSqlSafe(sql))
        .execute(connection)
        .await
        .map_err(postgres)?;
    Ok(())
}
fn columns(table: &Table) -> String {
    let names: Vec<_> = table
        .columns
        .iter()
        .map(|c| format!("\"{}\"", c.name))
        .collect();
    names.join(",")
}

/// Take the locks that keep a server and a second `move-data` out until this
/// transaction ends. Reading stays possible.
pub async fn lock(connection: &mut PgConnection) -> Result<()> {
    let tables: Vec<_> = TABLES.iter().map(|t| format!("\"{}\"", t.name)).collect();
    run(
        connection,
        format!(
            "SET LOCAL lock_timeout='30s'; SET LOCAL statement_timeout=0;
             SET LOCAL idle_in_transaction_session_timeout=0;
             SELECT pg_advisory_xact_lock({});
             SELECT pg_advisory_xact_lock({});
             LOCK TABLE {} IN SHARE ROW EXCLUSIVE MODE;",
            database::CHANGES_LOCK,
            database::EVENT_LOG_LOCK,
            tables.join(",")
        ),
    )
    .await
}

/// Copy the rows of one table. Rows that are there already stay as they are;
/// [`compare`] then says whether they are the same.
pub async fn copy(connection: &mut PgConnection, old: &Old, table: &'static Table) -> Result<()> {
    let mut statement = old.statement(table)?;
    let mut rows = statement.rows()?;
    if table.name == "catalog" {
        return copy_catalog(connection, rows.next()?).await;
    }
    let (mut group, mut size, mut first) = (vec![], 0, 1);
    loop {
        let row = rows.next()?;
        let row_size: usize = row.iter().flatten().map(Value::len).sum();
        let full = group.len() == GROUP_ROWS || size + row_size > GROUP_BYTES;
        if !group.is_empty() && (row.is_none() || full) {
            insert(connection, table, &group, first).await?;
            first += group.len() as u64;
            group.clear();
            size = 0;
        }
        let Some(row) = row else { return Ok(()) };
        size += row_size;
        group.push(row);
    }
}
/// The one row that `migrate` created is filled only while it is untouched.
/// Its number goes up, so a server that already read the empty catalog notices.
async fn copy_catalog(connection: &mut PgConnection, row: Option<Vec<Value>>) -> Result<()> {
    let Some([Value::Integer(id), Value::Text(document)]) = row.as_deref() else {
        bail!("the old catalog has no document");
    };
    if document == EMPTY_CATALOG {
        return Ok(());
    }
    sqlx::query("UPDATE catalog SET document=$1, revision=1 WHERE id::bigint=$2 AND revision=0 AND document=$3")
        .bind(document)
        .bind(id)
        .bind(EMPTY_CATALOG)
        .execute(connection)
        .await
        .map_err(|e| postgres(e).context("table catalog, row id=1"))?;
    Ok(())
}
/// `migrate` can already have written the server's signing keys, with today as
/// the first day. While no server has worked here, the old rows of the same
/// keys take their place.
pub async fn clear_new_signing_keys(connection: &mut PgConnection, old: &Old) -> Result<()> {
    let untouched: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM catalog WHERE revision=0 AND document=$1)
            AND NOT EXISTS(SELECT 1 FROM events) AND NOT EXISTS(SELECT 1 FROM idempotency)",
    )
    .bind(EMPTY_CATALOG)
    .fetch_one(&mut *connection)
    .await
    .map_err(postgres)?;
    if !untouched {
        return Ok(());
    }
    for row in old.all(crate::table("signing_keys"))? {
        if let [Value::Text(id), Value::Text(public), ..] = row.as_slice() {
            sqlx::query("DELETE FROM signing_keys WHERE key_id=$1 AND public_key=$2")
                .bind(id)
                .bind(public)
                .execute(&mut *connection)
                .await
                .map_err(postgres)?;
        }
    }
    Ok(())
}
async fn insert(
    connection: &mut PgConnection,
    table: &Table,
    group: &[Vec<Value>],
    first: u64,
) -> Result<()> {
    run(connection, "SAVEPOINT one_group".into()).await?;
    let Err(error) = insert_rows(connection, table, group).await else {
        return run(connection, "RELEASE SAVEPOINT one_group".into()).await;
    };
    // Something in this group does not fit. Find the row and name it.
    for (row, place) in group.iter().zip(first..) {
        run(connection, "ROLLBACK TO SAVEPOINT one_group".into()).await?;
        if let Err(error) = insert_rows(connection, table, std::slice::from_ref(row)).await {
            let name = row_name(table, &row[..table.key], place);
            return Err(error.context(format!("{name} does not fit into Postgres")));
        }
    }
    Err(error.context(format!("cannot save rows of table {}", table.name)))
}
async fn insert_rows(
    connection: &mut PgConnection,
    table: &Table,
    group: &[Vec<Value>],
) -> Result<()> {
    let types: Vec<_> = table
        .columns
        .iter()
        .enumerate()
        .map(|(index, column)| {
            let kind = match column.kind {
                Kind::Text => "text",
                Kind::Integer => "bigint",
                Kind::Blob => "bytea",
            };
            format!("${}::{kind}[]", index + 1)
        })
        .collect();
    let sql = format!(
        "INSERT INTO \"{}\" ({}) SELECT * FROM unnest({}) ON CONFLICT DO NOTHING",
        table.name,
        columns(table),
        types.join(",")
    );
    let mut query = sqlx::query(AssertSqlSafe(sql));
    for (index, column) in table.columns.iter().enumerate() {
        let values = group.iter().map(|row| &row[index]);
        query = match column.kind {
            Kind::Text => query.bind(
                values
                    .map(|v| match v {
                        Value::Text(v) => Some(v.as_str()),
                        _ => None,
                    })
                    .collect::<Vec<_>>(),
            ),
            Kind::Integer => query.bind(
                values
                    .map(|v| match v {
                        Value::Integer(v) => Some(*v),
                        _ => None,
                    })
                    .collect::<Vec<_>>(),
            ),
            Kind::Blob => query.bind(
                values
                    .map(|v| match v {
                        Value::Blob(v) => Some(v.as_slice()),
                        _ => None,
                    })
                    .collect::<Vec<_>>(),
            ),
        };
    }
    query.execute(connection).await.map_err(postgres)?;
    Ok(())
}

/// Read both sides in key order, side by side, and stop at the first difference.
pub async fn compare(
    connection: &mut PgConnection,
    old: &Old,
    table: &'static Table,
) -> Result<Same> {
    let selected: Vec<_> = table
        .columns
        .iter()
        .map(|c| match c.kind {
            Kind::Integer => format!("\"{}\"::bigint", c.name),
            _ => format!("\"{}\"", c.name),
        })
        .collect();
    // Byte order, as in SQLite, and not the order of some language.
    let order: Vec<_> = table.columns[..table.key]
        .iter()
        .map(|c| match c.kind {
            Kind::Text => format!("\"{}\" COLLATE \"C\"", c.name),
            _ => format!("\"{}\"", c.name),
        })
        .collect();
    let sql = format!(
        "SELECT {} FROM \"{}\" ORDER BY {}",
        selected.join(","),
        table.name,
        order.join(",")
    );
    let mut new_rows = sqlx::query(AssertSqlSafe(sql)).fetch(connection);
    let mut statement = old.statement(table)?;
    let mut old_rows = statement.rows()?;
    let mut sums = [Checksum::new(table.name), Checksum::new(table.name)];
    let mut count = 0;
    loop {
        let old_row = old_rows.next()?;
        let new_row = match new_rows.try_next().await.map_err(postgres)? {
            Some(row) => Some(read(&row, table)?),
            None => None,
        };
        let place = count + 1;
        let name = |row: &[Value]| row_name(table, &row[..table.key], place);
        match (old_row, new_row) {
            (None, None) => break,
            (Some(old_row), Some(new_row)) if old_row[..table.key] == new_row[..table.key] => {
                if let Some(index) = (0..old_row.len()).find(|&i| old_row[i] != new_row[i]) {
                    bail!(
                        "{}: column {} is not the same in the new database",
                        name(&old_row),
                        table.columns[index].name
                    );
                }
                sums[0].row(&old_row);
                sums[1].row(&new_row);
                count += 1;
            }
            (Some(old_row), new_row)
                if new_row
                    .as_ref()
                    .is_none_or(|new_row| old_row[..table.key] < new_row[..table.key]) =>
            {
                bail!("{} is missing in the new database", name(&old_row));
            }
            (_, Some(new_row)) => {
                bail!("{} is only in the new database", name(&new_row));
            }
            (Some(_), None) => unreachable!("handled as a missing row"),
        }
    }
    let [old_sum, new_sum] = sums.map(Checksum::finish);
    if old_sum != new_sum {
        bail!("table {}: the checksums are not the same", table.name);
    }
    Ok(Same {
        name: format!("table {}", table.name),
        old: count,
        new: count,
        checksum: new_sum,
    })
}
fn read(row: &PgRow, table: &Table) -> Result<Vec<Value>> {
    let mut values = Vec::with_capacity(table.columns.len());
    for (index, column) in table.columns.iter().enumerate() {
        let value = match column.kind {
            Kind::Text => row
                .try_get::<Option<String>, _>(index)
                .map(|v| v.map(Value::Text)),
            Kind::Integer => row
                .try_get::<Option<i64>, _>(index)
                .map(|v| v.map(Value::Integer)),
            Kind::Blob => row
                .try_get::<Option<Vec<u8>>, _>(index)
                .map(|v| v.map(Value::Blob)),
        };
        let value = value.map_err(|_| {
            anyhow!(
                "table {}, column {}: the new database holds another type",
                table.name,
                column.name
            )
        })?;
        values.push(value.unwrap_or(Value::Null));
    }
    Ok(values)
}
/// Every row of a small table.
pub async fn all(connection: &mut PgConnection, table: &Table) -> Result<Vec<Vec<Value>>> {
    let sql = format!(
        "SELECT {} FROM \"{}\"",
        columns(table).replace("\"id\"", "\"id\"::bigint"),
        table.name
    );
    let rows = sqlx::query(AssertSqlSafe(sql))
        .fetch_all(connection)
        .await
        .map_err(postgres)?;
    rows.iter().map(|row| read(row, table)).collect()
}

/// The highest event number the new database counts as given.
pub async fn last_event_number(connection: &mut PgConnection) -> Result<i64> {
    let sequence: String =
        sqlx::query_scalar("SELECT pg_get_serial_sequence('events','seq')::text")
            .fetch_one(&mut *connection)
            .await
            .map_err(postgres)?;
    let (last, given): (i64, bool) = sqlx::query_as(AssertSqlSafe(format!(
        "SELECT last_value, is_called FROM {sequence}"
    )))
    .fetch_one(connection)
    .await
    .map_err(postgres)?;
    Ok(if given { last } else { last - 1 })
}
/// The next event gets a higher number than every event before. Never goes back.
pub async fn continue_event_numbers(connection: &mut PgConnection, last: i64) -> Result<()> {
    if last_event_number(connection).await? < last {
        sqlx::query("SELECT setval(pg_get_serial_sequence('events','seq'), $1)")
            .bind(last)
            .execute(connection)
            .await
            .map_err(postgres)?;
    }
    Ok(())
}
/// Write down what was found the same.
pub async fn note(connection: &mut PgConnection, same: &[Same]) -> Result<()> {
    for one in same {
        sqlx::query(
            "INSERT INTO data_moves (source, rows, checksum, checked_at) VALUES ($1, $2, $3, now())
             ON CONFLICT (source) DO UPDATE SET rows=excluded.rows, checksum=excluded.checksum, checked_at=excluded.checked_at",
        )
        .bind(&one.name)
        .bind(one.new as i64)
        .bind(&one.checksum)
        .execute(&mut *connection)
        .await
        .map_err(postgres)?;
    }
    Ok(())
}
