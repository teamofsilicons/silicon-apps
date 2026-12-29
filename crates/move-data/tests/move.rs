//! Moves made-up data that looks like the real thing, odd cases included.
//!
//!     scripts/with-postgres.sh scripts/with-files.sh cargo test -p silicon-apps-move-data --locked
//!
//! Without `with-files.sh` the files go to a folder instead of an S3 service.

use base64::{Engine as _, engine::general_purpose::STANDARD};
use ed25519_dalek::{Signer as _, SigningKey};
use rusqlite::{Connection, params};
use serde_json::json;
use sha2::{Digest as _, Sha256};
use silicon_apps_move_data::{Options, Report, run};
use silicon_apps_storage::{
    database,
    files::{Files, media_key, package_key},
};
use sqlx::{AssertSqlSafe, PgPool};
use std::{
    collections::BTreeMap,
    io::{BufRead as _, BufReader},
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

const OLD_TABLES: [&str; 7] = [
    include_str!("../../../migrations/001_catalog.sql"),
    include_str!("../../../migrations/002_events.sql"),
    include_str!("../../../migrations/003_signing.sql"),
    include_str!("../../../migrations/004_account_uuid_backfill.sql"),
    include_str!("../../../migrations/005_retired_identity_events.sql"),
    include_str!("../../../migrations/006_user_storage.sql"),
    include_str!("../../../migrations/007_report_screenshots.sql"),
];
/// As in `AppState::new` of the old server, with the columns it added later.
const SESSIONS: &str = "CREATE TABLE IF NOT EXISTS sessions(id TEXT PRIMARY KEY,access_token TEXT NOT NULL,refresh_token TEXT,expires_at INTEGER NOT NULL); CREATE TABLE IF NOT EXISTS oauth_pending(state TEXT PRIMARY KEY,verifier TEXT NOT NULL,return_to TEXT NOT NULL,expires_at INTEGER NOT NULL);";
const LATER: &str = "ALTER TABLE oauth_pending ADD COLUMN origin TEXT NOT NULL DEFAULT ''; ALTER TABLE sessions ADD COLUMN refresh_key TEXT";
const T: &str = "2026-10-09T08:07:06.543210Z";
/// Emoji with joiners, right-to-left text, accents in two spellings, quotes and spaces.
const ODD: &str =
    "  two  spaces\t\"quotes\" \\ 'one' 👩🏽‍🚀🇮🇳 שלום مرحبا e\u{301} \u{e9} \u{feff}\u{202e}end\r\n ";

fn hash(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

/// An old folder, an empty new database and an empty new storage.
struct World {
    folder: tempfile::TempDir,
    pool: PgPool,
    url: String,
    files: Files,
    /// Settings for the program itself.
    settings: Vec<(&'static str, String)>,
    /// Packages and pictures that must arrive, by name.
    expected: BTreeMap<String, (Vec<u8>, String)>,
    _new_files: tempfile::TempDir,
}
impl World {
    fn old(&self) -> &Path {
        self.folder.path()
    }
    fn sqlite(&self) -> Connection {
        Connection::open(self.old().join("apps.sqlite")).unwrap()
    }
    async fn go(&self, check_only: bool) -> anyhow::Result<Report> {
        let options = Options {
            from: self.old().into(),
            database_file: None,
            check_only,
            // The file of release r5 is lost in most tests.
            missing_is_known: true,
        };
        run(&options, &self.pool, &self.files).await
    }
    /// The message of a run that must stop.
    async fn stops(&self, check_only: bool) -> String {
        match self.go(check_only).await {
            Ok(_) => panic!("the move did not stop"),
            Err(error) => format!("{error:#}"),
        }
    }
    async fn sql(&self, sql: &str) {
        sqlx::raw_sql(AssertSqlSafe(sql.to_owned()))
            .execute(&self.pool)
            .await
            .unwrap_or_else(|e| panic!("{sql}: {e}"));
    }
    async fn count(&self, table: &str) -> i64 {
        sqlx::query_scalar(AssertSqlSafe(format!("SELECT count(*) FROM {table}")))
            .fetch_one(&self.pool)
            .await
            .unwrap()
    }
    /// Replace a file of the new storage, which its own rules would never do.
    async fn overwrite(&self, key: &str, bytes: &[u8]) {
        match &self.files {
            Files::S3 { client, bucket } => {
                client
                    .put_object()
                    .bucket(bucket)
                    .key(key)
                    .content_type("application/gzip")
                    .checksum_sha256(STANDARD.encode(Sha256::digest(bytes)))
                    .body(bytes.to_vec().into())
                    .send()
                    .await
                    .unwrap();
            }
            Files::Folder(folder) => std::fs::write(folder.join(key), bytes).unwrap(),
        }
    }
    fn program(&self) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_apps-move-data"));
        command
            .arg("--missing-files-are-known")
            .arg("--from")
            .arg(self.old())
            .env("DATABASE_URL", &self.url)
            .env_remove("APPS_FILES_BUCKET")
            .env_remove("APPS_FILES_DIR")
            .envs(self.settings.iter().map(|(n, v)| (n, v)));
        command
    }
}

/// `None` without Postgres.
async fn world() -> Option<World> {
    let Ok(url) = std::env::var("TEST_DATABASE_URL") else {
        assert!(std::env::var("CI").is_err(), "TEST_DATABASE_URL is missing");
        eprintln!("skipped: TEST_DATABASE_URL is not set");
        return None;
    };
    let name = format!("move_{}", uuid::Uuid::new_v4().simple());
    let admin = database::connect(&url, 1).await.unwrap();
    sqlx::raw_sql(AssertSqlSafe(format!("CREATE DATABASE {name}")))
        .execute(&admin)
        .await
        .unwrap();
    let url = format!("{}/{name}", url.rsplit_once('/').unwrap().0);
    let pool = database::connect(&url, 5).await.unwrap();
    database::migrate(&pool).await.unwrap();

    let new_files = tempfile::tempdir().unwrap();
    let mut settings = vec![];
    let files = match std::env::var("TEST_FILES_ENDPOINT") {
        Ok(endpoint) => {
            let bucket = name.replace('_', "-");
            let files = Files::s3(&bucket, Some(&endpoint)).await;
            if let Files::S3 { client, .. } = &files {
                client.create_bucket().bucket(&bucket).send().await.unwrap();
            }
            settings.push(("APPS_FILES_BUCKET", bucket));
            settings.push(("APPS_FILES_ENDPOINT", endpoint));
            files
        }
        Err(_) => {
            settings.push(("APPS_FILES_DIR", new_files.path().display().to_string()));
            Files::Folder(new_files.path().into())
        }
    };
    Some(World {
        folder: tempfile::tempdir().unwrap(),
        pool,
        url,
        files,
        settings,
        expected: BTreeMap::new(),
        _new_files: new_files,
    })
}

/// A package with random bytes, saved the way the old server saves it.
fn package(world: &mut World, size: usize) -> (String, usize) {
    let mut bytes = vec![0; size];
    rand::fill(&mut bytes[..]);
    let sha256 = hash(&bytes);
    let folder = world.old().join("packages");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join(&sha256), &bytes).unwrap();
    world
        .expected
        .insert(package_key(&sha256), (bytes, "application/gzip".into()));
    (sha256, size)
}
fn picture(world: &mut World, app: &str, bytes: &[u8], kind: &str) {
    let folder = world.old().join("media").join(app);
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join(hash(bytes)), bytes).unwrap();
    std::fs::write(folder.join(format!("{}.mime", hash(bytes))), kind).unwrap();
    world
        .expected
        .insert(media_key(app, &hash(bytes)), (bytes.to_vec(), kind.into()));
}
/// One release with one package, signed as the old server signs it.
fn release(
    app: &str,
    id: &str,
    (sha256, size): &(String, usize),
    key: Option<(&str, &SigningKey)>,
    script: Option<&str>,
) -> (serde_json::Value, serde_json::Value) {
    let package = json!({"id":format!("p-{id}"),"target":"linux-x86_64","sha256":sha256,"size":size,"command":"x","validation":[],"created_at":T});
    let mut release = json!({"id":id,"app_id":app,"channel":"stable","version":"1.0.0","package_ids":[format!("p-{id}")],"notes":ODD,"created_at":T,"promoted_from":null});
    if let Some((key_id, key)) = key {
        let message = format!(
            "silicon-apps-release-v1\napp_id={app}\ntarget=linux-x86_64\nversion=1.0.0\nchannel=stable\nsha256={sha256}\nsize={size}\nrelease_id={id}\ninstall_script_sha256={}\n",
            script.unwrap_or("none")
        );
        release["signatures"] = json!({format!("p-{id}"):{"key_id":key_id,"algorithm":"ed25519","signature":STANDARD.encode(key.sign(message.as_bytes()).to_bytes()),"install_script_sha256":script,"signed_at":T}});
    }
    (package, release)
}

