//! Shared fixtures for the discovery, event and subscription tests.
#![allow(dead_code)]
use axum::{
    Json, Router,
    body::Body,
    http::{HeaderMap, Request, StatusCode},
    routing::post,
};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use silicon_apps_server::{
    AppState, Shared,
    config::{Config, FileSettings},
    model::*,
    router,
    store::{Mutation, Prepared, Store, hash},
};
use silicon_apps_storage::files::{PACKAGE_TYPE, package_key};
use std::{net::SocketAddr, path::Path, time::Duration};
use tower::ServiceExt;

pub const ALICE: &str = "dev:alice:c:alice";
pub const BOB: &str = "dev:bob:c:bob";
pub const CAROL: &str = "dev:carol:si:carol";

/// The empty Postgres that the tests may use, without a database name.
fn server_url() -> url::Url {
    let url = std::env::var("TEST_DATABASE_URL").expect(
        "TEST_DATABASE_URL is not set. Run the tests with scripts/with-postgres.sh cargo test ...",
    );
    url.parse().unwrap()
}
/// Every test folder has its own database: locks and news belong to a database,
/// so tests never see each other. The same folder is the same database again.
fn database_of(dir: &Path) -> String {
    format!("test_{}", &hash(dir.to_str().unwrap().as_bytes())[..32])
}
pub async fn create_database(config: &Config) {
    let url: url::Url = config.database_url.parse().unwrap();
    let name = url.path().trim_start_matches('/');
    use sqlx::Connection;
    let mut server = sqlx::PgConnection::connect(server_url().as_str())
        .await
        .unwrap();
    let exists: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM pg_database WHERE datname=$1)")
            .bind(name)
            .fetch_one(&mut server)
            .await
            .unwrap();
    if !exists {
        sqlx::query(sqlx::AssertSqlSafe(format!("CREATE DATABASE {name}")))
            .execute(&mut server)
            .await
            .unwrap();
    }
}
/// What a deployment does: `migrate`, then one copy of the server.
pub async fn try_state(config: Config) -> silicon_apps_server::error::Result<Shared> {
    create_database(&config).await;
    silicon_apps_server::migrate(&config).await?;
    AppState::new(config).await
}
pub async fn open_state(config: Config) -> Shared {
    try_state(config).await.unwrap()
}
/// Only the records, without a server around them.
pub async fn open_store(dir: &Path) -> Store {
    let config = config(dir);
    create_database(&config).await;
    let pool = silicon_apps_storage::database::connect(&config.database_url, 3)
        .await
        .unwrap();
    silicon_apps_storage::database::migrate(&pool)
        .await
        .unwrap();
    Store::new(pool)
}
pub async fn new_store() -> Store {
    open_store(tempfile::tempdir().unwrap().path()).await
}
/// Run one statement; returns how many rows it changed.
pub async fn run(store: &Store, sql: &'static str) -> u64 {
    sqlx::query(sql)
        .execute(&store.pool)
        .await
        .unwrap()
        .rows_affected()
}
/// The only value that a query returns.
pub async fn one<T>(store: &Store, sql: &'static str) -> T
where
    T: Send + Unpin,
    (T,): for<'r> sqlx::FromRow<'r, sqlx::postgres::PgRow>,
{
    sqlx::query_scalar(sql)
        .fetch_one(&store.pool)
        .await
        .unwrap()
}
/// The saved catalog, byte for byte.
pub async fn document(store: &Store) -> String {
    one(store, "SELECT document FROM catalog").await
}
/// Replace the saved catalog without any check, as an operator could.
pub async fn put_catalog(store: &Store, document: impl AsRef<str>) {
    sqlx::query("UPDATE catalog SET document=$1,revision=revision+1 WHERE id=1")
        .bind(document.as_ref())
        .execute(&store.pool)
        .await
        .unwrap();
}
pub async fn save_package(state: &Shared, bytes: &[u8]) {
    state
        .files
        .save(
            &package_key(&hash(bytes)),
            bytes.to_vec().into(),
            PACKAGE_TYPE,
        )
        .await
        .unwrap();
}
/// What scripts/migrate_account_uuids.py did once to the SQLite records, for
/// the few places these tests have: new account UUIDs everywhere, and no old
/// event is ever sent again. The script itself has its own tests.
pub async fn renumber_accounts(store: &Store, accounts: &[(&str, &str)]) {
    fn rename(value: Value, accounts: &[(&str, &str)]) -> Value {
        let new = |text: String| {
            let found = accounts.iter().find(|(old, _)| *old == text);
            found.map_or(text, |(_, new)| (*new).to_owned())
        };
        match value {
            Value::String(text) => json!(new(text)),
            Value::Array(items) => items.into_iter().map(|v| rename(v, accounts)).collect(),
            Value::Object(fields) => fields
                .into_iter()
                .map(|(k, v)| (k, rename(v, accounts)))
                .collect::<serde_json::Map<_, _>>()
                .into(),
            other => other,
        }
    }
    let catalog = serde_json::from_str(&document(store).await).unwrap();
    put_catalog(store, rename(catalog, accounts).to_string()).await;
    for (old, new) in accounts {
        for sql in [
            "UPDATE subscriptions SET owner_uuid=$2 WHERE owner_uuid=$1",
            "UPDATE idempotency SET actor=$2 WHERE actor=$1",
            "UPDATE author_keys SET owner_uuid=$2 WHERE owner_uuid=$1",
            "INSERT INTO account_uuid_migrations VALUES($1,$2,'carbon','2026-11-20T00:00:00Z')",
        ] {
            sqlx::query(sql)
                .bind(old)
                .bind(new)
                .execute(&store.pool)
                .await
                .unwrap();
        }
    }
    run(store, "INSERT INTO event_identity_retirements SELECT seq,'2026-11-20T00:00:00Z','account_uuid_migrated' FROM events").await;
    run(store, "UPDATE subscription_deliveries SET status='failed',last_error='account_uuid_migrated: refresh the current app catalog' WHERE status='pending'").await;
}

pub fn config(dir: &Path) -> Config {
    let mut database = server_url();
    database.set_path(&database_of(dir));
    Config {
        bind: "127.0.0.1:0".parse().unwrap(),
        database_url: database.into(),
        database_connections: 5,
        files: FileSettings::Folder(dir.join("files")),
        stop_delay: Duration::from_millis(200),
        data_dir: dir.to_owned(),
        dev_auth: true,
        organizations_url: None,
        accounts_url: "http://127.0.0.1:1".into(),
        accounts_app_secret: None,
        accounts_service_token: None,
        ting_url: None,
        public_url: "http://127.0.0.1:4311".into(),
        pages_url: "http://127.0.0.1:4311".into(),
        pages_key: None,
        allowed_origins: vec!["http://127.0.0.1:4311".into()],
        runner_url: None,
        runner_token: None,
        runner_targets: vec![],
        mail_url: None,
        mail_token: None,
        import_accounts: false,
        historical_app_ids: Default::default(),
        rate_limit_reads_per_minute: 600,
        rate_limit_writes_per_minute: 120,
        rate_limit_streams: 10,
        trusted_proxy_networks: Default::default(),
        signing_keys: None,
        revoked_signing_keys: vec![],
    }
}

/// The document Silicon Accounts publishes about itself, with this stand-in's
/// own address as its issuer name and sign-in page.
pub async fn openid(headers: axum::http::HeaderMap) -> Json<Value> {
    let base = format!("http://{}", headers["host"].to_str().unwrap());
    Json(json!({
        "issuer": base,
        "authorization_endpoint": format!("{base}/authorize"),
        "token_endpoint": format!("{base}/v1/oauth/token"),
        "jwks_uri": format!("{base}/.well-known/jwks.json"),
    }))
}
/// An Accounts stand-in that answers only that document.
pub async fn openid_only() -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let app = Router::new().route(
        "/.well-known/openid-configuration",
        axum::routing::get(openid),
    );
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    base
}

