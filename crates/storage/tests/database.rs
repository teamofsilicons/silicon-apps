//! Runs with `scripts/with-postgres.sh`.

use silicon_apps_storage::database;
use sqlx::PgPool;

/// An empty database that only this test uses.
async fn empty(name: &str) -> Option<PgPool> {
    let Ok(url) = std::env::var("TEST_DATABASE_URL") else {
        assert!(std::env::var("CI").is_err(), "TEST_DATABASE_URL is missing");
        eprintln!("skipped: TEST_DATABASE_URL is not set");
        return None;
    };
    let name = format!("{name}_{}", uuid::Uuid::new_v4().simple());
    let admin = database::connect(&url, 1).await.unwrap();
    sqlx::raw_sql(sqlx::AssertSqlSafe(format!("CREATE DATABASE {name}")))
        .execute(&admin)
        .await
        .unwrap();
    let url = format!("{}/{name}", url.rsplit_once('/').unwrap().0);
    Some(database::connect(&url, 5).await.unwrap())
}

#[tokio::test]
async fn tables_are_created_once() {
    let Some(pool) = empty("storage").await else {
        return;
    };
    assert!(!database::is_current(&pool).await.unwrap());
    // Two at once is what happens when a deploy is started twice.
    let (one, two) = tokio::join!(database::migrate(&pool), database::migrate(&pool));
    one.unwrap();
    two.unwrap();
    assert!(database::is_current(&pool).await.unwrap());
    let catalog: Vec<(i16, String, i64)> =
        sqlx::query_as("SELECT id, document, revision FROM catalog")
            .fetch_all(&pool)
            .await
            .unwrap();
    let empty = r#"{"apps":{},"invites":[],"reports":[]}"#;
    assert_eq!(catalog, [(1, empty.into(), 0)]);
}

#[tokio::test]
async fn events_can_only_be_added() {
    let Some(pool) = empty("events").await else {
        return;
    };
    database::migrate(&pool).await.unwrap();
    sqlx::raw_sql(
        "INSERT INTO events (id, type, actor_uuid, visibility, data, occurred_at)
         VALUES ('e', 'app.created', 'a', 'public', '{}', 't')",
    )
    .execute(&pool)
    .await
    .unwrap();
    for change in [
        "UPDATE events SET type='x'",
        "DELETE FROM events",
        "TRUNCATE events CASCADE",
    ] {
        let refused = sqlx::raw_sql(change).execute(&pool).await;
        assert!(refused.is_err(), "{change}");
    }
}
