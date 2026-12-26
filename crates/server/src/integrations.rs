use crate::{
    Shared,
    error::{ApiError, Result},
    model::*,
    moved_links,
    store::{Store, hash},
};
use axum::body::Bytes;
use base64::Engine;
use serde_json::{Value, json};
use silicon_apps_storage::files::{PACKAGE_TYPE, package_key};
use sqlx::{Connection, PgConnection};
use std::time::Duration;

pub fn accounts_error(e: silicon_accounts_client::Error) -> ApiError {
    let status = match &e {
        silicon_accounts_client::Error::Api(e) => axum::http::StatusCode::from_u16(e.status)
            .unwrap_or(axum::http::StatusCode::BAD_GATEWAY),
        silicon_accounts_client::Error::OAuth(e) => axum::http::StatusCode::from_u16(e.status)
            .unwrap_or(axum::http::StatusCode::BAD_GATEWAY),
        _ => axum::http::StatusCode::BAD_GATEWAY,
    };
    ApiError::new(
        status,
        "accounts_error",
        format!("Silicon Accounts: {e}"),
        "Check Accounts connectivity, app registration, credentials and account authorization; retry with the same idempotency key.",
    )
}
pub async fn resolve(s: &Shared, id: &str) -> Result<Identity> {
    if !id.starts_with("c:") && !id.starts_with("si:") {
        return Err(ApiError::bad(
            "Use a c:id or si:id so the account can be resolved to its immutable UUID.",
        ));
    }
    if s.config.dev_auth {
        // Isolated fixture identity mapping, never used by production authentication.
        let name = id.split_once(':').unwrap().1;
        if name.is_empty()
            || !name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        {
            return Err(ApiError::bad("Development account ID is invalid."));
        }
        return Ok(Identity {
            publishing: Default::default(),
            publishing_error: None,
            app_audience: String::new(),
            uuid: name.into(),
            id: id.into(),
            display_name: id.into(),
            pfp_url: None,
            verified_emails: vec![],
        });
    }
    let secret = s.config.accounts_app_secret.as_deref().ok_or_else(|| {
        ApiError::unavailable("APPS_ACCOUNTS_APP_SECRET is required to resolve accounts.")
    })?;
    let account = s
        .accounts
        .as_app(APP_ID, secret)
        .resolve(id)
        .await
        .map_err(accounts_error)?;
    if account.status == "deleted" {
        return Err(ApiError::bad("This account has been deleted."));
    }
    Ok(Identity {
        publishing: Default::default(),
        publishing_error: None,
        app_audience: String::new(),
        uuid: account.uuid,
        id: account.id,
        display_name: account.display_name,
        pfp_url: None,
        verified_emails: vec![],
    })
}
/// Whether Silicon Accounts has no app with this ID. The caller has checked
/// that no registration of its own is on the way.
pub async fn registry_available(s: &Shared, id: &str) -> Result<bool> {
    if reserved_app_id(id) {
        return Ok(false);
    }
    if s.config.dev_auth && s.config.accounts_service_token.is_none() {
        return Ok(true);
    }
    let Some(token) = s.config.accounts_service_token.as_deref() else {
        return Err(ApiError::unavailable(
            "APPS_ACCOUNTS_SERVICE_TOKEN is required to check the global app registry.",
        ));
    };
    let response = s
        .accounts
        .service_list_apps(token)
        .await
        .map_err(accounts_error)?;
    let apps = response["apps"]
        .as_array()
        .ok_or_else(|| ApiError::unavailable("Accounts registry response has no apps list."))?;
    Ok(!apps.iter().any(|a| a["app_id"] == id))
}
/// Silicon Accounts' own apps. Accounts runs their registration itself and refuses to have them synced, so their store
/// listings (logo, links, description) change here alone: syncing them would make every edit of those listings fail.
pub const ACCOUNTS_OWN_APPS: [&str; 2] = ["silicon-accounts", "developer"];