pub struct Response {
    pub status: StatusCode,
    pub headers: HeaderMap,
    pub body: Value,
}
pub async fn send(
    app: &Router,
    method: &str,
    path: &str,
    token: Option<&str>,
    body: Option<Value>,
    key: Option<&str>,
    extra: &[(&str, &str)],
) -> Response {
    let mut b = Request::builder().method(method).uri(path);
    if body.is_some() {
        b = b.header("Content-Type", "application/json");
    }
    if let Some(t) = token {
        b = b.header("Authorization", format!("Bearer {t}"));
    }
    if let Some(k) = key {
        b = b.header("Idempotency-Key", k);
    }
    for (name, value) in extra {
        b = b.header(*name, *value);
    }
    let request = b
        .body(match body {
            Some(v) => Body::from(v.to_string()),
            None => Body::empty(),
        })
        .unwrap();
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    Response {
        status,
        headers,
        body: serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    }
}
pub async fn call(
    app: &Router,
    method: &str,
    path: &str,
    token: Option<&str>,
    body: Value,
    key: Option<&str>,
) -> (StatusCode, Value) {
    let r = send(app, method, path, token, Some(body), key, &[]).await;
    (r.status, r.body)
}

/// Apply a catalog mutation directly, as the HTTP layer does after its checks.
pub async fn mutate(
    state: &Shared,
    who: &str,
    method: &str,
    path: &str,
    key: &str,
    body: Value,
    prepared: Prepared,
) -> Value {
    let identity = Identity {
        publishing: Default::default(),
        publishing_error: None,
        app_audience: String::new(),
        uuid: who.into(),
        id: format!("c:{who}"),
        display_name: who.into(),
        pfp_url: None,
        verified_emails: vec![],
    };
    let digest = hash(body.to_string().as_bytes());
    state
        .store
        .mutate(Mutation {
            method,
            path,
            key,
            who: Some(&identity),
            body: &body,
            digest: &digest,
            prepared,
        })
        .await
        .unwrap()
        .0
}

