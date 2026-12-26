mod auth;
pub mod catalog_presentation;
pub mod config;
pub mod discovery;
pub mod error;
pub mod events;
pub mod friendliness;
mod integrations;
pub mod model;
mod moved_links;
mod objects;
pub mod ratelimit;
pub mod reports;
pub mod routes;
pub mod signing;
pub mod store;
pub mod subscriptions;
pub mod ting;
pub mod user_storage;

use axum::{
    Extension, Json, Router,
    body::{Body, Bytes, HttpBody},
    extract::State,
    http::{HeaderMap, Method, Uri},
    response::{IntoResponse, Response},
    routing::{any, get},
};
use config::Config;
use error::{ApiError, Result};
use http_body_util::{BodyExt, Limited};
use model::*;
use serde_json::{Value, json};
use silicon_accounts_client::AccountsClient;
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
};
use store::{Mutation, Prepared, Store, hash, str_field};

pub struct AppState {
    pub config: Config,
    pub store: Mutex<Store>,
    pub accounts: AccountsClient,
    /// The Accounts sign-in configuration, and when it was read.
    pub accounts_provider: Mutex<Option<(std::time::Instant, Arc<auth::Provider>)>>,
    pub http: reqwest::Client,
    pub mutation_gate: tokio::sync::Mutex<()>,
    pub identity_cache: Mutex<BTreeMap<String, (std::time::Instant, Identity)>>,
    pub limiter: ratelimit::Limiter,
    /// Signs every release package Apps serves.
    pub signer: Arc<signing::Keyring>,
    /// Last isolated-runner reachability check: when, result, RFC 3339 time.
    pub runner_probe: Mutex<Option<(std::time::Instant, bool, String)>>,
    pub ting: Option<ting::Publisher>,
}
pub type Shared = Arc<AppState>;
impl AppState {
    pub fn new(config: Config) -> Result<Shared> {
        config.validate_dev_boundary()?;
        let ting = ting::Publisher::configured(&config)?;
        std::fs::create_dir_all(config.data_dir.join("packages"))
            .map_err(|_| ApiError::unavailable("Cannot create Apps data directory."))?;
        let mut store = Store::open(&config.data_dir.join("apps.sqlite"))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&config.data_dir, std::fs::Permissions::from_mode(0o700))
                .map_err(|_| ApiError::unavailable("Cannot secure Apps data directory."))?;
            std::fs::set_permissions(
                config.data_dir.join("apps.sqlite"),
                std::fs::Permissions::from_mode(0o600),
            )
            .map_err(|_| ApiError::unavailable("Cannot secure Apps database."))?;
        }
        store.connection.execute_batch("CREATE TABLE IF NOT EXISTS sessions(id TEXT PRIMARY KEY,access_token TEXT NOT NULL,refresh_token TEXT,expires_at INTEGER NOT NULL); CREATE TABLE IF NOT EXISTS oauth_pending(state TEXT PRIMARY KEY,verifier TEXT NOT NULL,return_to TEXT NOT NULL,expires_at INTEGER NOT NULL);")?;
        {
            let has_origin: bool = store.connection.query_row("SELECT EXISTS(SELECT 1 FROM pragma_table_info('oauth_pending') WHERE name='origin')", [], |r| r.get(0))?;
            if !has_origin {
                store.connection.execute_batch(
                    "ALTER TABLE oauth_pending ADD COLUMN origin TEXT NOT NULL DEFAULT ''",
                )?;
            }
        }
        if !store.connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('sessions') WHERE name='refresh_key')",
            [],
            |r| r.get::<_, bool>(0),
        )? {
            store
                .connection
                .execute_batch("ALTER TABLE sessions ADD COLUMN refresh_key TEXT")?;
        }
        store.migrate_silicon_apps_id()?;
        let moved = moved_links::update(&mut store)?;
        if moved > 0 {
            eprintln!("Pointed {moved} saved links at the backends' own addresses.");
        }
        let signer = Arc::new(signing::Keyring::load(&config)?);
        signer.record(&store.connection)?;
        {
            // Sign what was published before signing existed, and re-sign
            // after a key rotation, so every served package is signed by the
            // active key.
            let mut c = store.catalog()?;
            let inspected = signing::inspect_packages(&mut c, &config.data_dir.join("packages"));
            let signed = signing::sign_catalog(&mut c, &signer);
            if inspected + signed > 0 {
                store.connection.execute(
                    "UPDATE catalog SET document=?1 WHERE id=1",
                    [serde_json::to_string(&c).unwrap()],
                )?;
                eprintln!(
                    "Release signing: read {inspected} package install scripts and signed {signed} release packages with {}.",
                    signer.active_id()
                );
            }
        }
        store.signer = Some(signer.clone());
        store.reviewers = std::env::var("APPS_FRIENDLINESS_REVIEWERS")
            .unwrap_or_default()
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect();
        let accounts =
            AccountsClient::new(&config.accounts_url).map_err(|e| ApiError::bad(e.to_string()))?;
        let http = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(180))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|e| ApiError::bad(e.to_string()))?;
        let limiter = ratelimit::Limiter::new(
            config.rate_limit_reads_per_minute,
            config.rate_limit_writes_per_minute,
            config.rate_limit_streams,
        );
        Ok(Arc::new(Self {
            limiter,
            signer,
            runner_probe: Mutex::new(None),
            accounts_provider: Mutex::new(None),
            ting,
            config,
            identity_cache: Mutex::new(BTreeMap::new()),
            store: Mutex::new(store),
            accounts,
            http,
            mutation_gate: tokio::sync::Mutex::new(()),
        }))
    }
}
pub fn router(state: Shared) -> Router {
    Router::new()
        .route(
            "/health",
            get(|| async {
                Json(
                    json!({"status":"ok","service":"silicon-apps","version":env!("CARGO_PKG_VERSION")}),
                )
            }),
        )
        .route("/openapi.json", get(discovery::openapi))
        .route("/v1/openapi.json", get(discovery::openapi))
        .route("/.well-known/agent.json", get(discovery::agent_card))
        .route("/.well-known/agent-card.json", get(discovery::agent_card))
        .route(signing::KEYS_PATH, get(discovery::signing_keys))
        .route(
            "/install.sh",
            get(|| discovery::installer(include_str!("../../../scripts/install.sh"))),
        )
        .route(
            "/install.ps1",
            get(|| discovery::installer(include_str!("../../../scripts/install.ps1"))),
        )
        .route("/v1/{*path}", any(handle))
        .fallback(discovery::not_found)
        .method_not_allowed_fallback(discovery::method_not_allowed)
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            discovery::negotiate,
        ))
        .with_state(state)
}
const MAX_MEDIA_BYTES: usize = 100 * 1024 * 1024;
const MEDIA_SIZE: &str = "Media must contain 1 byte to 100 MiB.";
/// The request's `Idempotency-Key`, required on every catalog mutation.
pub(crate) fn idempotency_key(headers: &HeaderMap) -> Result<&str> {
    headers
        .get("Idempotency-Key")
        .and_then(|v| v.to_str().ok())
        .filter(|v| (8..=200).contains(&v.len()) && v.bytes().all(|b| (33..=126).contains(&b)))
        .ok_or_else(|| {
            ApiError::bad(
                "Every mutation requires an Idempotency-Key containing 8 to 200 printable non-space characters.",
            )
        })
}
/// Read the request body, up to the most its route accepts. Packages and media
/// are large, so their sender must be allowed to upload before any of it is read.
async fn read_body(
    s: &Shared,
    method: &Method,
    path: &str,
    headers: &HeaderMap,
    body: &mut Body,
) -> Result<Bytes> {
    const MIB: usize = 1024 * 1024;
    let p: Vec<_> = path.split('/').collect();
    let (limit, too_large) = match (method.as_str(), p.as_slice()) {
        ("POST", ["apps", _, "packages", _]) => {
            authorize_upload(s, method, path, &p, headers).await?;
            let error = ApiError::new(
                axum::http::StatusCode::PAYLOAD_TOO_LARGE,
                "payload_too_large",
                "The request body is larger than this route accepts.",
                "Send at most 512 MiB for one package.",
            );
            (512 * MIB, error)
        }
        ("POST", ["apps", _, "media"]) => {
            authorize_upload(s, method, path, &p, headers).await?;
            (MAX_MEDIA_BYTES, ApiError::bad(MEDIA_SIZE))
        }
        ("POST", ["reports"]) => (
            reports::MAX_REQUEST_BYTES,
            ApiError::bad("A report with its screenshot is limited to 8 MiB."),
        ),
        (_, ["auth", ..]) => (
            64 * 1024,
            ApiError::bad("Auth requests are limited to 64 KiB."),
        ),
        _ => (
            2 * MIB,
            ApiError::bad("JSON requests are limited to 2 MiB."),
        ),
    };
    match Limited::new(body, limit).collect().await {
        Ok(body) => Ok(body.to_bytes()),
        Err(_) => Err(too_large),
    }
}
/// Take in what the sender of an already answered request is still sending, and
/// keep none of it. Closing the connection right away would often lose the
/// answer: the sender, or the proxy in front, would see only a broken connection.
fn discard(mut body: Body) {
    tokio::spawn(tokio::time::timeout(
        std::time::Duration::from_secs(5),
        async move { while let Some(Ok(_)) = body.frame().await {} },
    ));
}
/// Whether this request may upload to its app, from its headers alone. The
/// mutation checks everything again once the body has arrived, because access
/// can change during a long upload.
async fn authorize_upload(
    s: &Shared,
    method: &Method,
    path: &str,
    p: &[&str],
    headers: &HeaderMap,
) -> Result<()> {
    auth::check_csrf(s, headers)?;
    idempotency_key(headers)?;
    let token = auth::bearer(s, headers).await?;
    let who = auth::authoring_identity(s, token.as_deref(), method, path).await?;
    let app = s.store.lock().unwrap().app(p[1])?;
    store::authorize_retry(&app, who.as_ref(), method.as_str(), p)
}
async fn handle(
    State(s): State<Shared>,
    client: Option<Extension<ratelimit::ClientKey>>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    mut body: Body,
) -> Response {
    // Silicon Apps records no telemetry. Installed CLIs and the store still
    // send `X-Apps-Telemetry` (on, off or absent); it is accepted and ignored.
    let client = client
        .map(|Extension(key)| key)
        .unwrap_or(ratelimit::ClientKey(None));
    let mut result = match dispatch(s.clone(), method, uri, headers, &mut body, client).await {
        Ok(r) => r,
        Err(e) => e.into_response(),
    };
    if !body.is_end_stream() {
        discard(body);
    }
    let streaming = result
        .headers()
        .get("Content-Type")
        .is_some_and(|v| v.as_bytes().starts_with(b"text/event-stream"));
    result.headers_mut().insert(
        "Cache-Control",
        if streaming {
            "private, no-store, no-transform"
        } else {
            "private, no-store"
        }
        .parse()
        .unwrap(),
    );
    result
        .headers_mut()
        .insert("X-Content-Type-Options", "nosniff".parse().unwrap());
    result
        .headers_mut()
        .insert("Vary", "Authorization, Cookie, Origin".parse().unwrap());
    result
}

