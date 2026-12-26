//! The Postgres connection, the tables, and the locks that all copies share.

use sqlx::{
    PgPool,
    postgres::{PgConnectOptions, PgPoolOptions},
};
use std::time::Duration;

/// Connections one copy opens at most, unless `APPS_DATABASE_CONNECTIONS` says otherwise.
pub const DEFAULT_CONNECTIONS: u32 = 5;

/// Advisory lock: only one change to the catalog at a time, over all copies.
pub const CHANGES_LOCK: i64 = 0x5349_4150_5053_0001;
/// Advisory lock: events become visible in the order of their number.
pub const EVENT_LOG_LOCK: i64 = 0x5349_4150_5053_0002;
/// `NOTIFY` channel: new events are committed.
pub const EVENTS_CHANNEL: &str = "silicon_apps_events";

static MIGRATIONS: sqlx::migrate::Migrator = sqlx::migrate!("../../migrations/postgres");

/// `url` is a normal Postgres address. Its own `sslmode` and `sslrootcert` decide about TLS.
pub async fn connect(url: &str, connections: u32) -> sqlx::Result<PgPool> {
    let options: PgConnectOptions = url.parse()?;
    PgPoolOptions::new()
        .max_connections(connections)
        .acquire_timeout(Duration::from_secs(10))
        .connect_with(options.application_name("silicon-apps"))
        .await
}

/// Create or update the tables. Runs once before an update, never when a copy starts.
pub async fn migrate(pool: &PgPool) -> Result<(), sqlx::migrate::MigrateError> {
    MIGRATIONS.run(pool).await
}

/// Whether every table change this program needs has run.
pub async fn is_current(pool: &PgPool) -> sqlx::Result<bool> {
    let newest = MIGRATIONS.iter().map(|m| m.version).max().unwrap_or(0);
    // Without this question, a completely empty database would be an error.
    let started: bool = sqlx::query_scalar("SELECT to_regclass('_sqlx_migrations') IS NOT NULL")
        .fetch_one(pool)
        .await?;
    if !started {
        return Ok(false);
    }
    let done: Option<i64> =
        sqlx::query_scalar("SELECT max(version) FROM _sqlx_migrations WHERE success")
            .fetch_one(pool)
            .await?;
    Ok(done.unwrap_or(0) >= newest)
}