/// A published app by `author` with the required validated packages and a development
/// release, without a runner. Returns (package_id, development release id).
pub async fn seed_app(
    state: &Shared,
    author: &str,
    app_id: &str,
    tags: &[&str],
    target: &str,
    publish: bool,
) -> (String, String) {
    mutate(
        state,
        author,
        "POST",
        "apps",
        &format!("{app_id}-create"),
        json!({"app_id":app_id,"name":format!("{app_id} app"),"description":"d".repeat(200),"tagline":format!("The {app_id} app")}),
        Prepared {
            secret: Some("secret".into()),
            ..Default::default()
        },
    ).await;
    mutate(
        state,
        author,
        "PATCH",
        &format!("apps/{app_id}"),
        &format!("{app_id}-tags"),
        json!({"tags":tags,"interface_api_documentation_url":"https://example.com/interface-api"}),
        Prepared::default(),
    )
    .await;
    let package_id = format!("{app_id}-{target}-pkg");
    let mut package_ids = vec![];
    let mut targets = vec![target];
    targets.extend(
        REQUIRED_RELEASE_TARGETS
            .into_iter()
            .filter(|t| *t != target),
    );
    for target in targets {
        let bytes = format!("package for {app_id} {target}");
        let package = Package {
            id: format!("{app_id}-{target}-pkg"),
            target: target.into(),
            sha256: hash(bytes.as_bytes()),
            size: bytes.len() as u64,
            command: app_id.into(),
            validation: vec![],
            created_at: now(),
            install_script: None,
            inspected: true,
            author_signature: None,
        };
        save_package(state, bytes.as_bytes()).await;
        package_ids.push(package.id.clone());
        mutate(
            state,
            author,
            "POST",
            &format!("apps/{app_id}/packages/{target}"),
            &format!("{app_id}-package-{target}"),
            json!({}),
            Prepared {
                package: Some(package),
                ..Default::default()
            },
        )
        .await;
    }
    let release = mutate(
        state,
        author,
        "POST",
        &format!("apps/{app_id}/releases"),
        &format!("{app_id}-release"),
        json!({"version":"0.1.0","package_ids":package_ids}),
        Prepared::default(),
    )
    .await;
    if publish {
        mutate(
            state,
            author,
            "POST",
            &format!("apps/{app_id}/publish"),
            &format!("{app_id}-publish"),
            json!({}),
            Prepared::default(),
        )
        .await;
    }
    (package_id, release["id"].as_str().unwrap().to_owned())
}

/// Serve the router on a real loopback port.
pub async fn serve(state: Shared) -> (String, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let app = router(state).into_make_service_with_connect_info::<SocketAddr>();
    let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (base, task)
}
pub async fn fresh() -> (tempfile::TempDir, Shared, Router) {
    let dir = tempfile::tempdir().unwrap();
    let state = open_state(config(dir.path())).await;
    let app = router(state.clone());
    (dir, state, app)
}