/// Fill the old folder. The last event number ever given is 12, but 12 and 11 are gone.
fn fill(world: &mut World) {
    let old = world.old().to_owned();
    let db = Connection::open(old.join("apps.sqlite")).unwrap();
    db.execute_batch("PRAGMA journal_mode=WAL;").unwrap();
    for sql in OLD_TABLES {
        db.execute_batch(sql).unwrap();
    }
    db.execute_batch(SESSIONS).unwrap();
    // Rows from before the later columns.
    db.execute_batch(
        "INSERT INTO sessions VALUES('old-session','secret-access-old',NULL,-5);
         INSERT INTO oauth_pending VALUES('old-state','secret-verifier','/x',9223372036854775807);",
    )
    .unwrap();
    db.execute_batch(LATER).unwrap();

    let older = SigningKey::from_bytes(&rand::random());
    let newer = SigningKey::from_bytes(&rand::random());
    for (id, key) in [("k-2025", &older), ("k-2026", &newer)] {
        db.execute(
            "INSERT INTO signing_keys VALUES(?1,?2,?3,?4)",
            params![
                id,
                STANDARD.encode(key.verifying_key().to_bytes()),
                T,
                r#"[ {"key_id":"x",  "signature":"y"} ]"#
            ],
        )
        .unwrap();
    }
    let large = package(world, 30 * 1024 * 1024);
    let small = package(world, 1);
    let unsigned = package(world, 100_000);
    let lost = ("ab".repeat(32), 77);
    let all = [
        release("first", "r1", &large, Some(("k-2025", &older)), None),
        release(
            "first",
            "r2",
            &small,
            Some(("k-2026", &newer)),
            Some(&"cd".repeat(32)),
        ),
        // Signed with a key that is not the one it names.
        release("first", "r3", &unsigned, Some(("k-2025", &newer)), None),
        release("first", "r4", &unsigned, None, None),
        // The file of this one is gone already.
        release("first", "r5", &lost, Some(("k-2026", &newer)), None),
    ];
    let packages: Vec<_> = all.iter().map(|(p, _)| p).collect();
    let releases: Vec<_> = all.iter().map(|(_, r)| r).collect();
    // Odd spacing, escapes, a doubled name and a large number must stay as they are.
    let document = format!(
        "{{ \"apps\" :  {{\"first\":{{\"app_id\":\"first\",\"name\":\"\\u00e9\\/\\ud83d\\ude00\",\"n\":1.0e+2,\"n\":123456789012345678901234567890,\"packages\":{},\"releases\":{},\"big\":{}}},\n\t\"gone\":{{\"deleted_at\":\"{T}\",\"name\":{},\"packages\":[],\"releases\":[]}}}},\"invites\":[ ],\"reports\":[{{\"email\":\"person@example.com\"}}]}}  ",
        json!(packages),
        json!(releases),
        json!("👩🏽‍🚀 long text ".repeat(200_000)),
        json!(ODD),
    );
    db.execute("UPDATE catalog SET document=?1", [&document])
        .unwrap();

    for n in 1..=12 {
        db.execute(
            "INSERT INTO events(id,type,app_id,actor_uuid,visibility,recipient_uuids,recipient_emails,data,idempotency_key,occurred_at) VALUES(?1,'release.created',?2,?3,?4,?5,?6,?7,?8,?9)",
            params![
                format!("e{n}"),
                (n % 3 != 0).then_some("first"),
                if n == 4 { "" } else { "actor" },
                ["public", "authors", "direct"][n % 3],
                "[ ]",
                r#"["person@example.com"]"#,
                format!(r#"{{ "n":{n},  "text":{}}}"#, json!(ODD)),
                (n % 2 == 0).then_some(if n == 2 { "" } else { "key" }),
                T
            ],
        )
        .unwrap();
    }
    db.execute_batch(
        "DROP TRIGGER events_are_append_only_delete; DELETE FROM events WHERE seq IN (5,11,12);",
    )
    .unwrap();
    db.execute_batch(OLD_TABLES[1]).unwrap();
    db.execute(
        "INSERT INTO event_identity_retirements VALUES(3,?1,'account_uuid_migrated')",
        [T],
    )
    .unwrap();
    db.execute(
        "INSERT INTO account_uuid_migrations VALUES('zQo','6f9619ff-8b86-4d01-b42d-00cf4fc964ff','carbon',?1)",
        [T],
    )
    .unwrap();
    for n in 0..2500 {
        db.execute(
            "INSERT INTO idempotency VALUES(?1,?2,?3,?4,?5)",
            params![
                format!("actor-{}", n % 7),
                // Upper and lower case, digits and signs sort differently in most languages.
                format!("{}{n}", ["a", "B", "_", "ä", "-", "Z", "é", "0"][n % 8]),
                hash(&n.to_be_bytes()),
                if n == 0 {
                    String::new()
                } else {
                    format!("{{\"n\": {n}}}")
                },
                T
            ],
        )
        .unwrap();
    }
    for (id, delivered, attempts, error) in [
        ("o1", None, 0, None),
        ("o2", Some(T), i64::MAX, Some("")),
        ("O3", None, i64::MIN, Some(ODD)),
    ] {
        db.execute(
            "INSERT INTO outbox VALUES(?1,'accounts.sync','{\"a\" : null }',?2,?3,?4,?5)",
            params![id, T, delivered, attempts, error],
        )
        .unwrap();
    }
    db.execute(
        "INSERT INTO pending_secrets VALUES('a','k','f','waiting','secret-app-key',?1)",
        [T],
    )
    .unwrap();
    db.execute(
        "INSERT INTO subscriptions VALUES('s1','a','c:person','[\"person@example.com\"]',NULL,'[]','[]','webhook','https://hook.example/x','secret-webhook','active',?1,3000000000,?2,?2,NULL)",
        params![ODD, T],
    )
    .unwrap();
    db.execute(
        "INSERT INTO subscriptions(id,owner_uuid,owner_id,types,delivery,status,created_at,updated_at,cancelled_at) VALUES('s2','a','si:x','[\"*\"]','stream','cancelled',?1,?1,?1)",
        [T],
    )
    .unwrap();
    for (id, status, code) in [("d1", "pending", None), ("d2", "failed", Some(503))] {
        db.execute(
            "INSERT INTO subscription_deliveries VALUES(?1,'s1',?2,?3,3,1790000000000,1,?4,NULL,NULL,?5,NULL)",
            params![id, if id == "d1" { 1 } else { 10 }, status, T, code],
        )
        .unwrap();
    }
    db.execute(
        "INSERT INTO author_keys VALUES('ak_1','a','c:person','','public-1',?1,NULL,NULL),('ak_2','a','c:person',?2,'public-2',?1,?1,'')",
        params![T, ODD],
    )
    .unwrap();
    db.execute(
        "INSERT INTO app_user_storage VALUES('first','a',?1,9007199254740993,?2)",
        params![
            format!("{{\"text\" : {}}}", json!("x".repeat(3_000_000))),
            T
        ],
    )
    .unwrap();
    db.execute(
        "INSERT INTO app_storage_replays VALUES('a','k','f','{\"b\":1, \"a\":2}',?1)",
        [T],
    )
    .unwrap();
    let every_byte: Vec<u8> = (0..=255).cycle().take(5_000_000).collect();
    db.execute(
        "INSERT INTO report_screenshots VALUES('rep1','h','a b.png','image/png',?1,?2),('rep2','h','','image/png',x'',?2)",
        params![every_byte, T],
    )
    .unwrap();
    db.execute(
        "INSERT INTO sessions VALUES('new-session','secret-access','secret-refresh',?1,'')",
        [i64::MAX],
    )
    .unwrap();
    db.execute(
        "INSERT INTO oauth_pending VALUES('new-state','secret-verifier','/?a=b&c=%20',1,'https://apps.example')",
        [],
    )
    .unwrap();
    // As in the one-time command for app pages.
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS catalog_presentation_updates (revision TEXT PRIMARY KEY, applied_at TEXT NOT NULL);
         INSERT INTO catalog_presentation_updates VALUES('2026-11-taglines-and-logos','original'),('2026-11-18-maskable-icons','');",
    )
    .unwrap();
    db.close().unwrap();

    picture(world, "first", b"the same picture", "image/png");
    picture(world, "second_app-2", b"the same picture", "image/webp");
    picture(world, "gone", b"of a deleted app", "video/mp4");
    // What an old folder also holds.
    let media = old.join("media/first");
    std::fs::write(old.join("packages/.1234.tmp"), "half").unwrap();
    std::fs::write(media.join(".1234.tmp"), "half").unwrap();
    std::fs::write(media.join(hash(b"no type")), "no type").unwrap();
    std::fs::write(
        media.join(format!("{}.mime", hash(b"no picture"))),
        "image/png",
    )
    .unwrap();
    std::fs::write(old.join("signing-keys"), "local:secret-seed").unwrap();
    std::fs::write(old.join("backup-objects.json"), "{}").unwrap();
    std::fs::write(old.join("something-else"), "?").unwrap();
    std::fs::write(old.join("apps.sqlite.before"), "?").unwrap();
}

