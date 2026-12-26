//! Copies everything Silicon Apps keeps from the old folder (SQLite and files)
//! to Postgres and S3, then reads both sides again and compares them. The old
//! folder is only read. See `deploy/pods/README.md`.

pub mod complete;
pub mod files;
pub mod new;
pub mod old;
pub mod signatures;
pub mod tables;
pub mod value;

use anyhow::{Context as _, Result, anyhow, bail};
use new::{Same, postgres};
use old::Old;
use signatures::Checked;
use silicon_apps_storage::{database, files::Files};
use sqlx::PgPool;
use std::path::PathBuf;
use tables::{TABLES, Table};

pub struct Options {
    /// The old data folder, with `packages` and `media`.
    pub from: PathBuf,
    /// The old database, when it is not `apps.sqlite` in that folder.
    pub database_file: Option<PathBuf>,
    /// Compare only, copy nothing.
    pub check_only: bool,
    /// Go on when the old folder does not have all files that the catalog names.
    pub missing_is_known: bool,
}
pub struct Report {
    pub same: Vec<Same>,
    pub notes: Vec<String>,
    pub left: Vec<String>,
    /// Signatures valid before and after, and how many there are.
    pub signatures: [usize; 3],
    /// Files the catalog names that the old folder had lost already.
    pub already_missing: Vec<String>,
    pub next_event: i64,
}

/// One table of the list. The name is always one of ours.
pub fn table(name: &str) -> &'static Table {
    TABLES
        .iter()
        .find(|t| t.name == name)
        .expect("a known table")
}

pub async fn run(options: &Options, pool: &PgPool, files: &Files) -> Result<Report> {
    let database_file = options
        .database_file
        .clone()
        .unwrap_or_else(|| options.from.join("apps.sqlite"));
    println!("Reading the old database");
    let old = Old::open(&database_file)?;
    let last_event = old.last_event_number()?;
    let found = files::find(&options.from, &database_file)?;
    if complete::check_backup(&options.from, &database_file, old.database_sha256())? {
        println!("This is a backup, and all files on its list are here");
    }
    let missing = complete::missing(&old.all(table("catalog"))?, &found);
    if let Some(first) = missing.first().filter(|_| !options.missing_is_known) {
        for name in &missing {
            println!("  missing: {name}");
        }
        bail!(
            "{} files that the old catalog names are not in {}, the first is {first}. Is this folder complete, with `packages` and `media` in it? Nothing was copied. If the old server had lost these files too, start again with --missing-files-are-known",
            missing.len(),
            options.from.display()
        );
    }

    if !database::is_current(pool).await.map_err(postgres)? {
        bail!("the new database does not have the current tables. Run `apps-server migrate` first");
    }
    let encoding: String = sqlx::query_scalar("SHOW server_encoding")
        .fetch_one(pool)
        .await
        .map_err(postgres)?;
    if encoding != "UTF8" {
        bail!("the new database keeps text as {encoding}. It has to be UTF8");
    }

    println!("Reading {} old files", found.files.len());
    let measured = if options.check_only {
        files::measure_all(files, &found).await?
    } else {
        files::copy_all(files, &found).await?
    };
    let before = check_old(&old, &measured)?;
    if !options.check_only {
        copy_rows(&old, pool, last_event).await?;
    }

    println!("Comparing both sides");
    let new_files = files::compare_all(files, &found).await?;
    let mut same = files::same(&found, &new_files);
    let mut view = pool.begin().await.map_err(postgres)?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY")
        .execute(&mut *view)
        .await
        .map_err(postgres)?;
    for table in TABLES {
        same.push(new::compare(&mut view, &old, table).await?);
    }
    let after = signatures::check(
        &new::all(&mut view, table("catalog")).await?,
        &new::all(&mut view, table("signing_keys")).await?,
        &new_files,
    )?;
    let counted = new::last_event_number(&mut view).await?;
    view.commit().await.map_err(postgres)?;
    if let Some((name, _)) = before
        .signatures
        .iter()
        .find(|(name, valid)| after.signatures.get(*name) != Some(*valid))
    {
        bail!("{name}: the signature is not the same on both sides");
    }
    if before != after {
        bail!("the new catalog names other packages or signatures than the old one");
    }
    if counted < last_event {
        bail!(
            "the new database would give an event number again: it counts {counted}, the old one {last_event}"
        );
    }
    old.check_unchanged()?;

    let mut connection = pool.begin().await.map_err(postgres)?;
    new::note(&mut connection, &same).await?;
    connection.commit().await.map_err(postgres)?;
    Ok(Report {
        same,
        notes: old.notes.clone(),
        left: found.left,
        signatures: [before.valid(), after.valid(), before.signatures.len()],
        already_missing: before
            .missing
            .into_iter()
            .chain(
                missing
                    .into_iter()
                    .filter(|name| name.starts_with("media/")),
            )
            .collect(),
        next_event: counted + 1,
    })
}
fn check_old(old: &Old, measured: &files::Measured) -> Result<Checked> {
    signatures::check(
        &old.all(table("catalog"))?,
        &old.all(table("signing_keys"))?,
        measured,
    )
}
/// All rows in one transaction: either everything is there and the same, or nothing changed.
async fn copy_rows(old: &Old, pool: &PgPool, last_event: i64) -> Result<()> {
    let mut change = pool.begin().await.map_err(postgres)?;
    new::lock(&mut change).await?;
    new::clear_new_signing_keys(&mut change, old).await?;
    for table in TABLES {
        println!("Copying table {}", table.name);
        new::copy(&mut change, old, table).await?;
    }
    for table in TABLES {
        new::compare(&mut change, old, table)
            .await
            .context("stopped, and no row was changed")?;
    }
    new::continue_event_numbers(&mut change, last_event).await?;
    old.check_unchanged()?;
    change.commit().await.map_err(postgres)
}

impl std::fmt::Display for Report {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        for note in &self.notes {
            writeln!(f, "Note: {note}")?;
        }
        if !self.left.is_empty() {
            writeln!(f, "\nNot copied:")?;
            for name in &self.left {
                writeln!(f, "  {name}")?;
            }
        }
        if !self.already_missing.is_empty() {
            writeln!(f, "\nWas already missing in the old folder:")?;
            for name in &self.already_missing {
                writeln!(f, "  {name}")?;
            }
        }
        writeln!(f, "\n{:<34} {:>9} {:>9}  same", "", "old", "new")?;
        for one in &self.same {
            let same = if one.old == one.new { "yes" } else { "NO" };
            writeln!(f, "{:<34} {:>9} {:>9}  {same}", one.name, one.old, one.new)?;
        }
        let [before, after, all] = self.signatures;
        writeln!(
            f,
            "\nValid release signatures: {before} before, {after} after, of {all}"
        )?;
        write!(f, "The next event gets number {}", self.next_event)
    }
}

/// Connect to where the settings of the server point.
pub async fn target(setting: impl Fn(&str) -> Option<String>) -> Result<(PgPool, Files)> {
    let url = setting("DATABASE_URL").ok_or_else(|| anyhow!("DATABASE_URL is not set"))?;
    let files = Files::from_settings(&setting).await?;
    let pool = database::connect(&url, 2).await.map_err(postgres)?;
    Ok((pool, files))
}