pub async fn sync_app(s: &Shared, app: &App, secret: Option<&str>) -> Result<()> {
    if ACCOUNTS_OWN_APPS.contains(&app.app_id.as_str()) {
        return Ok(());
    }
    if s.config.dev_auth && s.config.accounts_service_token.is_none() {
        return Ok(());
    }
    let token = s.config.accounts_service_token.as_deref().ok_or_else(|| {
        ApiError::unavailable(
            "APPS_ACCOUNTS_SERVICE_TOKEN is required to register apps with Silicon Accounts.",
        )
    })?;
    let mut value = json!({"app_id":app.app_id,"name":app.name,"description":app.description,"logo_url":moved_links::current(&app.logo),"homepage_url":moved_links::current(app.links["website"].as_str().unwrap_or_default()),"owner_uuid":app.admin_uuid,"author_uuids":app.authors.iter().map(|a|a.uuid.clone()).collect::<Vec<_>>()});
    if let Some(secret) = secret {
        value["secret"] = json!(secret);
    }
    value["organization_id"] = json!(app.organization_id);
    value["deleted_at"] = json!(app.deleted_at);
    value["status"] = json!(if app.deleted_at.is_some() {
        "disabled"
    } else {
        "active"
    });
    value["organization_access"] = json!(app.organization_access);
    if app.organization_id.is_some() {
        // Personal author rows are display/history only for organization apps.
        value["owner_uuid"] = Value::Null;
        value["author_uuids"] = json!([]);
    }
    s.accounts
        .service_sync_apps(token, &json!({"apps":[value]}))
        .await
        .map_err(accounts_error)?;
    Ok(())
}
/// An author's signature sent with an upload: key ID and base64 signature.
pub struct AuthorUploadSignature {
    pub key_id: String,
    pub signature: String,
    pub signer_id: String,
}
/// The runner's JSON request, with the package written straight into it: a
/// separate base64 copy of a large package would double the memory it needs.
fn runner_request(
    app_id: &str,
    target: &str,
    digest: &str,
    manifest: &silicon_apps_package::Manifest,
    bytes: &[u8],
) -> String {
    let mut request =
        json!({"app_id":app_id,"target":target,"package_sha256":digest,"manifest":manifest})
            .to_string();
    request.pop();
    request.reserve_exact(bytes.len().div_ceil(3) * 4 + 32);
    request.push_str(",\"package_base64\":\"");
    base64::engine::general_purpose::STANDARD.encode_string(bytes, &mut request);
    request.push_str("\"}");
    request
}
/// The steps of one validation, on the app's event stream.
struct Steps<'a> {
    s: &'a Shared,
    conn: &'a mut PgConnection,
    app_id: &'a str,
    target: &'a str,
    actor: &'a str,
    key: &'a str,
    digest: &'a str,
    validation_id: String,
}
impl Steps<'_> {
    async fn step(&mut self, kind: &str, mut data: Value) {
        data["validation_id"] = json!(self.validation_id);
        data["target"] = json!(self.target);
        data["sha256"] = json!(self.digest);
        data["idempotency_key"] = json!(self.key);
        crate::events::progress(
            self.s,
            self.conn,
            self.app_id,
            self.actor,
            self.key,
            kind,
            data,
        )
        .await;
    }
    async fn fail(&mut self, stage: &str, error: ApiError) -> ApiError {
        let status = if error.status.is_server_error() {
            "unavailable"
        } else {
            "failed"
        };
        self.step(
            "package.validation_step",
            json!({"step":stage,"status":status,"code":error.code,"message":error.message}),
        )
        .await;
        error
    }
}
/// Validate an uploaded package, recording each step on the app's event
/// stream so its authors can follow the upload as it happens.
#[allow(clippy::too_many_arguments)]
pub async fn validate_package(
    s: &Shared,
    conn: &mut PgConnection,
    app_id: &str,
    target: &str,
    actor: &str,
    bytes: &Bytes,
    key: &str,
    author: Option<AuthorUploadSignature>,
    platform_confirmed: bool,
) -> Result<Package> {
    if !TARGETS.contains(&target) {
        return Err(ApiError::bad(format!("Unsupported target `{target}`.")));
    }
    let digest = hash(bytes);
    let mut steps = Steps {
        s,
        conn,
        app_id,
        target,
        actor,
        key,
        digest: &digest,
        validation_id: new_id(),
    };
    steps
        .step(
            "package.validation_started",
            json!({"size":bytes.len(),"commands":COMMANDS}),
        )
        .await;
    let manifest = match silicon_apps_package::inspect_archive(bytes) {
        Ok(manifest) => manifest,
        Err(e) => {
            let mut e2 = ApiError::new(
                axum::http::StatusCode::UNPROCESSABLE_ENTITY,
                "invalid_archive",
                format!("Package archive failed validation: {e:#}"),
                "Run silicon-apps validate and resolve every error before uploading.",
            );
            e2.details = json!({"stage":"archive","error":format!("{e:#}")});
            return Err(steps.fail("archive", e2).await);
        }
    };
    steps
        .step(
            "package.validation_step",
            json!({"step":"archive","status":"passed","command":manifest.command}),
        )
        .await;
    if manifest.app_id != app_id {
        return Err(steps
            .fail(
                "manifest",
                ApiError::bad("apps.yaml app_id must match the app receiving this package."),
            )
            .await);
    }
    if !manifest.targets.contains_key(target) {
        return Err(steps
            .fail(
                "manifest",
                ApiError::bad("apps.yaml must describe the uploaded target."),
            )
            .await);
    }
    let install_script = match silicon_apps_package::install_script(bytes, &manifest, target) {
        Ok(script) => script.map(|(script, _)| InstallScriptInfo {
            path: script.path,
            sha256: script.sha256,
            size: script.size,
        }),
        Err(e) => {
            let mut error = ApiError::new(
                axum::http::StatusCode::UNPROCESSABLE_ENTITY,
                "invalid_archive",
                format!("The install script could not be read: {e:#}"),
                "Keep the install script named in apps.yaml inside the archive, under 16 MiB.",
            );
            error.details = json!({"stage":"manifest","error":format!("{e:#}")});
            return Err(steps.fail("manifest", error).await);
        }
    };
    steps
        .step(
            "package.validation_step",
            json!({"step":"manifest","status":"passed","install_script":install_script}),
        )
        .await;
    // An author signature is checked before any runner time is spent.
    let author_signature = match author {
        None => None,
        Some(author) => {
            let public =
                match crate::signing::active_author_key(steps.conn, actor, &author.key_id).await {
                    Ok(public) => public,
                    Err(e) => return Err(steps.fail("author_signature", e).await),
                };
            let message = crate::signing::author_message(
                app_id,
                target,
                &digest,
                bytes.len() as u64,
                install_script.as_ref().map(|s| s.sha256.as_str()),
            );
            if !crate::signing::verify(&public, &message, &author.signature) {
                return Err(steps
                    .fail(
                        "author_signature",
                        crate::signing::invalid_author_signature(
                            format!(
                                "The signature by author key {} does not match this archive.",
                                author.key_id
                            ),
                            json!({"key_id":author.key_id,"signed_message":message}),
                        ),
                    )
                    .await);
            }
            steps
                .step(
                    "package.validation_step",
                    json!({"step":"author_signature","status":"passed","key_id":author.key_id}),
                )
                .await;
            Some(AuthorSignature {
                key_id: author.key_id,
                algorithm: crate::signing::ALGORITHM.into(),
                public_key: public,
                signature: author.signature,
                signer_uuid: actor.into(),
                signer_id: author.signer_id,
                signed_at: now(),
            })
        }
    };
    let checks = if !target.starts_with("linux-") {
        if !platform_confirmed {
            return Err(steps.fail(
                "uploader_confirmation",
                ApiError::new(
                    axum::http::StatusCode::BAD_REQUEST,
                    "platform_confirmation_required",
                    format!(
                        "Confirm that --help, accounts --json and login status --json work in this package on {target}."
                    ),
                    "Check all three commands on the selected platform, then upload with --confirm-platform-checks or X-Apps-Platform-Confirmed: true. Linux packages still require server validation.",
                ),
            ).await);
        }
        let confirmed_at = now();
        steps.step(
            "package.validation_step",
            json!({"step":"uploader_confirmation","status":"confirmed","confirmed_by":actor,"confirmed_at":confirmed_at,"execution":"not_run"}),
        ).await;
        COMMANDS.iter().map(|command| json!({
            "command":command,"source":"uploader_confirmation","execution":"not_run",
            "confirmed":true,"confirmed_by":actor,"confirmed_at":confirmed_at,
            "passed":true,"exit_code":null,"stdout":"","stderr":"",
            "expected":"Uploader confirms this command works on the selected platform; not executed by Silicon Apps."
        })).collect()
    } else {
        let Some(url) = s.config.runner_url.as_ref() else {
            return Err(steps.fail(
                "runner",
                ApiError::unavailable(
                    "No isolated package runner is configured. Set APPS_RUNNER_URL and APPS_RUNNER_TARGETS.",
                ),
            ).await);
        };
        if !s.config.runner_targets.iter().any(|t| t == target) {
            return Err(steps.fail(
                "runner",
                ApiError::unavailable(format!(
                    "No isolated runner is available for {target}; configure a native runner before uploading this target."
                )),
            ).await);
        }
        let Some(token) = s.config.runner_token.as_ref() else {
            return Err(steps
                .fail(
                    "runner",
                    ApiError::unavailable("APPS_RUNNER_TOKEN is required for the isolated runner."),
                )
                .await);
        };
        steps
            .step(
                "package.validation_step",
                json!({"step":"runner","status":"started","commands":COMMANDS}),
            )
            .await;
        let response = s
            .http
            .post(format!("{}/validate", url.trim_end_matches('/')))
            .bearer_auth(token)
            .header("Content-Type", "application/json")
            .body(runner_request(app_id, target, &digest, &manifest, bytes))
            .send()
            .await;
        let response = match response {
            Ok(response) => response,
            Err(e) => {
                let error =
                    ApiError::unavailable(format!("Package runner could not be reached: {e}"));
                return Err(steps.fail("runner", error).await);
            }
        };
        let status = response.status();
        let Ok(result) = response.json::<Value>().await else {
            let error = ApiError::unavailable("Package runner returned invalid JSON.");
            return Err(steps.fail("runner", error).await);
        };
        if status.is_server_error() {
            let mut error = ApiError::unavailable(
                "The configured isolated target runner is unavailable; retry this upload with the same idempotency key.",
            );
            error.details = result;
            return Err(steps.fail("runner", error).await);
        }
        if !status.is_success() {
            let mut e = ApiError::new(
                axum::http::StatusCode::UNPROCESSABLE_ENTITY,
                "package_validation_failed",
                "The isolated runner rejected the package.",
                "Read the exact runner error and command results, fix the package and upload again.",
            );
            for check in result["validation"].as_array().into_iter().flatten() {
                steps.step(
                    "package.validation_step",
                    json!({"step":"command","command":check["command"],"exit_code":check["exit_code"],"passed":check["passed"],"expected":check["expected"],"stdout":crate::events::step_output(check["stdout"].as_str().unwrap_or_default()),"stderr":crate::events::step_output(check["stderr"].as_str().unwrap_or_default())}),
                ).await;
            }
            e.details = result;
            return Err(steps.fail("runner", e).await);
        }
        if result["isolated"] != true || result["target"] != target {
            return Err(steps
                .fail(
                    "runner",
                    ApiError::unavailable(
                        "Runner did not attest isolated execution on the requested target.",
                    ),
                )
                .await);
        }
        let mut checks = vec![];
        let mut passed = true;
        for command in COMMANDS {
            let raw = result["validation"]
                .as_array()
                .and_then(|v| v.iter().find(|v| v["command"] == command));
            let stdout = raw.and_then(|v| v["stdout"].as_str()).unwrap_or_default();
            let stderr = raw.and_then(|v| v["stderr"].as_str()).unwrap_or_default();
            let exit = raw.and_then(|v| v["exit_code"].as_i64());
            let output: Option<Value> = serde_json::from_str(stdout).ok();
            let (ok, expected) = match command {
                "--help" => (
                    exit == Some(0) && (!stdout.trim().is_empty() || !stderr.trim().is_empty()),
                    "Exit 0 and non-empty help text.",
                ),
                "accounts --json" => (
                    exit == Some(0) && output.as_ref().is_some_and(|v| v["app_id"] == app_id),
                    "Exit 0 and JSON containing this exact app_id.",
                ),
                _ => (
                    exit == Some(0) && output.as_ref().is_some_and(|v| v["authenticated"] == false),
                    "Exit 0 and JSON containing authenticated:false in a clean signed-out sandbox.",
                ),
            };
            passed &= ok;
            steps.step(
                "package.validation_step",
                json!({"step":"command","command":command,"exit_code":exit,"passed":ok,"expected":expected,"stdout":crate::events::step_output(stdout),"stderr":crate::events::step_output(stderr)}),
            ).await;
            checks.push(json!({"command":command,"exit_code":exit,"stdout":stdout.chars().take(32768).collect::<String>(),"stderr":stderr.chars().take(32768).collect::<String>(),"passed":ok,"expected":expected}));
        }
        if !passed {
            let mut e = ApiError::new(
                axum::http::StatusCode::UNPROCESSABLE_ENTITY,
                "package_validation_failed",
                "At least one required command failed in the isolated target runner.",
                "These commands let Silicons discover app help, account ownership and login state. Fix the exact output shown and re-upload.",
            );
            e.details = json!({"target":target,"sha256":digest,"validation":checks});
            return Err(e);
        }
        checks
    };
    let saved = s
        .files
        .save(&package_key(&digest), bytes.clone(), PACKAGE_TYPE)
        .await;
    if let Err(error) = saved {
        crate::log::error(
            "a package could not be saved",
            json!({"error":error.to_string()}),
        );
        let error = ApiError::unavailable("Could not commit the immutable package artifact.");
        return Err(steps.fail("storage", error).await);
    }
    Ok(Package {
        id: new_id(),
        target: target.into(),
        sha256: digest,
        size: bytes.len() as u64,
        command: manifest.command,
        validation: checks,
        created_at: now(),
        install_script,
        inspected: true,
        author_signature,
    })
}
pub async fn import_accounts(s: &Shared) -> Result<usize> {
    let token = s
        .config
        .accounts_service_token
        .as_deref()
        .ok_or_else(|| ApiError::unavailable("Import requires APPS_ACCOUNTS_SERVICE_TOKEN."))?;
    let response = s
        .accounts
        .service_list_apps(token)
        .await
        .map_err(accounts_error)?;
    let apps = response["apps"]
        .as_array()
        .ok_or_else(|| ApiError::unavailable("Accounts import response has no apps list."))?;
    let mut gate = s.store.gate().await?;
    let mut tx = gate.begin().await?;
    let loaded = s.store.load_to_change(&mut tx).await?;
    let mut c = (*loaded.catalog).clone();
    let marks = crate::events::marks(&c);
    let mut count = 0;
    for v in apps {
        let id = v["app_id"]
            .as_str()
            .ok_or_else(|| ApiError::bad("Imported Accounts app has no app_id."))?;
        if c.apps.contains_key(id) || Store::secret_reserved(&mut tx, id).await? {
            continue;
        }
        if id.is_empty()
            || id.len() > 30
            || !id
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
        {
            return Err(ApiError::bad(format!(
                "Existing Accounts app `{id}` has an unsafe app_id; migration requires explicit remediation."
            )));
        }
        let authors: Vec<Author> = serde_json::from_value(v["authors"].clone())
            .map_err(|e| ApiError::bad(format!("Imported authors are invalid: {e}")))?;
        let organization_id = v["organization_id"].as_str().map(str::to_owned);
        if authors.is_empty() && organization_id.is_none() {
            return Err(ApiError::bad(format!(
                "Existing app `{id}` has no valid authors."
            )));
        }
        let owner = v["owner_uuid"]
            .as_str()
            .unwrap_or(authors.first().map(|a| a.uuid.as_str()).unwrap_or(""))
            .to_owned();
        let admin = if authors.iter().any(|a| a.uuid == owner) {
            owner
        } else {
            authors.first().map(|a| a.uuid.clone()).unwrap_or_default()
        };
        let mut app = App {
            mcp: None,
            friendliness: Default::default(),
            deleted_at: v["deleted_at"].as_str().map(str::to_owned).or_else(|| {
                (v["status"] == "disabled").then(|| {
                    v["created_at"]
                        .as_str()
                        .unwrap_or("1970-01-01T00:00:00Z")
                        .to_owned()
                })
            }),
            author_organizations: Vec::new(),
            organization_id: organization_id.clone(),
            organization_name: None,
            organization_logo_url: None,
            organization_access: v
                .get("organization_access")
                .filter(|v| !v.is_null())
                .map(|v| serde_json::from_value(v.clone()))
                .transpose()
                .map_err(|_| ApiError::bad("Invalid imported organization access."))?
                .unwrap_or_default(),
            user_storage: None,
            app_id: id.into(),
            name: v["name"].as_str().unwrap_or(id).into(),
            description: v["description"].as_str().unwrap_or_default().into(),
            tagline: String::new(),
            logo: v["logo_url"].as_str().unwrap_or_default().into(),
            logo_alt: String::new(),
            banner: String::new(),
            banner_alt: String::new(),
            tags: vec![],
            visibility: if organization_id.is_some() {
                "private"
            } else {
                "public"
            }
            .into(),
            domains: vec![],
            account_ids: vec![],
            access_uuids: vec![],
            links: json!({"website":v["homepage_url"].as_str().unwrap_or_default()}),
            interface_documentation_required: false,
            interface_api_documentation_url: None,
            interface_use_cases: None,
            interface_license: None,
            carousel: vec![],
            published: false,
            setup_step: 1,
            created_at: v["created_at"].as_str().unwrap_or(&now()).into(),
            updated_at: now(),
            authors,
            admin_uuid: admin,
            packages: vec![],
            releases: vec![],
            reviews: vec![],
            installs: 0,
            history: vec![],
            secret_hash: String::new(),
        };
        app.event(
            "system",
            "app.imported_from_accounts",
            json!({"source":v["source"],"users_preserved":true}),
        );
        c.apps.insert(id.into(), app);
        count += 1;
    }
    if count > 0 {
        Store::save_catalog(&mut tx, &c, loaded.revision, &marks).await?;
        tx.commit().await?;
        s.store.notify_events();
    }
    Ok(count)
}
/// Import in the background until it worked once, so that the server starts
/// whether or not Accounts answers.
async fn import_when_possible(s: Shared) {
    let mut pause = Duration::from_secs(5);
    loop {
        match import_accounts(&s).await {
            Ok(count) => {
                return crate::log::info(
                    "imported existing Accounts apps",
                    json!({"imported":count}),
                );
            }
            Err(error) => crate::log::error(
                "Accounts apps were not imported yet",
                json!({"code":error.code,"error":error.message}),
            ),
        }
        // Nobody sends news on this channel: only the time and the stop count.
        let (_nothing, mut news) = tokio::sync::watch::channel(0);
        if !s.wait_for_work(&mut news, pause).await {
            return;
        }
        pause = (pause * 2).min(Duration::from_secs(300));
    }
}
/// Rows one copy sends before it looks at its other work.
const OUTBOX_BATCH: usize = 25;
/// How long a copy may take to send one row before another one tries.
const OUTBOX_HOLD_MS: i64 = 5 * 60 * 1000;
const OUTBOX_RETRY: Duration = Duration::from_secs(10);