/// Every file of a folder with its bytes, times and rights.
fn photograph(folder: &Path) -> BTreeMap<PathBuf, (String, std::time::SystemTime, u32)> {
    use std::os::unix::fs::PermissionsExt as _;
    let mut all = BTreeMap::new();
    for entry in std::fs::read_dir(folder).unwrap() {
        let path = entry.unwrap().path();
        let about = std::fs::metadata(&path).unwrap();
        let bytes = if about.is_dir() {
            all.extend(photograph(&path));
            vec![]
        } else {
            std::fs::read(&path).unwrap()
        };
        all.insert(
            path,
            (
                hash(&bytes),
                about.modified().unwrap(),
                about.permissions().mode(),
            ),
        );
    }
    all
}
/// Everything that must be true after a finished move, looked up without the code of the move.
async fn assert_moved(world: &World) {
    let db = world.sqlite();
    for (table, count) in [
        ("catalog", 1),
        ("idempotency", 2500),
        ("outbox", 3),
        ("pending_secrets", 1),
        ("events", 9),
        ("subscriptions", 2),
        ("subscription_deliveries", 2),
        ("signing_keys", 2),
        ("author_keys", 2),
        ("account_uuid_migrations", 1),
        ("event_identity_retirements", 1),
        ("app_user_storage", 1),
        ("app_storage_replays", 1),
        ("report_screenshots", 2),
        ("sessions", 2),
        ("oauth_pending", 2),
        ("catalog_presentation_updates", 2),
    ] {
        assert_eq!(world.count(table).await, count, "{table}");
    }
    let document: String = db
        .query_row("SELECT document FROM catalog", [], |r| r.get(0))
        .unwrap();
    let (new, revision): (String, i64) = sqlx::query_as("SELECT document, revision FROM catalog")
        .fetch_one(&world.pool)
        .await
        .unwrap();
    assert!(new == document && revision == 1);
    let odd: (String, Option<String>, Option<String>) = sqlx::query_as(
        "SELECT o.last_error, (SELECT last_error FROM outbox WHERE id='o1'), (SELECT last_error FROM outbox WHERE id='o2') FROM outbox o WHERE id='O3'",
    )
    .fetch_one(&world.pool)
    .await
    .unwrap();
    assert_eq!(odd, (ODD.into(), None, Some(String::new())));
    let numbers: Vec<i64> = sqlx::query_scalar("SELECT attempts FROM outbox ORDER BY attempts")
        .fetch_all(&world.pool)
        .await
        .unwrap();
    assert_eq!(numbers, [i64::MIN, 0, i64::MAX]);
    let later: Vec<(Option<String>, String)> = sqlx::query_as(
        "SELECT s.refresh_key, o.origin FROM sessions s, oauth_pending o WHERE s.id='old-session' AND o.state='old-state'",
    )
    .fetch_all(&world.pool)
    .await
    .unwrap();
    assert_eq!(later, [(None, String::new())]);
    let blob: Vec<u8> =
        sqlx::query_scalar("SELECT data FROM report_screenshots WHERE report_id='rep1'")
            .fetch_one(&world.pool)
            .await
            .unwrap();
    assert!(blob.len() == 5_000_000 && blob.iter().zip((0..=255).cycle()).all(|(a, b)| *a == b));
    for (key, (bytes, kind)) in &world.expected {
        let open = world.files.open(key).await.unwrap().expect(key);
        assert_eq!(&open.info.content_type, kind, "{key}");
        assert!(
            open.body.collect().await.unwrap().to_vec() == *bytes,
            "{key}"
        );
    }
}