/// Minimal SSE reader over a live response.
pub struct Sse {
    response: reqwest::Response,
    buffer: String,
    pub comments: Vec<String>,
}
#[derive(Debug, Clone)]
pub struct SseEvent {
    pub id: String,
    pub event: String,
    pub data: Value,
}
impl Sse {
    pub async fn open(base: &str, path: &str, token: &str, last_event_id: Option<&str>) -> Self {
        let mut request = reqwest::Client::new()
            .get(format!("{base}{path}"))
            .bearer_auth(token);
        if let Some(id) = last_event_id {
            request = request.header("Last-Event-ID", id);
        }
        let response = request.send().await.unwrap();
        assert_eq!(response.status(), 200, "{path}");
        assert!(
            response.headers()["content-type"]
                .to_str()
                .unwrap()
                .starts_with("text/event-stream")
        );
        Self {
            response,
            buffer: String::new(),
            comments: vec![],
        }
    }
    /// The next event, or None when nothing arrives within `wait`.
    pub async fn next(&mut self, wait: Duration) -> Option<SseEvent> {
        let deadline = tokio::time::Instant::now() + wait;
        loop {
            while let Some(end) = self.buffer.find("\n\n") {
                let block: String = self.buffer.drain(..end + 2).collect();
                let (mut id, mut event, mut data) = (String::new(), String::new(), None);
                for line in block.lines() {
                    if let Some(comment) = line.strip_prefix(':') {
                        self.comments.push(comment.trim().to_owned());
                    } else if let Some(v) = line.strip_prefix("id: ") {
                        id = v.into();
                    } else if let Some(v) = line.strip_prefix("event: ") {
                        event = v.into();
                    } else if let Some(v) = line.strip_prefix("data: ") {
                        data = Some(serde_json::from_str(v).unwrap());
                    }
                }
                if let Some(data) = data {
                    return Some(SseEvent { id, event, data });
                }
            }
            let chunk = tokio::time::timeout_at(deadline, self.response.chunk())
                .await
                .ok()?
                .ok()??;
            self.buffer.push_str(&String::from_utf8_lossy(&chunk));
        }
    }
}

/// A fake isolated runner. `accounts_app_id` is what `accounts --json` reports.
pub async fn fake_runner(accounts_app_id: &'static str) -> (String, tokio::task::JoinHandle<()>) {
    let runner = Router::new().route(
        "/validate",
        post(move |Json(body): Json<Value>| async move {
            Json(json!({
                "isolated":true,
                "target":body["target"],
                "validation":[
                    {"command":"--help","exit_code":0,"stdout":"usage: demo","stderr":""},
                    {"command":"accounts --json","exit_code":0,"stdout":json!({"app_id":accounts_app_id}).to_string(),"stderr":""},
                    {"command":"login status --json","exit_code":0,"stdout":"{\"authenticated\":false}","stderr":""}
                ]
            }))
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let task = tokio::spawn(async move { axum::serve(listener, runner).await.unwrap() });
    (url, task)
}
/// A real package archive for `app_id` on `target`.
pub fn package_bytes(app_id: &str, target: &str) -> Vec<u8> {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("bin")).unwrap();
    std::fs::write(
        dir.path().join("apps.yaml"),
        format!(
            "schema_version: 1\napp_id: {app_id}\nversion: 0.1.0\ncommand: {app_id}\ntargets:\n  {target}:\n    binary: bin/{app_id}\n"
        ),
    )
    .unwrap();
    let binary = dir.path().join("bin").join(app_id);
    std::fs::write(&binary, "#!/bin/sh\necho demo\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    silicon_apps_package::pack_directory(dir.path()).unwrap()
}
pub async fn wait_until<F: FnMut() -> bool>(mut check: F, seconds: u64) -> bool {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(seconds);
    while tokio::time::Instant::now() < deadline {
        if check() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    check()
}
/// The same for a check that asks the database.
pub async fn wait_for(mut check: impl AsyncFnMut() -> bool, seconds: u64) -> bool {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(seconds);
    while tokio::time::Instant::now() < deadline {
        if check().await {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    check().await
}