/// Send mail and syncs that were saved together with the change that asks for
/// them. Every copy does this; a row is held by one of them at a time.
pub async fn outbox_worker(s: Shared) {
    let mut news = s.store.events.subscribe();
    let mut forget_secrets_at = tokio::time::Instant::now();
    loop {
        if tokio::time::Instant::now() >= forget_secrets_at {
            forget_secrets_at = tokio::time::Instant::now() + crate::QUIET;
            if let Ok(mut db) = s.store.db().await {
                let _ = Store::expire_secret_replays(&mut db).await;
            }
        }
        let pause = match send_waiting(&s).await {
            Ok(pause) => pause,
            Err(error) => {
                crate::log::error("outbox worker", json!({"error":error.message}));
                OUTBOX_RETRY
            }
        };
        if !s.wait_for_work(&mut news, pause).await {
            return;
        }
    }
}
/// Send what waits, and say when to look again.
async fn send_waiting(s: &Shared) -> Result<Duration> {
    let now_ms = || chrono::Utc::now().timestamp_millis();
    for _ in 0..OUTBOX_BATCH {
        if *s.stopping.borrow() {
            return Ok(Duration::ZERO);
        }
        let held_until = now_ms() + OUTBOX_HOLD_MS;
        let row: Option<(String, String, String)> = sqlx::query_as(
            "WITH due AS MATERIALIZED (
               SELECT id FROM outbox WHERE delivered_at IS NULL AND claimed_until_ms<=$1
               ORDER BY attempts,created_at COLLATE \"C\" LIMIT 1 FOR UPDATE SKIP LOCKED)
             UPDATE outbox o SET claimed_until_ms=$2 FROM due WHERE o.id=due.id
             RETURNING o.id,o.kind,o.body",
        )
        .bind(now_ms())
        .bind(held_until)
        .fetch_optional(&s.store.pool)
        .await?;
        let Some((id, kind, body)) = row else {
            let next: Option<i64> = sqlx::query_scalar(
                "SELECT MIN(claimed_until_ms) FROM outbox WHERE delivered_at IS NULL",
            )
            .fetch_one(&s.store.pool)
            .await?;
            return Ok(next.map_or(crate::QUIET, |at| {
                Duration::from_millis((at - now_ms()).max(0) as u64)
                    .clamp(Duration::from_millis(50), crate::QUIET)
            }));
        };
        let body: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
        match deliver(s, &id, &kind, &body).await {
            Ok(()) => {
                sqlx::query("UPDATE outbox SET delivered_at=$1,attempts=attempts+1,last_error=NULL WHERE id=$2 AND delivered_at IS NULL")
                    .bind(now())
                    .bind(&id)
                    .execute(&s.store.pool)
                    .await?;
            }
            // Only while this copy still holds the row: another one may have
            // taken it over and delivered it.
            Err(e) => {
                sqlx::query("UPDATE outbox SET attempts=attempts+1,last_error=$1,claimed_until_ms=$2 WHERE id=$3 AND delivered_at IS NULL AND claimed_until_ms=$4")
                    .bind(e.message.replace('\0', ""))
                    .bind(now_ms() + OUTBOX_RETRY.as_millis() as i64)
                    .bind(&id)
                    .bind(held_until)
                    .execute(&s.store.pool)
                    .await?;
            }
        }
    }
    // There may be more. A row that failed is not due before OUTBOX_RETRY.
    Ok(Duration::ZERO)
}
async fn deliver(s: &Shared, id: &str, kind: &str, body: &Value) -> Result<()> {
    // Silicon Apps records no telemetry. Rows an older release queued with
    // this kind are marked delivered without sending anything.
    if kind == "telemetry" {
        return Ok(());
    }
    if kind == "accounts.sync" {
        let id = body["app_id"]
            .as_str()
            .ok_or_else(|| ApiError::bad("Sync job has no app_id."))?;
        let mut gate = s.store.gate().await?;
        let app = s.store.app_on(&mut gate, id).await?;
        return sync_app(s, &app, None).await;
    }
    if kind.starts_with("mail.") && s.config.mail_url.is_none() {
        let token = s.config.accounts_service_token.as_deref().ok_or_else(|| {
            ApiError::unavailable(
                "Configure APPS_ACCOUNTS_SERVICE_TOKEN or APPS_MAIL_URL for email delivery.",
            )
        })?;
        s.accounts
            .service_send_apps_mail(token, kind, body, id)
            .await
            .map_err(accounts_error)?;
        return Ok(());
    }
    let url = s.config.mail_url.as_ref().ok_or_else(|| {
        ApiError::unavailable(format!("No delivery endpoint configured for {kind}."))
    })?;
    let mut request = s
        .http
        .post(url)
        .header("Idempotency-Key", id)
        .json(&json!({"id":id,"kind":kind,"data":body}));
    if let Some(token) = &s.config.mail_token {
        request = request.bearer_auth(token);
    }
    let response = request
        .send()
        .await
        .map_err(|e| ApiError::unavailable(format!("Outbox delivery failed: {e}")))?;
    if !response.status().is_success() {
        return Err(ApiError::unavailable(format!(
            "Outbox destination returned HTTP {}.",
            response.status()
        )));
    }
    Ok(())
}
/// Start the work on timers. It ends when the copy stops.
pub fn start_background(s: Shared) -> Vec<tokio::task::JoinHandle<()>> {
    let mut work = vec![
        tokio::spawn(outbox_worker(s.clone())),
        tokio::spawn(crate::subscriptions::delivery_worker(s.clone())),
    ];
    if s.config.import_accounts {
        work.push(tokio::spawn(import_when_possible(s.clone())));
    }
    if s.ting.is_some() {
        work.push(tokio::spawn(crate::ting::delivery_worker(s)));
    }
    work
}
/// Remember how an account is called now, and correct where the catalog names it.
pub async fn refresh_identity(s: &Shared, who: &Identity) -> Result<()> {
    {
        let mut cache = s.identity_cache.lock().unwrap();
        if cache.len() > 10000 {
            cache.clear();
        }
        cache.insert(who.uuid.clone(), (std::time::Instant::now(), who.clone()));
    }
    // Almost always there is nothing to correct, and nothing has to wait.
    if !needs_correction(&*s.store.catalog().await?, who) {
        return Ok(());
    }
    // Not under the gate: a request that only reads never waits for an upload.
    // The row lock keeps this apart from every other change.
    let mut db = s.store.db().await?;
    let mut tx = db.begin().await?;
    let loaded = s.store.load_to_change(&mut tx).await?;
    let mut c = (*loaded.catalog).clone();
    if correct_identity(&mut c, who) {
        Store::save_document(&mut tx, &c, loaded.revision).await?;
        tx.commit().await?;
    }
    Ok(())
}
/// Whether [`correct_identity`] would change something, found out on a copy of
/// only what names this account: this runs for every request with a sign-in.
fn needs_correction(c: &Catalog, who: &Identity) -> bool {
    c.apps.values().any(|app| {
        let named = app.authors.iter().any(|author| author.uuid == who.uuid)
            || app.reviews.iter().any(|review| review.uuid == who.uuid)
            || app.access_uuids.contains(&who.uuid);
        named && correct_app(&mut app.clone(), who)
    }) || c.invites.iter().any(|invite| {
        invite.account_uuid.as_deref() == Some(&who.uuid)
            && correct_invite(&mut invite.clone(), who)
    })
}
fn correct_identity(c: &mut Catalog, who: &Identity) -> bool {
    let mut changed = false;
    for app in c.apps.values_mut() {
        changed |= correct_app(app, who);
    }
    for invite in &mut c.invites {
        changed |= correct_invite(invite, who);
    }
    changed
}
fn correct_app(app: &mut App, who: &Identity) -> bool {
    let mut changed = false;
    for author in &mut app.authors {
        if author.uuid == who.uuid {
            if !who.id.is_empty() && author.id != who.id {
                author.id = who.id.clone();
                changed = true;
            }
            if let Some(url) = &who.pfp_url {
                let photo = (!url.trim().is_empty()).then(|| url.clone());
                // The address may have moved since, but the picture is the same.
                let same = match (&author.pfp_url, &photo) {
                    (Some(saved), Some(photo)) => moved_links::same(saved, photo),
                    (saved, photo) => saved == photo,
                };
                if !same {
                    author.pfp_url = photo;
                    changed = true;
                }
            }
            // Accounts identity lookups may omit profile fields. Omission must not
            // erase a display name previously obtained from a granted profile.
            if !who.display_name.trim().is_empty() && author.display_name != who.display_name {
                author.display_name = who.display_name.clone();
                changed = true;
            }
        }
    }
    for review in &mut app.reviews {
        if review.uuid == who.uuid && !who.id.is_empty() && review.id != who.id {
            review.id = who.id.clone();
            changed = true;
        }
    }
    for (uuid, id) in app.access_uuids.iter().zip(app.account_ids.iter_mut()) {
        if uuid == &who.uuid && !who.id.is_empty() && id != &who.id {
            *id = who.id.clone();
            changed = true;
        }
    }
    changed
}
fn correct_invite(invite: &mut Invite, who: &Identity) -> bool {
    if invite.account_uuid.as_deref() == Some(&who.uuid)
        && (invite.to.starts_with("c:") || invite.to.starts_with("si:"))
        && !who.id.is_empty()
        && invite.to != who.id
    {
        invite.to = who.id.clone();
        return true;
    }
    false
}
pub async fn refresh_view_identities(s: &Shared, mut value: Value) -> Result<Value> {
    let mut ids = std::collections::BTreeSet::new();
    fn collect(v: &Value, ids: &mut std::collections::BTreeSet<String>) {
        for key in ["uuid", "account_uuid"] {
            if let Some(id) = v[key].as_str() {
                ids.insert(id.into());
            }
        }
        if let Some(authors) = v["authors"].as_array() {
            for a in authors {
                if let Some(id) = a["uuid"].as_str() {
                    ids.insert(id.into());
                }
            }
        }
        if let Some(items) = v["items"].as_array() {
            for item in items {
                if let Some(id) = item["uuid"].as_str() {
                    ids.insert(id.into());
                }
                collect(item, ids);
            }
        }
    }
    collect(&value, &mut ids);
    for id in ids {
        let fresh = s
            .identity_cache
            .lock()
            .unwrap()
            .get(&id)
            .is_some_and(|(when, _)| when.elapsed() < std::time::Duration::from_secs(300));
        if !fresh
            && !s.config.dev_auth
            && let Some(secret) = s.config.accounts_app_secret.as_deref()
        {
            let app = s.accounts.as_app(APP_ID, secret);
            let profile = app
                .user(&id)
                .await
                .ok()
                .filter(|account| account.uuid == id);
            let photo_withheld = profile.as_ref().is_some_and(|account| {
                matches!(account.status.as_str(), "access_removed" | "deleted")
                    || account.account_status.as_deref() == Some("deleted")
            });
            let active_profile = profile.filter(|account| {
                account.status == "active"
                    && account.account_status.as_deref() != Some("deleted")
                    && account.id.as_ref().is_some_and(|id| !id.is_empty())
            });
            let mut identity = if let Some(account) = active_profile {
                Some(Identity {
                    publishing: Default::default(),
                    publishing_error: None,
                    app_audience: String::new(),
                    uuid: account.uuid,
                    id: account.id.unwrap(),
                    display_name: account.display_name,
                    pfp_url: account.pfp_url,
                    verified_emails: vec![],
                })
            } else {
                // Public lookup supplies the current ID even when there is no active
                // Apps membership. Its missing profile fields retain the stored name.
                app.resolve(&id)
                    .await
                    .ok()
                    .filter(|account| account.uuid == id)
                    .map(|account| Identity {
                        publishing: Default::default(),
                        publishing_error: None,
                        app_audience: String::new(),
                        uuid: account.uuid,
                        id: account.id,
                        display_name: account.display_name,
                        pfp_url: None,
                        verified_emails: vec![],
                    })
            };
            if photo_withheld {
                // The app-user view is the consent authority. A public ID lookup
                // must never restore a photo after access was removed or deletion.
                let identity = identity.get_or_insert_with(|| Identity {
                    publishing: Default::default(),
                    publishing_error: None,
                    app_audience: String::new(),
                    uuid: id.clone(),
                    id: String::new(),
                    display_name: String::new(),
                    pfp_url: None,
                    verified_emails: vec![],
                });
                identity.pfp_url = Some(String::new());
            }
            if let Some(identity) = identity {
                refresh_identity(s, &identity).await?;
            }
        }
    }
    let cache = s.identity_cache.lock().unwrap();
    fn apply(
        v: &mut Value,
        cache: &std::collections::BTreeMap<String, (std::time::Instant, Identity)>,
    ) {
        if let Some(id) = v["uuid"].as_str()
            && let Some((_, identity)) = cache.get(id)
        {
            if !identity.id.is_empty() {
                v["id"] = json!(identity.id);
            }
            if v.get("display_name").is_some() && !identity.display_name.trim().is_empty() {
                v["display_name"] = json!(identity.display_name);
            }
            if v.get("pfp_url").is_some()
                && let Some(photo) = &identity.pfp_url
            {
                v["pfp_url"] = json!((!photo.trim().is_empty()).then_some(photo));
            }
        }
        if let Some(id) = v["account_uuid"].as_str()
            && let Some((_, identity)) = cache.get(id)
            && !identity.id.is_empty()
            && v["to"]
                .as_str()
                .is_some_and(|to| to.starts_with("c:") || to.starts_with("si:"))
        {
            v["to"] = json!(identity.id);
        }
        if let Some(authors) = v.get_mut("authors").and_then(Value::as_array_mut) {
            for a in authors {
                apply(a, cache);
            }
        }
        if let Some(items) = v.get_mut("items").and_then(Value::as_array_mut) {
            for item in items {
                apply(item, cache);
            }
        }
    }
    apply(&mut value, &cache);
    Ok(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn who(uuid: &str, id: &str, name: &str, photo: Option<&str>) -> Identity {
        Identity {
            publishing: Default::default(),
            publishing_error: None,
            app_audience: String::new(),
            uuid: uuid.into(),
            id: id.into(),
            display_name: name.into(),
            pfp_url: photo.map(str::to_owned),
            verified_emails: vec![],
        }
    }
    fn app(id: &str, authors: Value, reviews: Value, access: Value, accounts: Value) -> Value {
        json!({
            "app_id":id,"name":id,"description":"","logo":"","banner":"","tags":[],
            "visibility":"private","domains":[],"account_ids":accounts,"access_uuids":access,
            "links":{},"carousel":[],"published":true,"setup_step":1,"created_at":"","updated_at":"",
            "authors":authors,"admin_uuid":"ann","packages":[],"releases":[],"reviews":reviews,
            "installs":0,"history":[],"secret_hash":""
        })
    }
    fn author(uuid: &str, photo: Option<&str>) -> Value {
        json!({"uuid":uuid,"id":format!("c:{uuid}"),"display_name":uuid,"pfp_url":photo,"joined_at":""})
    }
    fn catalog() -> Value {
        let old_photo = "https://accounts.teamofsilicons.com/v1/photos/a?v=2";
        let review = json!([{"uuid":"rob","id":"c:rob","rating":5,"text":"","updated_at":""}]);
        let invite = |uuid: &str, to: &str| json!({"id":uuid,"app_id":"one","to":to,"account_uuid":uuid,"status":"pending","created_at":""});
        json!({
            "apps":{
                "one":app("one", json!([author("ann", Some(old_photo))]), review, json!([]), json!([])),
                "two":app("two", json!([author("ann", Some(old_photo)), author("bea", None)]), json!([]), json!(["guy"]), json!(["c:guy"])),
            },
            "invites":[invite("ivy", "c:ivy"), invite("mia", "mia@example.com")],
            "reports":[]
        })
    }

    #[test]
    fn a_request_finds_out_from_its_own_apps_whether_a_name_changed() {
        let saved: Catalog = serde_json::from_value(catalog()).unwrap();
        let same_photo = "https://backend.accounts.teamofsilicons.com/v1/photos/a?v=2";
        let one = "/apps/one/authors/0";
        let two = "/apps/two/authors/0";
        // Who asks, and every place of the saved catalog that this changes.
        let cases: Vec<(Identity, Vec<(String, Value)>)> = vec![
            (
                who(
                    "nobody",
                    "c:nobody",
                    "Nobody",
                    Some("https://example.com/x"),
                ),
                vec![],
            ),
            (who("ann", "c:ann", "ann", None), vec![]),
            // Fields that Accounts left out, and the new address of the same picture.
            (who("ann", "", " ", Some(same_photo)), vec![]),
            (
                who("ann", "c:ann", "Ann Lee", None),
                vec![
                    (format!("{one}/display_name"), json!("Ann Lee")),
                    (format!("{two}/display_name"), json!("Ann Lee")),
                ],
            ),
            (
                who("ann", "c:lee", "ann", Some("")),
                vec![
                    (format!("{one}/id"), json!("c:lee")),
                    (format!("{one}/pfp_url"), Value::Null),
                    (format!("{two}/id"), json!("c:lee")),
                    (format!("{two}/pfp_url"), Value::Null),
                ],
            ),
            (
                who("rob", "c:robert", "Robert", Some("https://example.com/rob")),
                vec![("/apps/one/reviews/0/id".into(), json!("c:robert"))],
            ),
            (
                who("guy", "c:guido", "Guido", None),
                vec![("/apps/two/account_ids/0".into(), json!("c:guido"))],
            ),
            (
                who("ivy", "c:ivy-new", "Ivy", None),
                vec![("/invites/0/to".into(), json!("c:ivy-new"))],
            ),
            // An invitation by mail keeps the address it was sent to.
            (who("mia", "c:mia", "Mia", None), vec![]),
        ];
        for (who, changes) in cases {
            let found = needs_correction(&saved, &who);
            let mut corrected = saved.clone();
            assert_eq!(correct_identity(&mut corrected, &who), !changes.is_empty());
            assert_eq!(found, !changes.is_empty(), "{} {}", who.uuid, who.id);
            let mut expected = serde_json::to_value(&saved).unwrap();
            for (place, value) in changes {
                *expected.pointer_mut(&place).unwrap() = value;
            }
            assert_eq!(serde_json::to_value(&corrected).unwrap(), expected);
            // Once corrected, the next request has nothing to do.
            assert!(!needs_correction(&corrected, &who));
        }
    }
}