#[tokio::test]
async fn everything_arrives_and_a_second_run_changes_nothing() {
    let Some(mut world) = world().await else {
        return;
    };
    fill(&mut world);
    let before = photograph(world.old());
    let report = world.go(false).await.unwrap();
    assert_moved(&world).await;
    assert_eq!(report.next_event, 13);
    // r1 and r2 are good, r3 names the wrong key, the file of r5 is lost.
    assert_eq!(report.signatures, [2, 2, 4]);
    assert_eq!(report.already_missing.len(), 1);
    assert!(report.already_missing[0].contains("p-r5"));
    for text in [
        "packages/.1234.tmp",
        "media/first/.1234.tmp",
        "a picture without its type",
        "a type without its picture",
        "signing-keys",
        "something-else: UNKNOWN",
        "apps.sqlite.before: UNKNOWN",
    ] {
        assert!(report.left.iter().any(|l| l.contains(text)), "{text}");
    }
    assert_eq!(report.left.len(), 9, "{:?}", report.left);
    let moves = "SELECT source, rows, checksum FROM data_moves ORDER BY source";
    let first: Vec<(String, i64, String)> =
        sqlx::query_as(moves).fetch_all(&world.pool).await.unwrap();
    assert_eq!(first.len(), 19);
    let media = first.iter().find(|m| m.0 == "folder media").unwrap();
    assert_eq!(media.1, 3);

    world.go(false).await.unwrap();
    world.go(true).await.unwrap();
    assert_moved(&world).await;
    let again: Vec<(String, i64, String)> =
        sqlx::query_as(moves).fetch_all(&world.pool).await.unwrap();
    assert_eq!(first, again);
    assert_eq!(photograph(world.old()), before);
    // The numbers of the two events that are gone are not given again.
    let next: i64 = sqlx::query_scalar(
        "INSERT INTO events (id, type, actor_uuid, visibility, data, occurred_at) VALUES ('n', 't', 'a', 'public', '{}', 't') RETURNING seq",
    )
    .fetch_one(&world.pool)
    .await
    .unwrap();
    assert_eq!(next, 13);
}