async fn dispatch(
    s: Shared,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: &mut Body,
    client: ratelimit::ClientKey,
) -> Result<Response> {
    let path = uri
        .path()
        .strip_prefix("/v1/")
        .ok_or_else(ApiError::missing)?;
    if path == "apps/apps" || path.starts_with("apps/apps/") {
        if method == Method::GET {
            let target = format!(
                "/v1/apps/{APP_ID}{}{}",
                &path[9..],
                uri.query().map(|q| format!("?{q}")).unwrap_or_default()
            );
            return Ok(axum::response::Redirect::permanent(&target).into_response());
        }
        return Err(ApiError::new(
            axum::http::StatusCode::GONE,
            "app_id_migrated",
            "Silicon Apps now uses the app ID silicon-apps.",
            "Upgrade the CLI using the public installer, then use silicon-apps as the app ID.",
        ));
    }
    // The route table is the contract: anything else is refused before
    // credentials are read or another service is contacted.
    if routes::find(method.as_str(), uri.path()).is_none() {
        return Err(ApiError::missing());
    }
    let q: BTreeMap<String, String> =
        serde_urlencoded::from_str(uri.query().unwrap_or_default())
            .map_err(|_| ApiError::bad("Query parameters are invalid."))?;
    if path == "capabilities" {
        return Ok(Json(discovery::capabilities(&s, &q).await?).into_response());
    }
    let raw = read_body(&s, &method, path, &headers, body).await?;
    if path.starts_with("auth/") {
        return auth::handle_auth(&s, path, &method, &q, &headers, &raw).await;
    }
    if let ["reports", report_id, "screenshot"] = path.split('/').collect::<Vec<_>>().as_slice() {
        // The maintainers' mailed link; its key is the only credential.
        let key = q.get("key").map(String::as_str).unwrap_or_default();
        let (content_type, name, bytes) = s
            .store
            .lock()
            .unwrap()
            .report_screenshot(report_id, key)?
            .ok_or_else(ApiError::missing)?;
        let file: String = name
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || ".-_ ".contains(c) {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        return Ok((
            [
                ("Content-Type", content_type),
                (
                    "Content-Disposition",
                    format!("inline; filename=\"{file}\""),
                ),
                ("X-Content-Type-Options", "nosniff".into()),
                (
                    "Content-Security-Policy",
                    "default-src 'none'; sandbox".into(),
                ),
                ("Referrer-Policy", "no-referrer".into()),
                ("Cache-Control", "private, no-store".into()),
            ],
            bytes,
        )
            .into_response());
    }
    let storage_path: Vec<_> = path.split('/').collect();
    if let ["apps", app, "storage", "users", user, ..] = storage_path.as_slice() {
        let result = user_storage::handle(
            &s,
            &method,
            app,
            user,
            storage_path.last() == Some(&"reset"),
            &headers,
            &raw,
        )
        .await;
        let mut response = match result {
            Ok(response) => response,
            Err(error) => error.into_response(),
        };
        response
            .headers_mut()
            .insert("Cache-Control", "no-store".parse().unwrap());
        return Ok(response);
    }
    let token = auth::bearer(&s, &headers).await?;
    let mut who = auth::authoring_identity(&s, token.as_deref(), &method, path).await?;
    if let Some(who) = &who
        && who.app_audience != model::CATALOG_AUDIENCE
    {
        integrations::refresh_identity(&s, who)?;
    }
    if path == "session" && method == Method::GET {
        return Ok(Json(json!({"authenticated":who.is_some(),"account":who})).into_response());
    }
    if path == "organizations" {
        let actor = who.as_ref().ok_or_else(ApiError::auth)?;
        if let Some(error) = &actor.publishing_error {
            return Err(ApiError::unavailable(error));
        }
        return Ok(Json(json!(actor.publishing)).into_response());
    }
    let p: Vec<_> = path.trim_matches('/').split('/').collect();
    if p[0] == "friendliness" {
        // Even an idempotent retry requires a current team grant.
        s.store.lock().unwrap().require_reviewer(who.as_ref())?;
    }
    if p[0] == "keys" {
        return signing::handle(&s, &method, &p, &headers, &raw, who.as_ref()).await;
    }
    if p[0] == "subscriptions" {
        return subscriptions::handle(&s, &method, &p, &q, &headers, &raw, who.as_ref()).await;
    }
    let feed = match p.as_slice() {
        ["events"] | ["events", "stream"] => Some(match q.get("subscription") {
            Some(id) if !id.is_empty() => events::Feed::Subscription(id.clone()),
            _ => events::Feed::Account,
        }),
        ["apps", app, "events"] | ["apps", app, "events", "stream"] => {
            Some(events::Feed::App((*app).to_owned()))
        }
        _ => None,
    };
    if let Some(feed) = feed {
        let reader = events::authorize(&s, who.as_ref(), &feed)?;
        if p.last() == Some(&"stream") {
            let guard = s.limiter.open_stream(&client)?;
            return events::stream(&s, reader, feed, &q, &headers, guard).await;
        }
        return Ok(Json(events::list(&s, &reader, feed, &q)?).into_response());
    }
    if path == "targets" && method == Method::GET {
        let c = s.store.lock().unwrap().catalog()?;
        let selected: Vec<_> = q
            .get("targets")
            .map(|v| v.split(',').collect())
            .unwrap_or_default();
        let reach = c
            .platforms
            .values()
            .filter(|targets| targets.iter().any(|t| selected.contains(&t.as_str())))
            .count();
        return Ok(Json(json!({"items":TARGETS.iter().map(|t|json!({"target":t,"population":c.platforms.values().filter(|targets|targets.iter().any(|v|v==t)).count(),"runner_available":s.config.runner_url.is_some()&&s.config.runner_targets.iter().any(|x|x==t)})).collect::<Vec<_>>(),"total_population":c.platforms.len(),"total_reach":reach,"source":"registered_accounts"})).into_response());
    }
    if path.starts_with("apps/availability/") && method == Method::GET {
        let id = path.strip_prefix("apps/availability/").unwrap();
        if id.contains('/') {
            return Err(ApiError::missing());
        }
        let local = s.store.lock().unwrap().catalog()?;
        // A historical Accounts ID is available only to its configured owner,
        // signed in; anyone else gets the answer for an invalid ID.
        let valid = valid_app_id(id) || s.config.historical_app_ids.allows(id, who.as_ref());
        let available = valid && !reserved_app_id(id) && !local.apps.contains_key(id);
        let available = available && integrations::registry_available(&s, id).await?;
        return Ok(Json(json!({"available":available})).into_response());
    }
    if method == Method::GET {
        if p.len() == 5 && p[0] == "apps" && p[2] == "packages" && p[4] == "download" {
            let app = s.store.lock().unwrap().app(p[1])?;
            if !app.visible(who.as_ref()) {
                return Err(ApiError::missing());
            }
            let pkg = app
                .packages
                .iter()
                .find(|pkg| pkg.id == p[3])
                .ok_or_else(ApiError::missing)?;
            if !app.is_author(who.as_ref()) {
                let containing: Vec<_> = app
                    .releases
                    .iter()
                    .filter(|r| r.package_ids.contains(&pkg.id))
                    .collect();
                if containing.is_empty() {
                    return Err(ApiError::missing());
                }
                // Bytes of withdrawn releases are not served to installers.
                if containing.iter().all(|r| r.is_withdrawn()) {
                    return Err(ApiError::new(
                        axum::http::StatusCode::GONE,
                        "release_withdrawn",
                        "This package belongs only to withdrawn releases.",
                        "Resolve the app again to get the latest good release.",
                    ));
                }
            }
            let bytes = tokio::fs::read(s.config.data_dir.join("packages").join(&pkg.sha256))
                .await
                .map_err(|_| {
                    ApiError::unavailable("The package artifact is unavailable in storage.")
                })?;
            return Ok((
                [
                    ("Content-Type", "application/gzip"),
                    ("Cache-Control", "private, no-store"),
                ],
                bytes,
            )
                .into_response());
        }
        if p.len() == 4 && p[0] == "apps" && p[2] == "media" {
            let app = s.store.lock().unwrap().app(p[1])?;
            if !app.visible(who.as_ref()) {
                return Err(ApiError::missing());
            }
            if p[3].len() != 64 || !p[3].bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err(ApiError::missing());
            }
            let mut base = s.config.data_dir.join("media").join(p[1]);
            if p[1] == APP_ID
                && !base.join(p[3]).is_file()
                && app
                    .history
                    .iter()
                    .any(|event| event.kind == "app.id_migrated")
            {
                base = s.config.data_dir.join("media/apps");
            }
            let mime = tokio::fs::read_to_string(base.join(format!("{}.mime", p[3])))
                .await
                .map_err(|_| ApiError::missing())?;
            let bytes = tokio::fs::read(base.join(p[3]))
                .await
                .map_err(|_| ApiError::missing())?;
            return Ok((
                [
                    ("Content-Type", mime),
                    ("X-Content-Type-Options", "nosniff".into()),
                    ("Cache-Control", "private, no-store".into()),
                ],
                bytes,
            )
                .into_response());
        }
        if p.len() == 3 && p[0] == "apps" && p[2] == "webhook" {
            let app = s.store.lock().unwrap().app(p[1])?;
            if app.deleted_at.is_some() {
                return Err(ApiError::missing());
            }
            if !app.permits(who.as_ref(), silicon_publishing_policy::Permission::Manage) {
                return Err(ApiError::forbidden());
            }
            let t = token.as_deref().ok_or_else(ApiError::auth)?;
            let result = s
                .accounts
                .with_token(t)
                .app(p[1])
                .webhook_settings()
                .await
                .map_err(integrations::accounts_error)?;
            return Ok(Json(result).into_response());
        }
        let result = s.store.lock().unwrap().read(path, &q, who.as_ref())?;
        let result = integrations::refresh_view_identities(&s, result).await?;
        return Ok(Json(result).into_response());
    }
    if ![Method::POST, Method::PUT, Method::PATCH, Method::DELETE].contains(&method) {
        return Err(ApiError::missing());
    }
    if !store::mutation_route_exists(method.as_str(), &p) {
        return Err(ApiError::missing());
    }
    auth::check_csrf(&s, &headers)?;
    let key = idempotency_key(&headers)?;
    let _guard = s.mutation_gate.lock().await;
    let actor_uuid = who
        .as_ref()
        .map(|i| i.uuid.clone())
        .unwrap_or_else(|| "anonymous".into());
    let actor = actor_uuid.as_str();
    let digest = hash(&raw);
    let upload = p.len() == 4 && p[0] == "apps" && p[2] == "packages";
    let author_signature = if upload {
        author_upload_signature(&headers, who.as_ref())?
    } else {
        None
    };
    let platform_confirmed = if upload {
        match headers.get("X-Apps-Platform-Confirmed") {
            None => false,
            Some(value) if value == "true" => true,
            Some(_) => {
                return Err(ApiError::bad(
                    "X-Apps-Platform-Confirmed must be true when confirming platform checks.",
                ));
            }
        }
    } else {
        false
    };
    // The early replay lookup and the committed mutation must use the same digest.
    let mut mutation_digest = match &author_signature {
        Some(a) => format!("{}:{}:{}", digest, a.key_id, a.signature),
        None => digest.clone(),
    };
    if platform_confirmed {
        mutation_digest.push_str(":platform-confirmed");
    }
    let fingerprint = format!("{}:{}:{}", method.as_str(), path, mutation_digest);
    s.store.lock().unwrap().expire_secret_replays()?;
    s.store
        .lock()
        .unwrap()
        .pending_secret(actor, key, &fingerprint)?;
    let media = p.len() == 3 && p[0] == "apps" && p[2] == "media";
    let mut body: Value = if upload || media || raw.is_empty() {
        json!({})
    } else {
        serde_json::from_slice(&raw)
            .map_err(|e| ApiError::bad(format!("Request JSON is invalid: {e}")))?
    };
    if p == ["apps"] && body.get("organization_id").is_none() {
        let identity = who.as_ref().ok_or_else(ApiError::auth)?;
        if let Some(id) = identity
            .publishing
            .default_publisher(&identity.id)
            .map_err(ApiError::bad)?
        {
            body["organization_id"] = json!(id);
        }
    }
    // Receipts do not retain permissions after an organization or team change.
    if p.len() >= 2 && p[0] == "apps" && !matches!(p.get(2), Some(&"installs" | &"review")) {
        let app = s.store.lock().unwrap().app(p[1])?;
        store::authorize_retry(&app, who.as_ref(), method.as_str(), &p)?;
        if app.uses_organization_permissions(who.as_ref()) {
            if let Some(error) = who.as_ref().and_then(|w| w.publishing_error.as_deref()) {
                return Err(ApiError::unavailable(error));
            }
            if !app.permits(
                who.as_ref(),
                store::mutation_permission(method.as_str(), &p),
            ) {
                return Err(ApiError::forbidden());
            }
        }
    }
    if p == ["apps"]
        && let Some(org) = body.get("organization_id").and_then(Value::as_str)
    {
        let w = who.as_ref().ok_or_else(ApiError::auth)?;
        if let Some(error) = &w.publishing_error {
            return Err(ApiError::unavailable(error));
        }
        if !w.publishing.allows(
            org,
            silicon_publishing_policy::ResourceKind::Apps,
            &Default::default(),
            silicon_publishing_policy::Permission::Create,
        ) {
            return Err(ApiError::forbidden());
        }
    }
    if p.len() == 3 && p[0] == "invites" {
        s.store
            .lock()
            .unwrap()
            .authorize_invitation(p[1], who.as_ref().ok_or_else(ApiError::auth)?)?;
    }
    let replay = s.store.lock().unwrap().replay(actor, key, &fingerprint)?;
    if let Some(mut v) = replay {
        if p == ["apps"]
            && let Some(id) = v["app"]["app_id"].as_str()
        {
            let app = s.store.lock().unwrap().app(id)?;
            if app.deleted_at.is_some() {
                return Err(ApiError::missing());
            }
            if !app.is_author(who.as_ref()) {
                return Err(ApiError::forbidden());
            }
            if app.organization_id.is_some() {
                if let Some(object) = v.as_object_mut() {
                    object.remove("app_secret");
                }
            }
        }
        return Ok(([("Idempotent-Replayed", "true")], Json(v)).into_response());
    }
    if p.len() == 3 && p[0] == "apps" && p[2] == "organization-access" {
        let app = s.store.lock().unwrap().app(p[1])?;
        let org = app
            .organization_id
            .as_deref()
            .ok_or_else(|| ApiError::bad("This app has a personal publisher."))?;
        let w = who.as_ref().ok_or_else(ApiError::auth)?;
        let policy: silicon_publishing_policy::ResourcePolicy =
            serde_json::from_value(body.clone())
                .map_err(|_| ApiError::bad("Supply a valid organization resource policy."))?;
        policy.validate().map_err(ApiError::bad)?;
        if !s.config.dev_auth {
            let base = s
                .config
                .organizations_url
                .as_deref()
                .ok_or_else(|| ApiError::unavailable("Organizations is not configured."))?;
            let response = s
                .http
                .post(format!(
                    "{}/v1/integrations/{}/orgs/{org}/publishing-policy/validate",
                    base.trim_end_matches('/'),
                    w.app_audience
                ))
                .timeout(std::time::Duration::from_secs(10))
                .bearer_auth(token.as_deref().ok_or_else(ApiError::auth)?)
                .json(&policy)
                .send()
                .await
                .map_err(|_| {
                    ApiError::unavailable("Organizations could not validate these grants.")
                })?;
            if !response.status().is_success() {
                return Err(ApiError::bad(
                    "Choose current members and teams in this organization.",
                ));
            }
        }
    }
    // Check app authorization before contacting runners, Accounts or mail providers.
    if p.len() >= 3 && p[0] == "apps" && !matches!(p[2], "installs" | "review") {
        let app = s.store.lock().unwrap().app(p[1])?;
        if !app.is_author(who.as_ref()) {
            return Err(ApiError::forbidden());
        }
        if matches!(p[2], "access" | "admin") && !app.is_admin(who.as_ref()) {
            return Err(ApiError::forbidden());
        }
    }
    if media {
        return upload_media(&s, p[1], actor, key, &fingerprint, &headers, raw).await;
    }

    let mut prepared = Prepared::default();
    if p == ["reports"] {
        prepared.report_screenshot = reports::take_screenshot(&mut body, &s.config.public_url)?;
        // Each screenshot is up to 5 MiB in the database; anonymous senders could fill the disk.
        if prepared.report_screenshot.is_some() {
            who.as_ref().ok_or_else(ApiError::auth)?;
        }
    }
    if p == ["apps"] && method == Method::POST
        || p.len() == 4 && p[2] == "secret" && p[3] == "rotate"
    {
        who.as_ref().ok_or_else(ApiError::auth)?;
        prepared.historical_app_id = p.len() == 1
            && body["app_id"]
                .as_str()
                .is_some_and(|id| s.config.historical_app_ids.allows(id, who.as_ref()));
        let pending = s
            .store
            .lock()
            .unwrap()
            .pending_secret(actor, key, &fingerprint)?;
        if pending.is_none()
            && p.len() == 1
            && !integrations::registry_available(&s, str_field(&body, "app_id")?).await?
        {
            return Err(ApiError::conflict(
                "This app_id already exists in Silicon Accounts. Import existing apps instead of creating a duplicate.",
            ));
        }
        prepared.secret =
            Some(pending.clone().unwrap_or_else(|| {
                format!("sa_app_{}", silicon_accounts_client::random_token(32))
            }));
        // Dry-run complete domain validation before an external app registration or secret change.
        let mut c = s.store.lock().unwrap().catalog()?;
        let mut outbox = vec![];
        store::validate_mutation(
            &mut c,
            &Mutation {
                method: method.as_str(),
                path,
                key,
                who: who.as_ref(),
                body: &body,
                digest: &digest,
                prepared: Prepared {
                    secret: prepared.secret.clone(),
                    historical_app_id: prepared.historical_app_id,
                    ..Default::default()
                },
            },
            &mut outbox,
        )?;
        let id = if p.len() == 1 {
            str_field(&body, "app_id")?
        } else {
            p[1]
        };
        let app = c.apps.get(id).unwrap();
        if pending.is_none() {
            s.store.lock().unwrap().reserve_secret(
                actor,
                key,
                &fingerprint,
                id,
                prepared.secret.as_deref().unwrap(),
            )?;
        }
        integrations::sync_app(&s, app, prepared.secret.as_deref()).await?;
    }
    if p.len() >= 3 && p[0] == "apps" && p[2] == "access" {
        for id in body["account_ids"].as_array().into_iter().flatten() {
            let id = id
                .as_str()
                .ok_or_else(|| ApiError::bad("account_ids must contain c:id or si:id strings."))?;
            prepared
                .identities
                .push(integrations::resolve(&s, id).await?);
        }
    }
    if p.len() == 3 && p[0] == "apps" && p[2] == "invites" && method == Method::POST {
        let to = str_field(&body, "to")?.trim();
        if let Some(org) = to.strip_prefix("org:") {
            let w = who.as_ref().ok_or_else(ApiError::auth)?;
            let base = s
                .config
                .organizations_url
                .as_deref()
                .ok_or_else(|| ApiError::unavailable("Organizations is not configured."))?;
            let publisher = silicon_publishing_policy::lookup_publisher(
                base,
                &w.app_audience,
                token.as_deref().ok_or_else(ApiError::auth)?,
                org,
            )
            .await
            .map_err(ApiError::unavailable)?
            .ok_or_else(|| ApiError::bad("Choose an existing organization ID."))?;
            prepared.resolved_organization = Some(publisher.org_id);
        } else if !to.contains('@') {
            prepared
                .identities
                .push(integrations::resolve(&s, to).await?);
        }
        if (to.contains('@') || to.starts_with("c:"))
            && s.config.mail_url.is_none()
            && s.config.accounts_service_token.is_none()
        {
            return Err(ApiError::unavailable(
                "Invitation email delivery is not configured (APPS_MAIL_URL).",
            ));
        }
    }
    if path == "reports" && s.config.mail_url.is_none() && s.config.accounts_service_token.is_none()
    {
        return Err(ApiError::unavailable(
            "Bug report email delivery is not configured (APPS_MAIL_URL).",
        ));
    }
    if upload {
        match integrations::validate_package(
            &s,
            p[1],
            p[3],
            actor,
            &raw,
            key,
            author_signature,
            platform_confirmed,
        )
        .await
        {
            Ok(package) => prepared.package = Some(package),
            Err(error) => {
                if error.status == axum::http::StatusCode::UNPROCESSABLE_ENTITY {
                    s.store.lock().unwrap().validation_failure(
                        p[1],
                        actor,
                        key,
                        &fingerprint,
                        &error,
                    )?;
                }
                return Err(error);
            }
        }
        who = auth::authoring_identity(&s, token.as_deref(), &method, path).await?;
    }
    if p.len() >= 3 && p[0] == "apps" && p[2] == "webhook" {
        let t = token.as_deref().ok_or_else(ApiError::auth)?;
        let session = s.accounts.with_token(t);
        let app = session.app(p[1]);
        let v = if p.len() == 4 && p[3] == "rotate" {
            let secret = app
                .generate_webhook_secret(Some(key))
                .await
                .map_err(integrations::accounts_error)?;
            let raw = serde_json::to_value(secret).unwrap();
            json!({"webhook_secret":raw.get("secret").or_else(||raw.get("webhook_secret"))})
        } else {
            let events: Vec<String> = body
                .get("events")
                .cloned()
                .map(serde_json::from_value)
                .transpose()
                .map_err(|_| ApiError::bad("events must be a list of strings."))?
                .unwrap_or_else(|| {
                    vec![
                        "id_change".into(),
                        "display_name_change".into(),
                        "pfp_change".into(),
                        "access_removed".into(),
                        "account_deleted".into(),
                    ]
                });
            serde_json::to_value(
                app.set_webhook_events(str_field(&body, "url")?, &events, Some(key))
                    .await
                    .map_err(integrations::accounts_error)?,
            )
            .unwrap()
        };
        prepared.webhook = Some(v);
    }
    // Synchronize ownership before acknowledging it, so a removed author immediately loses Accounts configuration rights.
    let sync_change = p.len() == 2 && p[0] == "apps" && method == Method::PATCH
        || p.len() == 2 && p[0] == "apps" && method == Method::DELETE
        || p.len() == 3 && p[0] == "apps" && p[2] == "restore"
        || p.len() == 3 && p[0] == "apps" && p[2] == "organization-access"
        || p.len() >= 3 && p[0] == "apps" && matches!(p[2], "authors" | "admin")
        || p.len() == 3 && p[0] == "invites" && p[2] == "accept";
    if sync_change {
        let mut simulated = s.store.lock().unwrap().catalog()?;
        let mut jobs = vec![];
        store::validate_mutation(
            &mut simulated,
            &Mutation {
                method: method.as_str(),
                path,
                key,
                who: who.as_ref(),
                body: &body,
                digest: &digest,
                prepared: Prepared::default(),
            },
            &mut jobs,
        )?;
        let app_id = if p[0] == "apps" {
            p[1].to_owned()
        } else {
            simulated
                .invites
                .iter()
                .find(|i| i.id == p[1])
                .ok_or_else(ApiError::missing)?
                .app_id
                .clone()
        };
        integrations::sync_app(&s, simulated.apps.get(&app_id).unwrap(), None).await?;
    }
    let (response, replayed) = s.store.lock().unwrap().mutate(Mutation {
        method: method.as_str(),
        path,
        key,
        who: who.as_ref(),
        body: &body,
        digest: &mutation_digest,
        prepared,
    })?;
    Ok((
        [(
            "Idempotent-Replayed",
            if replayed { "true" } else { "false" },
        )],
        Json(response),
    )
        .into_response())
}
/// `X-Apps-Author-Key-Id` and `X-Apps-Author-Signature` on a package upload.
fn author_upload_signature(
    headers: &HeaderMap,
    who: Option<&Identity>,
) -> Result<Option<integrations::AuthorUploadSignature>> {
    let header = |name: &str| {
        headers
            .get(name)
            .and_then(|v| v.to_str().ok())
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(str::to_owned)
    };
    match (
        header("X-Apps-Author-Key-Id"),
        header("X-Apps-Author-Signature"),
    ) {
        (None, None) => Ok(None),
        (Some(key_id), Some(signature)) if key_id.len() <= 64 && signature.len() <= 200 => {
            Ok(Some(integrations::AuthorUploadSignature {
                key_id,
                signature,
                signer_id: who.map(|w| w.id.clone()).unwrap_or_default(),
            }))
        }
        _ => Err(ApiError::bad(
            "Send X-Apps-Author-Key-Id and X-Apps-Author-Signature together, or neither.",
        )),
    }
}
async fn upload_media(
    s: &Shared,
    app_id: &str,
    actor: &str,
    key: &str,
    fingerprint: &str,
    headers: &HeaderMap,
    raw: Bytes,
) -> Result<Response> {
    let mime = headers
        .get("Content-Type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .split(';')
        .next()
        .unwrap_or("");
    if ![
        "image/png",
        "image/jpeg",
        "image/webp",
        "image/gif",
        "video/mp4",
        "video/webm",
    ]
    .contains(&mime)
    {
        return Err(ApiError::bad(
            "Media must be PNG, JPEG, WebP, GIF, MP4 or WebM; SVG is not accepted.",
        ));
    }
    if raw.is_empty() || raw.len() > MAX_MEDIA_BYTES {
        return Err(ApiError::bad(MEDIA_SIZE));
    }
    let signature_ok = match mime {
        "image/png" => raw.starts_with(b"\x89PNG\r\n\x1a\n"),
        "image/jpeg" => raw.starts_with(b"\xff\xd8\xff"),
        "image/gif" => raw.starts_with(b"GIF87a") || raw.starts_with(b"GIF89a"),
        "image/webp" => raw.starts_with(b"RIFF") && raw.get(8..12) == Some(b"WEBP"),
        "video/mp4" => raw.get(4..8) == Some(b"ftyp"),
        "video/webm" => raw.starts_with(b"\x1a\x45\xdf\xa3"),
        _ => false,
    };
    if !signature_ok {
        return Err(ApiError::bad(
            "Media bytes do not match the supplied Content-Type.",
        ));
    }
    let digest = hash(&raw);
    let base = s.config.data_dir.join("media").join(app_id);
    tokio::fs::create_dir_all(&base)
        .await
        .map_err(|_| ApiError::unavailable("Cannot create media storage."))?;
    // Reserve the type first. Identical bytes can satisfy multiple media magic
    // signatures; a retry must never change the type of an existing URL.
    objects::publish(&base.join(format!("{digest}.mime")), mime.as_bytes())
        .await
        .map_err(|error| {
            if error.kind() == std::io::ErrorKind::AlreadyExists {
                ApiError::conflict("These media bytes already have a different Content-Type.")
            } else {
                ApiError::unavailable("Cannot save media metadata.")
            }
        })?;
    objects::publish(&base.join(&digest), &raw)
        .await
        .map_err(|_| ApiError::unavailable("Cannot save media."))?;
    let result = json!({"url":format!("/v1/apps/{app_id}/media/{digest}"),"id":digest,"kind":if mime.starts_with("image/"){"image"}else{"video"},"size":raw.len(),"content_type":mime});
    let mut store = s.store.lock().unwrap();
    let mut c = store.catalog()?;
    let marks = events::marks(&c);
    c.apps.get_mut(app_id).ok_or_else(ApiError::missing)?.event(
        actor,
        "media.uploaded",
        result.clone(),
    );
    c.apps
        .get_mut(app_id)
        .unwrap()
        .history
        .last_mut()
        .unwrap()
        .idempotency_key = Some(key.into());
    let tx = store.connection.transaction()?;
    Store::save_catalog(&tx, &c, &marks)?;
    tx.execute(
        "INSERT INTO idempotency(actor,key,fingerprint,response,created_at) VALUES(?1,?2,?3,?4,?5)",
        rusqlite::params![actor, key, fingerprint, result.to_string(), now()],
    )?;
    tx.commit()?;
    store.notify_events();
    Ok(Json(result).into_response())
}
pub use integrations::start_background;