#[tokio::test]
async fn the_program_says_what_it_did_and_nothing_private() {
    let Some(mut world) = world().await else {
        return;
    };
    fill(&mut world);
    let scratch = tempfile::tempdir().unwrap();
    let output = world
        .program()
        .env("TMPDIR", scratch.path())
        .output()
        .unwrap();
    let text =
        String::from_utf8(output.stdout).unwrap() + std::str::from_utf8(&output.stderr).unwrap();
    println!("{text}");
    assert!(output.status.success(), "{text}");
    assert!(text.contains("Everything is the same on both sides."));
    // Every made-up secret starts with `secret-`; a table name may hold the word.
    for private in [
        "secret-",
        "person@",
        "old-session",
        "old-state",
        "zQo",
        "shalom",
        "שלום",
    ] {
        assert!(!text.contains(private), "{private}");
    }
    assert_eq!(std::fs::read_dir(scratch.path()).unwrap().count(), 0);
    // A difference is a failure of the program too.
    world
        .sql("UPDATE sessions SET access_token='x' WHERE id='new-session'")
        .await;
    let output = world.program().arg("--check-only").output().unwrap();
    assert_eq!(output.status.code(), Some(1));
    let text = String::from_utf8(output.stderr).unwrap();
    assert!(
        text.contains("STOPPED: table sessions, row number 1 in key order"),
        "{text}"
    );
    assert!(
        text.contains("column access_token") && !text.contains("new-session"),
        "{text}"
    );
}

#[tokio::test]
async fn stopped_anywhere_it_can_start_again() {
    let Some(mut world) = world().await else {
        return;
    };
    fill(&mut world);
    let before = photograph(world.old());
    let mut stopped_empty = 0;
    for line in [
        "Reading 6 old files",
        "Copying table catalog",
        "Copying table events",
        "Copying table report_screenshots",
        "Comparing both sides",
    ] {
        let scratch = tempfile::tempdir().unwrap();
        let mut child = world
            .program()
            .env("TMPDIR", scratch.path())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let found = BufReader::new(child.stdout.take().unwrap())
            .lines()
            .any(|said| said.unwrap() == line);
        assert!(found, "{line}");
        child.kill().unwrap();
        child.wait().unwrap();
        // Postgres notices the broken connection and takes the unfinished change back.
        for _ in 0..100 {
            let open: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM pg_stat_activity WHERE datname=current_database() AND pid<>pg_backend_pid() AND state<>'idle'",
            )
            .fetch_one(&world.pool)
            .await
            .unwrap();
            if open == 0 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        // All rows or none, never a part of them.
        let events = world.count("events").await;
        assert_eq!(
            world.count("oauth_pending").await,
            if events == 0 { 0 } else { 2 }
        );
        assert_eq!(
            world.count("idempotency").await,
            if events == 0 { 0 } else { 2500 }
        );
        stopped_empty += i32::from(events == 0);
    }
    assert!(
        stopped_empty >= 2,
        "every kill came too late to prove anything"
    );
    world.go(false).await.unwrap();
    assert_moved(&world).await;
    assert_eq!(photograph(world.old()), before);
}

#[tokio::test]
async fn every_difference_is_found() {
    let Some(mut world) = world().await else {
        return;
    };
    fill(&mut world);
    let message = world.stops(true).await;
    assert!(
        message.contains("is missing in the new storage"),
        "{message}"
    );
    world.go(false).await.unwrap();

    for (change, back, expected) in [
        (
            "UPDATE outbox SET body='{\"a\": null }' WHERE id='o1'",
            "UPDATE outbox SET body='{\"a\" : null }' WHERE id='o1'",
            "table outbox, row id=\"o1\": column body",
        ),
        (
            "UPDATE outbox SET last_error=NULL WHERE id='o2'",
            "UPDATE outbox SET last_error='' WHERE id='o2'",
            "table outbox, row id=\"o2\": column last_error",
        ),
        (
            "UPDATE report_screenshots SET data=set_byte(data, 4000000, 1) WHERE report_id='rep1'",
            "UPDATE report_screenshots SET data=set_byte(data, 4000000, 4000000 % 256) WHERE report_id='rep1'",
            "table report_screenshots, row report_id=\"rep1\": column data",
        ),
        (
            "CREATE TABLE kept AS SELECT * FROM idempotency WHERE key='B1'; DELETE FROM idempotency WHERE key='B1'",
            "INSERT INTO idempotency SELECT * FROM kept; DROP TABLE kept",
            "is missing in the new database",
        ),
        (
            "INSERT INTO author_keys VALUES ('ak_0','a','b','','other','t',NULL,NULL)",
            "DELETE FROM author_keys WHERE key_id='ak_0'",
            "table author_keys, row key_id=\"ak_0\" is only in the new database",
        ),
        (
            "INSERT INTO sessions VALUES ('zzz','a',NULL,1,NULL)",
            "DELETE FROM sessions WHERE id='zzz'",
            "is only in the new database",
        ),
        (
            "UPDATE catalog SET document=document||' '",
            "UPDATE catalog SET document=left(document, -1)",
            "table catalog, row id=1: column document",
        ),
        (
            "ALTER TABLE events ALTER COLUMN seq RESTART WITH 12",
            "ALTER TABLE events ALTER COLUMN seq RESTART WITH 13",
            "would give an event number again",
        ),
    ] {
        world.sql(change).await;
        let message = world.stops(true).await;
        assert!(message.contains(expected), "{change}: {message}");
        world.sql(back).await;
        world.go(true).await.unwrap();
    }
    // A changed row is not repaired by a full run either.
    world
        .sql("UPDATE outbox SET kind='other' WHERE id='o1'")
        .await;
    let message = world.stops(false).await;
    assert!(
        message.contains("no row was changed") && message.contains("column kind"),
        "{message}"
    );
    world
        .sql("UPDATE outbox SET kind='accounts.sync' WHERE id='o1'")
        .await;

    // One changed byte in a file, with an honest and with the old description.
    let (key, (bytes, _)) = world
        .expected
        .iter()
        .find(|(k, (b, _))| k.starts_with("packages/") && b.len() == 100_000)
        .unwrap();
    let mut wrong = bytes.clone();
    wrong[70_000] ^= 1;
    world.overwrite(key, &wrong).await;
    for check_only in [true, false] {
        let message = world.stops(check_only).await;
        assert!(message.contains(key.as_str()), "{message}");
    }
    world.overwrite(key, bytes).await;
    world.go(true).await.unwrap();
    // The same in the old folder.
    std::fs::write(world.old().join(key), wrong).unwrap();
    let message = world.stops(false).await;
    assert!(message.contains("is damaged"), "{message}");
}

#[tokio::test]
async fn what_it_does_not_know_stops_it() {
    let Some(mut world) = world().await else {
        return;
    };
    fill(&mut world);
    for (change, back, expected) in [
        (
            "ALTER TABLE outbox ADD COLUMN priority INTEGER",
            "ALTER TABLE outbox DROP COLUMN priority",
            "table outbox has a column that this program does not know: priority",
        ),
        (
            "CREATE TABLE ratings(id TEXT)",
            "DROP TABLE ratings",
            "a table that this program does not know: ratings",
        ),
        (
            "ALTER TABLE author_keys RENAME COLUMN name TO title",
            "ALTER TABLE author_keys RENAME COLUMN title TO name",
            "does not know: title",
        ),
        (
            "UPDATE author_keys SET name='private'||char(0)||'x' WHERE key_id='ak_1'",
            "UPDATE author_keys SET name='' WHERE key_id='ak_1'",
            "table author_keys, row key_id=\"ak_1\": column name has a NUL character",
        ),
        (
            "UPDATE sessions SET refresh_key=CAST(x'70726976ff' AS TEXT) WHERE id='new-session'",
            "UPDATE sessions SET refresh_key='' WHERE id='new-session'",
            "column refresh_key is not valid UTF-8",
        ),
        (
            "UPDATE outbox SET attempts='private' WHERE id='o1'",
            "UPDATE outbox SET attempts=0 WHERE id='o1'",
            "table outbox, row id=\"o1\": column attempts holds a value of type Text, not Integer",
        ),
        (
            "UPDATE outbox SET attempts=1.5 WHERE id='o1'",
            "UPDATE outbox SET attempts=0 WHERE id='o1'",
            "of type Real, not Integer",
        ),
        (
            "UPDATE outbox SET kind=x'707269766174' WHERE id='o1'",
            "UPDATE outbox SET kind='accounts.sync' WHERE id='o1'",
            "of type Blob, not Text",
        ),
        (
            "INSERT INTO outbox VALUES(NULL,'private','{}','t',NULL,0,NULL)",
            "DELETE FROM outbox WHERE id IS NULL",
            "table outbox, row id=NULL does not fit into Postgres: Postgres says 23502, table outbox",
        ),
    ] {
        world.sqlite().execute_batch(change).unwrap();
        let before = photograph(world.old());
        let message = world.stops(false).await;
        assert!(message.contains(expected), "{change}: {message}");
        assert!(!message.contains("priv"), "{message}");
        assert_eq!(world.count("idempotency").await, 0, "{change}");
        assert_eq!(photograph(world.old()), before);
        world.sqlite().execute_batch(back).unwrap();
    }
    for name in [
        "packages/notes.txt",
        "media/first/notes.txt",
        "media/notes.txt",
    ] {
        std::fs::write(world.old().join(name), "?").unwrap();
        let message = world.stops(false).await;
        assert!(
            message.contains(name) && message.contains("does not know"),
            "{message}"
        );
        std::fs::remove_file(world.old().join(name)).unwrap();
    }
    world.go(false).await.unwrap();
    assert_moved(&world).await;
}

#[tokio::test]
async fn an_older_database_moves_too() {
    let Some(mut world) = world().await else {
        return;
    };
    fill(&mut world);
    world
        .sqlite()
        .execute_batch(
            "DROP TABLE report_screenshots; DROP TABLE app_user_storage; DROP TABLE catalog_presentation_updates;
             ALTER TABLE sessions DROP COLUMN refresh_key; ALTER TABLE oauth_pending DROP COLUMN origin;",
        )
        .unwrap();
    let report = world.go(false).await.unwrap();
    let notes = report.notes.join("\n");
    for text in [
        "no table report_screenshots",
        "no table app_user_storage",
        "no table catalog_presentation_updates",
        "Table sessions has no column refresh_key",
        "Table oauth_pending has no column origin",
    ] {
        assert!(notes.contains(text), "{notes}");
    }
    assert_eq!(world.count("report_screenshots").await, 0);
    let origins: Vec<String> = sqlx::query_scalar("SELECT origin FROM oauth_pending")
        .fetch_all(&world.pool)
        .await
        .unwrap();
    assert_eq!(origins, ["", ""]);
}

/// The layout of `deploy/backup.py`: the unpacked archive with `apps.sqlite` and
/// `manifest.json`, and the files below `objects` downloaded next to them.
#[tokio::test]
async fn a_backup_moves_too_and_must_be_complete() {
    let Some(mut world) = world().await else {
        return;
    };
    fill(&mut world);
    let backup = tempfile::tempdir().unwrap();
    let database = backup.path().join("apps.sqlite");
    world
        .sqlite()
        .execute("VACUUM INTO ?1", [database.to_str().unwrap()])
        .unwrap();
    let mut objects = serde_json::Map::new();
    for (path, (sha256, ..)) in photograph(world.old()) {
        let name = path.strip_prefix(world.old()).unwrap().to_str().unwrap();
        let last = name.rsplit('/').next().unwrap();
        if path.is_dir() || last.trim_end_matches(".mime").len() != 64 {
            continue;
        }
        let to = backup.path().join(name);
        std::fs::create_dir_all(to.parent().unwrap()).unwrap();
        let size = std::fs::copy(&path, &to).unwrap();
        objects.insert(name.into(), json!({"size":size,"sha256":sha256}));
    }
    let list = json!({"version":1,"database_sha256":hash(&std::fs::read(&database).unwrap()),"objects":objects});
    let manifest = backup.path().join("manifest.json");
    std::fs::write(&manifest, list.to_string()).unwrap();
    let options = |missing_is_known| Options {
        from: backup.path().into(),
        database_file: None,
        check_only: false,
        missing_is_known,
    };
    let go =
        async |missing_is_known| run(&options(missing_is_known), &world.pool, &world.files).await;
    let stops = async |text: &str| {
        let message = format!("{:#}", go(true).await.err().unwrap());
        assert!(message.contains(text), "{message}");
    };
    // The file of r5 is named by the catalog and is not there.
    let message = format!("{:#}", go(false).await.err().unwrap());
    assert!(
        message.contains("1 files that the old catalog names are not in"),
        "{message}"
    );
    assert_eq!(world.count("outbox").await, 0);

    let one = |ending: &str| {
        let name = objects.keys().find(|name| name.ends_with(ending)).unwrap();
        backup.path().join(name)
    };
    let some_type = one(".mime");
    let bytes = std::fs::read(&some_type).unwrap();
    std::fs::write(&some_type, "image/xxx").unwrap();
    stops("files of this backup are missing").await;
    std::fs::write(&some_type, &bytes).unwrap();
    let package = backup.path().join(
        objects
            .keys()
            .find(|name| name.starts_with("packages/"))
            .unwrap(),
    );
    let bytes = std::fs::read(&package).unwrap();
    std::fs::remove_file(&package).unwrap();
    stops("1 of ").await;
    std::fs::write(&package, &bytes).unwrap();
    std::fs::write(
        &manifest,
        json!({"version":1,"database_sha256":"other","objects":objects}).to_string(),
    )
    .unwrap();
    stops("is not the database that").await;
    assert_eq!(world.count("outbox").await, 0);

    std::fs::write(&manifest, list.to_string()).unwrap();
    let report = go(true).await.unwrap();
    assert!(report.left.iter().any(|l| l.starts_with("manifest.json")));
    assert_moved(&world).await;
}

/// A picture that the catalog links to counts as missing too.
#[tokio::test]
async fn a_missing_picture_stops_it() {
    let Some(mut world) = world().await else {
        return;
    };
    fill(&mut world);
    let (there, gone) = (hash(b"the same picture"), hash(b"nowhere"));
    let mut document: serde_json::Value = serde_json::from_str(
        &world
            .sqlite()
            .query_row("SELECT document FROM catalog", [], |r| {
                r.get::<_, String>(0)
            })
            .unwrap(),
    )
    .unwrap();
    let links = |app: &str| {
        json!([
            format!("/v1/apps/{app}/media/{there}"),
            format!("https://x.example/v1/apps/{app}/media/{gone}?a=b")
        ])
    };
    document["apps"]["first"]["carousel"] = links("first");
    world
        .sqlite()
        .execute("UPDATE catalog SET document=?1", [document.to_string()])
        .unwrap();
    let options = Options {
        from: world.old().into(),
        database_file: None,
        check_only: false,
        missing_is_known: false,
    };
    let error = run(&options, &world.pool, &world.files).await.err();
    let message = format!("{:#}", error.unwrap());
    // The picture, and the file of r5.
    assert!(
        message.contains("2 files that the old catalog"),
        "{message}"
    );
    assert!(message.contains(&media_key("first", &gone)), "{message}");
}

/// A server that was killed leaves its last changes in a file next to the database.
#[tokio::test]
async fn changes_still_waiting_next_to_the_database_come_along() {
    let Some(mut world) = world().await else {
        return;
    };
    fill(&mut world);
    let killed = tempfile::tempdir().unwrap();
    let writer = world.sqlite();
    writer
        .execute_batch(
            "PRAGMA wal_autocheckpoint=0; UPDATE outbox SET last_error='in the wal' WHERE id='o1';",
        )
        .unwrap();
    for name in ["apps.sqlite", "apps.sqlite-wal"] {
        std::fs::copy(world.old().join(name), killed.path().join(name)).unwrap();
    }
    drop(writer);
    let before = photograph(killed.path());
    let options = Options {
        from: world.old().into(),
        database_file: Some(killed.path().join("apps.sqlite")),
        check_only: false,
        missing_is_known: true,
    };
    let report = run(&options, &world.pool, &world.files).await.unwrap();
    assert!(
        report
            .notes
            .iter()
            .any(|n| n.contains("not stopped cleanly"))
    );
    let text: String = sqlx::query_scalar("SELECT last_error FROM outbox WHERE id='o1'")
        .fetch_one(&world.pool)
        .await
        .unwrap();
    assert_eq!(text, "in the wal");
    assert_eq!(photograph(killed.path()), before);
}

#[tokio::test]
async fn a_place_that_is_in_use_is_never_overwritten() {
    let Some(mut world) = world().await else {
        return;
    };
    fill(&mut world);
    // What `migrate` wrote for the same key is replaced by the old row.
    let public: String = world
        .sqlite()
        .query_row(
            "SELECT public_key FROM signing_keys WHERE key_id='k-2026'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    world
        .sql(&format!(
            "INSERT INTO signing_keys VALUES ('k-2026','{public}','today','[]')"
        ))
        .await;
    world.go(false).await.unwrap();
    assert_moved(&world).await;

    // A server changed the catalog afterwards.
    world
        .sql("UPDATE catalog SET document='{\"apps\":{\"new\":{}}}', revision=2")
        .await;
    let message = world.stops(false).await;
    assert!(
        message.contains("table catalog, row id=1: column document"),
        "{message}"
    );
    let document: String = sqlx::query_scalar("SELECT document FROM catalog")
        .fetch_one(&world.pool)
        .await
        .unwrap();
    assert_eq!(document, "{\"apps\":{\"new\":{}}}");

    // An empty catalog that a server already saved once is not filled either.
    world
        .sql(
            "UPDATE catalog SET document='{\"apps\":{},\"invites\":[],\"reports\":[]}', revision=3",
        )
        .await;
    world.stops(false).await;
    // Tables of an unfinished update.
    world.sql("DROP TABLE _sqlx_migrations").await;
    let message = world.stops(false).await;
    assert!(message.contains("apps-server migrate"), "{message}");
}

#[tokio::test]
async fn two_moves_at_once_do_not_disturb_each_other() {
    let Some(mut world) = world().await else {
        return;
    };
    fill(&mut world);
    let (one, two) = tokio::join!(world.go(false), world.go(false));
    one.unwrap();
    two.unwrap();
    assert_moved(&world).await;
}

/// The list in `tables.rs` names everything that both databases have.
#[tokio::test]
async fn the_list_of_tables_is_complete() {
    let Some(world) = world().await else {
        return;
    };
    let new: Vec<(String, String)> = sqlx::query_as(
        "SELECT table_name::text, column_name::text FROM information_schema.columns WHERE table_schema='public'",
    )
    .fetch_all(&world.pool)
    .await
    .unwrap();
    let known = |table: &str, column: &str| {
        silicon_apps_move_data::tables::TABLES
            .iter()
            .any(|t| t.name == table && t.columns.iter().any(|c| c.name == column))
    };
    let only_new: std::collections::BTreeSet<_> = new
        .iter()
        .filter(|(table, column)| !known(table, column))
        .map(|(table, column)| match table.as_str() {
            "catalog" | "oauth_pending" | "outbox" => format!("{table}.{column}"),
            _ => table.clone(),
        })
        .collect();
    assert_eq!(
        only_new.into_iter().collect::<Vec<_>>(),
        [
            "_sqlx_migrations",
            "catalog.revision",
            "data_moves",
            "oauth_pending.browser_hash",
            "oauth_pending.claimed_until",
            "oauth_pending.finished",
            "open_streams",
            "outbox.claimed_until_ms",
            "rate_limits"
        ]
    );
    let count: usize = silicon_apps_move_data::tables::TABLES
        .iter()
        .map(|t| t.columns.len())
        .sum();
    assert_eq!(new.iter().filter(|(t, c)| known(t, c)).count(), count);
}
