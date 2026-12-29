//! The records of the store: one catalog document, and the tables beside it.
//!
//! Functions that end in `_on` use the connection they are given. A request
//! that holds the [`Gate`] uses only these: waiting for a second connection
//! while others wait for the gate could stop a whole copy. The others borrow a
//! connection for a moment.
use crate::{
    database::Gate,
    error::{ApiError, Result},
    model::*,
    moved_links,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use silicon_publishing_policy::{Permission, ResourceKind, ResourcePolicy};
use sqlx::{Connection, PgConnection, PgPool, Postgres, pool::PoolConnection};
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
};

pub struct Store {
    pub reviewers: std::collections::BTreeSet<String>,
    pub pool: PgPool,
    /// The newest catalog this copy has read, with its revision.
    known: Mutex<Option<Loaded>>,
    /// Changes on this copy wait here before they wait for other copies.
    changes: Arc<tokio::sync::Mutex<()>>,
    /// Bumped after every commit that appends events, on any copy; streams and
    /// the webhook worker wait on it.
    pub events: tokio::sync::watch::Sender<u64>,
    /// Signs every new release's packages before the catalog is saved.
    pub signer: Option<Arc<crate::signing::Keyring>>,
}
/// A catalog as it was saved, and the revision a change to it must still find.
#[derive(Clone)]
pub struct Loaded {
    pub revision: i64,
    pub catalog: Arc<Catalog>,
}
/// Orders accepted by `GET /v1/apps?sort=`.
pub const SORTS: [&str; 6] = [
    "relevance",
    "rating",
    "installs",
    "name",
    "updated",
    "newest",
];
#[derive(Default)]
pub struct Prepared {
    pub identities: Vec<Identity>,
    pub resolved_organization: Option<String>,
    pub package: Option<Package>,
    pub secret: Option<String>,
    pub webhook: Option<Value>,
    /// The API found that this create request's author is the configured
    /// owner of its 1–2 character historical app ID (`APPS_HISTORICAL_APP_IDS`).
    pub historical_app_id: bool,
    /// A bug report's decoded screenshot, already validated.
    pub report_screenshot: Option<crate::reports::Screenshot>,
}
pub struct Mutation<'a> {
    pub method: &'a str,
    pub path: &'a str,
    pub key: &'a str,
    pub who: Option<&'a Identity>,
    pub body: &'a Value,
    pub digest: &'a str,
    pub prepared: Prepared,
}
pub fn str_field<'a>(v: &'a Value, k: &str) -> Result<&'a str> {
    v.get(k)
        .and_then(Value::as_str)
        .ok_or_else(|| ApiError::bad(format!("`{k}` must be a string.")))
}
fn strings(v: &Value, k: &str) -> Result<Vec<String>> {
    v.get(k)
        .and_then(Value::as_array)
        .ok_or_else(|| ApiError::bad(format!("`{k}` must be an array.")))?
        .iter()
        .map(|v| {
            v.as_str()
                .map(str::to_owned)
                .ok_or_else(|| ApiError::bad(format!("`{k}` must contain strings.")))
        })
        .collect()
}
/// The reasons a new release gives for leaving required targets out.
fn unsupported_targets(b: &Value) -> Result<BTreeMap<String, String>> {
    let Some(value) = b.get("unsupported_targets").filter(|v| !v.is_null()) else {
        return Ok(BTreeMap::new());
    };
    let object = value.as_object().ok_or_else(|| {
        ApiError::bad("`unsupported_targets` must map each required target left out to its reason.")
    })?;
    let mut reasons = BTreeMap::new();
    for (target, reason) in object {
        if !REQUIRED_RELEASE_TARGETS.contains(&target.as_str()) {
            return Err(ApiError::bad(format!(
                "Only required targets take a reason; {target} is not one of {}.",
                REQUIRED_RELEASE_TARGETS.join(", ")
            )));
        }
        let reason = reason
            .as_str()
            .ok_or_else(|| ApiError::bad(format!("The reason for {target} must be a string.")))?
            .trim();
        let length = reason.chars().count();
        if !UNSUPPORTED_REASON_CHARS.contains(&length) {
            let mut error = ApiError::new(
                axum::http::StatusCode::BAD_REQUEST,
                "unsupported_reason_length",
                format!(
                    "The reason for leaving out {target} must contain {} to {} characters; it has {length}.",
                    UNSUPPORTED_REASON_CHARS.start(),
                    UNSUPPORTED_REASON_CHARS.end()
                ),
                "It is shown publicly on the app page and in the CLI. Explain to people on this platform why there is no build, for example what the app depends on that the platform lacks.",
            );
            error.details = json!({"target":target,"length":length,"min":UNSUPPORTED_REASON_CHARS.start(),"max":UNSUPPORTED_REASON_CHARS.end()});
            return Err(error);
        }
        reasons.insert(target.clone(), reason.to_owned());
    }
    Ok(reasons)
}
fn need(who: Option<&Identity>) -> Result<&Identity> {
    who.ok_or_else(ApiError::auth)
}
pub fn mutation_permission(method: &str, path: &[&str]) -> Permission {
    match (method, path) {
        ("DELETE", ["apps", _]) | ("POST", ["apps", _, "restore"]) => Permission::Manage,
        ("POST", ["apps", _, "authors", "leave"]) => Permission::Read,
        (
            _,
            [
                "apps",
                _,
                "access"
                | "organization-access"
                | "organization-authors"
                | "admin"
                | "secret"
                | "webhook"
                | "authors"
                | "invites",
                ..,
            ],
        ) => Permission::Manage,
        ("POST", ["apps", _, "releases"])
        | (_, ["apps", _, "publish" | "mcp" | "friendliness"])
        | (_, ["apps", _, "releases", _, "promote" | "withdraw"]) => Permission::Publish,
        _ => Permission::Edit,
    }
}
fn author(app: &App, who: Option<&Identity>) -> Result<()> {
    need(who)?;
    if app.organization_id.is_some()
        && let Some(error) = who.and_then(|w| w.publishing_error.as_deref())
    {
        return Err(ApiError::unavailable(error));
    }
    if !app.is_author(who) {
        return Err(ApiError::forbidden());
    }
    Ok(())
}
/// A stored receipt never preserves access after deletion or a permission change.
pub fn authorize_retry(
    app: &App,
    who: Option<&Identity>,
    method: &str,
    path: &[&str],
) -> Result<()> {
    let lifecycle = (method == "DELETE" && path.len() == 2)
        || (method == "POST" && path.len() == 3 && path[2] == "restore");
    if app.deleted_at.is_some() && !lifecycle {
        return Err(ApiError::missing());
    }
    if lifecycle {
        return admin(app, who);
    }
    if matches!(path.get(2), Some(&"installs" | &"review")) {
        if method == "DELETE" && path.get(2) == Some(&"review") {
            need(who)?;
            return Ok(());
        }
        return if app.visible(who) {
            Ok(())
        } else {
            Err(ApiError::missing())
        };
    }
    author(app, who)?;
    if app.uses_organization_permissions(who)
        && !app.permits(who, mutation_permission(method, path))
    {
        return Err(ApiError::forbidden());
    }
    if matches!(path.get(2), Some(&"access" | &"admin")) {
        admin(app, who)?;
    }
    Ok(())
}
fn admin(app: &App, who: Option<&Identity>) -> Result<()> {
    author(app, who)?;
    if !app.is_admin(who) {
        return Err(ApiError::new(
            axum::http::StatusCode::FORBIDDEN,
            "admin_required",
            "Only the app admin can change access or remove authors.",
            "Ask the current admin to make this change or transfer adminship.",
        ));
    }
    Ok(())
}
fn invite_matches(i: &Invite, w: &Identity) -> bool {
    if let Some(org) = i.to.strip_prefix("org:") {
        return w
            .publishing
            .can_answer(org, silicon_publishing_policy::ResourceKind::Apps);
    }
    i.account_uuid.as_deref() == Some(&w.uuid)
        || i.to.contains('@')
            && w.verified_emails
                .iter()
                .any(|e| e.eq_ignore_ascii_case(&i.to))
}
pub fn hash(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}
fn invalid_catalog() -> ApiError {
    ApiError::unavailable("Catalog storage is invalid; restore from backup.")
}
impl Store {
    pub fn new(pool: PgPool) -> Self {
        Self {
            reviewers: Default::default(),
            pool,
            known: Mutex::new(None),
            changes: Default::default(),
            events: tokio::sync::watch::channel(0).0,
            signer: None,
        }
    }
    /// A connection for a moment. Give it back before waiting for anything else.
    pub async fn db(&self) -> Result<PoolConnection<Postgres>> {
        Ok(self.pool.acquire().await?)
    }
    /// The right to change things, over all copies.
    pub async fn gate(&self) -> Result<Gate> {
        Gate::enter(&self.pool, &self.changes).await
    }
    /// Retired subjects can never authenticate, including before Accounts cache expiry.
    pub async fn account_uuid_retired(&self, uuid: &str) -> Result<bool> {
        Self::account_uuid_retired_on(&mut *self.db().await?, uuid).await
    }
    pub async fn account_uuid_retired_on(conn: &mut PgConnection, uuid: &str) -> Result<bool> {
        Ok(sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM account_uuid_migrations WHERE old_uuid=$1)",
        )
        .bind(uuid)
        .fetch_one(conn)
        .await?)
    }
    pub fn notify_events(&self) {
        self.events.send_modify(|n| *n = n.wrapping_add(1));
    }
    /// Save a changed catalog and append the history entries it gained since
    /// `marks` to the event log, in the caller's transaction. Fails when the
    /// catalog is no longer at `revision`, so no other change is ever lost.
    pub async fn save_catalog(
        tx: &mut PgConnection,
        c: &Catalog,
        revision: i64,
        marks: &BTreeMap<String, usize>,
    ) -> Result<usize> {
        Self::save_document(tx, c, revision).await?;
        crate::events::append(tx, c, &crate::events::new_since(c, marks)).await
    }
    /// The same without events.
    pub async fn save_document(tx: &mut PgConnection, c: &Catalog, revision: i64) -> Result<()> {
        let saved = sqlx::query(
            "UPDATE catalog SET document=$1,revision=revision+1 WHERE id=1 AND revision=$2",
        )
        .bind(serde_json::to_string(c).unwrap())
        .bind(revision)
        .execute(tx)
        .await?;
        if saved.rows_affected() != 1 {
            return Err(ApiError::unavailable(
                "Somebody else changed the catalog at the same moment. Nothing was saved.",
            ));
        }
        Ok(())
    }
    pub async fn catalog(&self) -> Result<Arc<Catalog>> {
        Ok(self.load().await?.catalog)
    }
    pub async fn load(&self) -> Result<Loaded> {
        self.load_on(&mut *self.db().await?).await
    }
    /// The catalog as it is now. The document is read again only when its
    /// revision is new. Never call this after saving a catalog in the same
    /// transaction: what is not committed must not be remembered.
    pub async fn load_on(&self, conn: &mut PgConnection) -> Result<Loaded> {
        let revision: i64 = sqlx::query_scalar("SELECT revision FROM catalog WHERE id=1")
            .fetch_one(&mut *conn)
            .await?;
        if let Some(known) = self.known.lock().unwrap().as_ref()
            && known.revision == revision
        {
            return Ok(known.clone());
        }
        let (revision, document): (i64, String) =
            sqlx::query_as("SELECT revision,document FROM catalog WHERE id=1")
                .fetch_one(conn)
                .await?;
        let loaded = Loaded {
            revision,
            catalog: Arc::new(serde_json::from_str(&document).map_err(|_| invalid_catalog())?),
        };
        let mut known = self.known.lock().unwrap();
        if known.as_ref().is_none_or(|k| k.revision < revision) {
            *known = Some(loaded.clone());
        }
        Ok(loaded)
    }
    /// The catalog for a change: nobody else can save it until this
    /// transaction ends.
    pub async fn load_to_change(&self, tx: &mut PgConnection) -> Result<Loaded> {
        sqlx::query("SELECT 1 FROM catalog WHERE id=1 FOR UPDATE")
            .execute(&mut *tx)
            .await?;
        self.load_on(tx).await
    }
    /// One-time correction of the platform's own ID, never a public rename API.
    pub async fn migrate_silicon_apps_id(&self) -> Result<bool> {
        let mut gate = self.gate().await?;
        let mut tx = gate.begin().await?;
        let loaded = self.load_to_change(&mut tx).await?;
        let mut catalog = (*loaded.catalog).clone();
        let Some(old) = catalog.apps.get("apps") else {
            return Ok(false);
        };
        if old.name != "Silicon Apps" {
            return Err(ApiError::conflict(
                "The legacy apps ID is not Silicon Apps; review the identity before migration.",
            ));
        }
        if catalog.apps.contains_key(APP_ID) {
            return Err(ApiError::conflict(
                "Both Apps identities exist; refusing to merge different apps.",
            ));
        }
        let mut app = catalog.apps.remove("apps").unwrap();
        app.app_id = APP_ID.into();
        for release in &mut app.releases {
            release.app_id = APP_ID.into();
        }
        app.event(
            "system",
            "app.id_migrated",
            json!({"previous_app_id":"apps","app_id":APP_ID}),
        );
        catalog.apps.insert(APP_ID.into(), app);
        for invite in &mut catalog.invites {
            if invite.app_id == "apps" {
                invite.app_id = APP_ID.into();
            }
        }
        Self::save_document(&mut tx, &catalog, loaded.revision).await?;
        let migrated = catalog.apps[APP_ID].history.last().unwrap();
        crate::events::append(
            &mut tx,
            &catalog,
            &[crate::events::NewEvent::from_history(APP_ID, migrated)],
        )
        .await?;
        sqlx::query("UPDATE pending_secrets SET app_id=$1 WHERE app_id='apps'")
            .bind(APP_ID)
            .execute(&mut *tx)
            .await?;
        let waiting: Vec<(String, String)> =
            sqlx::query_as("SELECT id,body FROM outbox WHERE delivered_at IS NULL")
                .fetch_all(&mut *tx)
                .await?;
        for (id, body) in waiting {
            let Ok(mut body) = serde_json::from_str::<Value>(&body) else {
                continue;
            };
            if body["app_id"] == "apps" {
                body["app_id"] = json!(APP_ID);
                sqlx::query("UPDATE outbox SET body=$1 WHERE id=$2")
                    .bind(body.to_string())
                    .bind(id)
                    .execute(&mut *tx)
                    .await?;
            }
        }
        // Reuse rotating refresh tokens to obtain the new audience before any
        // browser access token from the old identity is presented again.
        sqlx::query("UPDATE sessions SET expires_at=0")
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(true)
    }
    pub fn authorize_invitation(catalog: &Catalog, id: &str, who: &Identity) -> Result<()> {
        let invite = catalog
            .invites
            .iter()
            .find(|i| i.id == id && invite_matches(i, who))
            .ok_or_else(ApiError::missing)?;
        if !catalog
            .apps
            .get(&invite.app_id)
            .is_some_and(|app| app.deleted_at.is_none())
        {
            return Err(ApiError::missing());
        }
        Ok(())
    }
    pub async fn app(&self, id: &str) -> Result<App> {
        self.app_on(&mut *self.db().await?, id).await
    }
    pub async fn app_on(&self, conn: &mut PgConnection, id: &str) -> Result<App> {
        self.load_on(conn)
            .await?
            .catalog
            .apps
            .get(id)
            .cloned()
            .ok_or_else(ApiError::missing)
    }
    pub async fn pending_secret(
        conn: &mut PgConnection,
        actor: &str,
        key: &str,
        fingerprint: &str,
    ) -> Result<Option<String>> {
        let row: Option<(String, String)> = sqlx::query_as(
            "SELECT fingerprint,secret FROM pending_secrets WHERE actor=$1 AND key=$2",
        )
        .bind(actor)
        .bind(key)
        .fetch_optional(conn)
        .await?;
        match row {
            Some((fp, secret)) if fp == fingerprint => Ok(Some(secret)),
            Some(_) => Err(ApiError::conflict(
                "This idempotency key belongs to a different pending Accounts operation.",
            )),
            None => Ok(None),
        }
    }
    /// Whether an app is being registered with Accounts right now.
    pub async fn secret_reserved(conn: &mut PgConnection, app_id: &str) -> Result<bool> {
        Ok(
            sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM pending_secrets WHERE app_id=$1)")
                .bind(app_id)
                .fetch_one(conn)
                .await?,
        )
    }
    pub async fn reserve_secret(
        conn: &mut PgConnection,
        actor: &str,
        key: &str,
        fingerprint: &str,
        app_id: &str,
        secret: &str,
    ) -> Result<()> {
        if Self::secret_reserved(conn, app_id).await? {
            return Err(ApiError::conflict(
                "An Accounts operation for this app is pending. Retry the original request with its original idempotency key.",
            ));
        }
        sqlx::query("INSERT INTO pending_secrets(actor,key,fingerprint,app_id,secret,created_at) VALUES($1,$2,$3,$4,$5,$6)")
            .bind(actor)
            .bind(key)
            .bind(fingerprint)
            .bind(app_id)
            .bind(secret)
            .bind(now())
            .execute(conn)
            .await?;
        Ok(())
    }
    /// Keep the answer to a change, for a retry with the same idempotency key.
    pub async fn remember_answer(
        tx: &mut PgConnection,
        actor: &str,
        key: &str,
        fingerprint: &str,
        response: &Value,
    ) -> Result<()> {
        sqlx::query("INSERT INTO idempotency(actor,key,fingerprint,response,created_at) VALUES($1,$2,$3,$4,$5)")
            .bind(actor)
            .bind(key)
            .bind(fingerprint)
            .bind(response.to_string())
            .bind(now())
            .execute(tx)
            .await?;
        Ok(())
    }
    pub async fn replay(
        conn: &mut PgConnection,
        actor: &str,
        key: &str,
        fingerprint: &str,
    ) -> Result<Option<Value>> {
        let prior: Option<(String, String)> = sqlx::query_as(
            "SELECT fingerprint,response FROM idempotency WHERE actor=$1 AND key=$2",
        )
        .bind(actor)
        .bind(key)
        .fetch_optional(conn)
        .await?;
        match prior {
            None => Ok(None),
            Some((fp, response)) if fp == fingerprint => {
                let v: Value = serde_json::from_str(&response)
                    .map_err(|_| ApiError::unavailable("Stored replay response is invalid."))?;
                if let Some(error) = v.get("error") {
                    return Err(ApiError {
                        status: axum::http::StatusCode::from_u16(
                            v["_status"].as_u64().unwrap_or(422) as u16,
                        )
                        .unwrap_or(axum::http::StatusCode::UNPROCESSABLE_ENTITY),
                        code: error["code"]
                            .as_str()
                            .unwrap_or("package_validation_failed")
                            .into(),
                        message: error["message"]
                            .as_str()
                            .unwrap_or("Package validation failed.")
                            .into(),
                        hint: error["hint"]
                            .as_str()
                            .unwrap_or("Fix the package and upload with a new idempotency key.")
                            .into(),
                        details: error["details"].clone(),
                    });
                }
                if v["_secret_expired"] == true {
                    return Err(ApiError::new(
                        axum::http::StatusCode::CONFLICT,
                        "secret_replay_expired",
                        "This operation completed, but its one-time secret replay window has expired.",
                        "Get the app and rotate its secret if you did not save it. The operation will not run twice.",
                    ));
                }
                Ok(Some(v))
            }
            Some(_) => Err(ApiError::conflict(
                "This idempotency key already belongs to a different request.",
            )),
        }
    }
    /// Forget the one-time secrets in answers older than ten minutes. Safe to
    /// repeat, and safe on several copies at once.
    pub async fn expire_secret_replays(conn: &mut PgConnection) -> Result<usize> {
        const SECRETS: [&str; 3] = ["app_secret", "webhook_secret", "secret"];
        let rows: Vec<(String, String, String, String)> = sqlx::query_as(
            r#"SELECT actor,key,response,created_at FROM idempotency
               WHERE (response LIKE '%"app\_secret":%' OR response LIKE '%"webhook\_secret":%' OR response LIKE '%"secret":%')
                 AND response NOT LIKE '%"\_secret\_expired":true%'"#,
        )
        .fetch_all(&mut *conn)
        .await?;
        let limit = chrono::Utc::now() - chrono::Duration::minutes(10);
        let mut expired = 0;
        for (actor, key, response, created_at) in rows {
            if !chrono::DateTime::parse_from_rfc3339(&created_at).is_ok_and(|at| at < limit) {
                continue;
            }
            let Ok(Value::Object(mut answer)) = serde_json::from_str(&response) else {
                continue;
            };
            let before = answer.len();
            answer.retain(|name, _| !SECRETS.contains(&name.as_str()));
            if answer.len() == before {
                continue;
            }
            answer.insert("_secret_expired".into(), json!(true));
            expired += sqlx::query(
                "UPDATE idempotency SET response=$1 WHERE actor=$2 AND key=$3 AND response=$4",
            )
            .bind(Value::Object(answer).to_string())
            .bind(actor)
            .bind(key)
            .bind(response)
            .execute(&mut *conn)
            .await?
            .rows_affected() as usize;
        }
        Ok(expired)
    }

    pub async fn read(
        &self,
        path: &str,
        q: &BTreeMap<String, String>,
        who: Option<&Identity>,
    ) -> Result<Value> {
        if path.trim_matches('/') == "friendliness" {
            self.require_reviewer(who)?;
        }
        Self::read_from(&*self.catalog().await?, path, q, who)
    }
    /// Answer a read from a catalog that is already loaded. The review queue
    /// is only for reviewers: whoever asks for it here has checked that.
    pub fn read_from(
        c: &Catalog,
        path: &str,
        q: &BTreeMap<String, String>,
        who: Option<&Identity>,
    ) -> Result<Value> {
        let p: Vec<_> = path.trim_matches('/').split('/').collect();
        let mcp_targets = runtime_targets(c);
        let catalog_view = |app: &App| {
            let mut view = app.view(who);
            if app.mcp.is_some() {
                view["mcp_targets"] = json!(mcp_targets);
            }
            view
        };
        if p == ["friendliness"] {
            let mut queue = c.apps.values().filter(|a| a.published && a.deleted_at.is_none())
                .filter_map(|app| app.friendliness.pending.as_ref().map(|request|
                    json!({"app_id":app.app_id, "request":request,"silicon_friendly_level":app.friendliness.level})))
                .collect::<Vec<_>>();
            queue.sort_by(|a, b| {
                a["request"]["requested_at"]
                    .as_str()
                    .cmp(&b["request"]["requested_at"].as_str())
            });
            return Ok(json!({"items":queue}));
        }
        if p == ["me"] {
            return Ok(json!(need(who)?));
        }
        if p == ["people"] {
            let w = need(who)?;
            let mut stats: BTreeMap<String, (u64, u64, String)> = BTreeMap::new();
            for app in c.apps.values() {
                for event in &app.history {
                    if event.kind != "author.invited" {
                        continue;
                    }
                    let target = event.data["account_uuid"].as_str().or_else(|| {
                        c.invites
                            .iter()
                            .find(|i| Some(i.id.as_str()) == event.data["id"].as_str())
                            .and_then(|i| i.account_uuid.as_deref())
                    });
                    let Some(target) = target else { continue };
                    let peer = if event.actor_uuid == w.uuid {
                        target
                    } else if target == w.uuid {
                        &event.actor_uuid
                    } else {
                        continue;
                    };
                    if peer == w.uuid {
                        continue;
                    }
                    let entry = stats.entry(peer.into()).or_default();
                    if event.actor_uuid == w.uuid {
                        entry.0 += 1
                    } else {
                        entry.1 += 1
                    }
                    entry.2 = entry.2.clone().max(event.at.clone());
                }
            }
            let mut items:Vec<_>=stats.into_iter().map(|(uuid,(sent,received,at))|{
                let author=c.apps.values().flat_map(|a|&a.authors).find(|a|a.uuid==uuid);
                json!({"uuid":uuid,"id":author.map(|a|&a.id),"display_name":author.map(|a|&a.display_name),"pfp_url":author.and_then(|a|a.pfp_url.as_deref()),"sent":sent,"received":received,"last_invited_at":at})
            }).collect();
            items.sort_by(|a, b| {
                (2 * b["sent"].as_u64().unwrap_or(0) + b["received"].as_u64().unwrap_or(0))
                    .cmp(
                        &(2 * a["sent"].as_u64().unwrap_or(0)
                            + a["received"].as_u64().unwrap_or(0)),
                    )
                    .then_with(|| {
                        b["last_invited_at"]
                            .as_str()
                            .cmp(&a["last_invited_at"].as_str())
                    })
            });
            items.truncate(1000);
            return Ok(json!({"items":items}));
        }
        if p == ["invites"] {
            let w = need(who)?;
            return Ok(
                json!({"items":c.invites.iter().filter(|i|i.status=="pending"&&invite_matches(i,w)).collect::<Vec<_>>()}),
            );
        }
        if p.len() == 2 && p[0] == "authors" {
            let mut apps: Vec<_> = c
                .apps
                .values()
                .filter(|app| app.published && app.visible(who))
                .filter(|app| app.authors.iter().any(|author| author.uuid == p[1]))
                .collect();
            let author = apps
                .iter()
                .flat_map(|app| &app.authors)
                .find(|author| author.uuid == p[1])
                .cloned()
                .ok_or_else(ApiError::missing)?;
            apps.sort_by_key(|app| (app.name.to_lowercase(), app.app_id.clone()));
            let total = apps.len();
            let limit = page(q, "limit", 24).clamp(1, 100);
            let offset = page(q, "offset", 0);
            return Ok(json!({
                "uuid":author.uuid,"id":author.id,"display_name":author.display_name,"pfp_url":author.pfp_url,
                "items":apps.into_iter().skip(offset).take(limit).map(catalog_view).collect::<Vec<_>>(),
                "total":total
            }));
        }
        if p == ["apps"] {
            let mine = q.get("mine").is_some_and(|v| v == "true");
            let visibility = q.get("visibility").filter(|v| !v.is_empty());
            if visibility.is_some_and(|v| v != "public" && v != "private") {
                return Err(ApiError::bad("visibility must be public or private."));
            }
            if mine || visibility.is_some_and(|v| v == "private") {
                need(who)?;
            }
            let query = q.get("q").map(|v| v.to_lowercase()).unwrap_or_default();
            if query.len() > 512 {
                return Err(ApiError::bad("Search query is limited to 512 bytes."));
            }
            let minimum = q
                .get("min_level")
                .map(|v| {
                    v.parse::<u8>()
                        .ok()
                        .filter(|level| {
                            silicon_apps_package::SILICON_FRIENDLY_LEVELS.contains(level)
                        })
                        .ok_or_else(|| {
                            ApiError::bad("min_level must be an integer between 1 and 3.")
                        })
                })
                .transpose()?;
            // Tags help apps get found and let the store categorise them; they are matched through `q`, never
            // filtered by on their own. A caller still sending `tags` is told where the tag belongs.
            if q.contains_key("tags") {
                let mut error = ApiError::bad(
                    "Tags are not a search filter. Put the tag in q, for example /v1/apps?q=productivity.",
                );
                error.details = json!({"field":"tags","use":"q"});
                return Err(error);
            }
            let target = q.get("target").filter(|v| !v.is_empty());
            if target.is_some_and(|t| !TARGETS.contains(&t.as_str())) {
                let mut error = ApiError::bad("target is not a package target.");
                error.details = json!({"targets":TARGETS});
                return Err(error);
            }
            let sort = q
                .get("sort")
                .map(String::as_str)
                .filter(|v| !v.is_empty())
                .unwrap_or("relevance");
            if !SORTS.contains(&sort) {
                let mut error = ApiError::bad("sort is not supported.");
                error.details = json!({"sort":SORTS});
                return Err(error);
            }
            let limit = strict_page(q, "limit", 50, 1, 100)?;
            let offset = strict_page(q, "offset", 0, 0, usize::MAX)?;
            let mut apps: Vec<_> = c
                .apps
                .values()
                .filter(|a| {
                    a.deleted_at.is_some()
                        == (mine && q.get("deleted").is_some_and(|v| v == "true"))
                })
                .filter(|a| {
                    if mine {
                        a.is_author(who)
                    } else {
                        a.published && a.visible(who)
                    }
                })
                .filter(|a| visibility.is_none_or(|v| v == &a.visibility))
                .filter(|a| {
                    q.get("organization_id")
                        .is_none_or(|org| a.organization_id.as_ref() == Some(org))
                })
                .filter(|a| {
                    q.get("shared_with_me").is_none_or(|v| v != "true")
                        || who.is_some_and(|w| {
                            a.is_author(Some(w))
                                && a.history.first().is_none_or(|h| h.actor_uuid != w.uuid)
                        })
                })
                .filter(|a| {
                    q.get("shared_by")
                        .is_none_or(|uuid| a.authors.iter().any(|author| &author.uuid == uuid))
                })
                .filter(|a| minimum.is_none_or(|n| a.friendliness.level.is_some_and(|l| l >= n)))
                .filter(|a| {
                    target.is_none_or(|t| {
                        a.targets().contains(t) || (a.mcp.is_some() && mcp_targets.contains(t))
                    })
                })
                .filter_map(|a| search_score(a, &query).map(|s| (s, a)))
                .collect();
            let by_rating = |a: &App, b: &App| {
                b.rating()
                    .unwrap_or(-1.0)
                    .partial_cmp(&a.rating().unwrap_or(-1.0))
                    .unwrap_or(std::cmp::Ordering::Equal)
            };
            apps.sort_by(|(sa, a), (sb, b)| {
                match sort {
                    "rating" => by_rating(a, b).then_with(|| b.reviews.len().cmp(&a.reviews.len())),
                    "installs" => b.installs.cmp(&a.installs),
                    "name" => a.name.to_lowercase().cmp(&b.name.to_lowercase()),
                    "updated" => b.updated_at.cmp(&a.updated_at),
                    "newest" => b.created_at.cmp(&a.created_at),
                    // Preserve exact and prefix navigation. Within discovery
                    // results rank higher team awards before ratings.
                    _ => navigation_score(*sb)
                        .cmp(&navigation_score(*sa))
                        .then_with(|| b.friendliness.level.cmp(&a.friendliness.level))
                        .then_with(|| sb.cmp(sa))
                        .then_with(|| by_rating(a, b)),
                }
                .then_with(|| a.app_id.cmp(&b.app_id))
            });
            let total = apps.len();
            let next_offset = (offset.saturating_add(limit) < total).then(|| offset + limit);
            return Ok(json!({
                "items":apps.into_iter().skip(offset).take(limit).map(|(_,a)|catalog_view(a)).collect::<Vec<_>>(),
                "total":total,
                "limit":limit,
                "offset":offset,
                "next_offset":next_offset,
                "sort":sort
            }));
        }
        if p.len() < 2 || p[0] != "apps" {
            return Err(ApiError::missing());
        }
        let app = c.apps.get(p[1]).ok_or_else(ApiError::missing)?;
        if app.deleted_at.is_some() && p.len() == 2 && app.is_admin(who) {
            return Ok(catalog_view(app));
        }
        if !app.visible(who) {
            return Err(ApiError::missing());
        }
        if p.len() == 2 {
            return Ok(catalog_view(app));
        }
        if p.len() != 3 {
            return Err(ApiError::missing());
        }
        match p[2] {
            "organization-access" => {
                admin(app, who)?;
                Ok(json!(app.organization_access))
            }
            "storage-schema" => {
                author(app, who)?;
                Ok(json!({"app_id":app.app_id,"schema":app.user_storage}))
            }
            "authors" => Ok(json!({"items":app.authors,"organizations":app.author_organizations})),
            "readiness" => {
                author(app, who)?;
                Ok(app.readiness())
            }
            "packages" => {
                author(app, who)?;
                Ok(json!({"items":app.packages}))
            }
            "invites" => {
                author(app, who)?;
                Ok(
                    json!({"items":c.invites.iter().filter(|i|i.app_id==app.app_id).collect::<Vec<_>>()}),
                )
            }
            "history" => {
                author(app, who)?;
                Ok(
                    json!({"items":app.history.iter().rev().skip(page(q,"offset",0)).take(page(q,"limit",100).min(500)).collect::<Vec<_>>(),"total":app.history.len()}),
                )
            }
            "releases" => Ok(
                json!({"items":app.releases.iter().rev().filter(|r|q.get("channel").is_none_or(|ch|ch==&r.channel)).collect::<Vec<_>>()}),
            ),
            "reviews" => {
                Ok(json!({"items":app.reviews,"rating":app.rating(),"count":app.reviews.len()}))
            }
            "resolve" => {
                let channel = q.get("channel").map(String::as_str).unwrap_or("production");
                if !["production", "development"].contains(&channel) {
                    return Err(ApiError::bad("channel must be production or development."));
                }
                let variant = q.get("variant").map(String::as_str).unwrap_or("cli");
                if !matches!(variant, "auto" | "cli" | "mcp") {
                    return Err(ApiError::bad("variant must be auto, cli or mcp."));
                }
                // Legacy resolvers and exact version requests always get a signed archive.
                let current = channel == "production" && !q.contains_key("version");
                if variant == "mcp" && !current {
                    return Err(ApiError::bad(
                        "MCP is app-wide. Omit the development channel and exact version.",
                    ));
                }
                let has_native = app.latest("production").is_some_and(|r| {
                    app.packages.iter().any(|p| {
                        r.package_ids.contains(&p.id) && Some(&p.target) == q.get("target")
                    })
                });
                if variant == "mcp"
                    || (variant == "auto" && current && app.mcp.is_some() && !has_native)
                {
                    let target = q
                        .get("target")
                        .filter(|s| TARGETS.contains(&s.as_str()))
                        .ok_or_else(|| ApiError::bad("Supply a supported target."))?;
                    let mcp = app
                        .mcp
                        .as_ref()
                        .ok_or_else(|| ApiError::bad("This app has no MCP endpoint."))?;
                    return Ok(
                        json!({"app_id":app.app_id,"variant":"mcp","target":target,"mcp":mcp}),
                    );
                }
                let release = if let Some(v) = q.get("version") {
                    app.releases
                        .iter()
                        .find(|r| r.channel == channel && &r.version == v)
                } else {
                    app.latest(channel)
                }
                .ok_or_else(|| {
                    let mut error = ApiError::new(
                        axum::http::StatusCode::NOT_FOUND,
                        "release_not_found",
                        format!("No {channel} release matches this request."),
                        "Use the development channel or choose an available version.",
                    );
                    error.details =
                        json!({"channel":channel,"withdrawn":app.withdrawn(Some(channel))});
                    error
                })?;
                // A withdrawn release is never served, not even by exact version.
                if let Some(w) = &release.withdrawn {
                    let replacement = app.latest(channel);
                    let mut error = ApiError::new(
                        axum::http::StatusCode::GONE,
                        "release_withdrawn",
                        format!(
                            "{} {channel} {} was withdrawn: {}",
                            app.app_id, release.version, w.reason
                        ),
                        match replacement {
                            Some(r) => format!(
                                "Install {} {} instead: it is the latest good {channel} release.",
                                app.app_id, r.version
                            ),
                            None => format!(
                                "No good {channel} release is available yet. Try again after the authors publish one."
                            ),
                        },
                    );
                    error.details = json!({"release_id":release.id,"version":release.version,"channel":channel,"reason":w.reason,"withdrawn_at":w.at,"replacement":replacement.map(|r|json!({"release_id":r.id,"version":r.version}))});
                    return Err(error);
                }
                let target = q
                    .get("target")
                    .ok_or_else(|| ApiError::bad("target is required."))?;
                let package = app
                    .packages
                    .iter()
                    .find(|p| &p.target == target && release.package_ids.contains(&p.id))
                    .ok_or_else(|| {
                        let reason = release.unsupported_targets.get(target);
                        let mut error = ApiError::new(
                            axum::http::StatusCode::NOT_FOUND,
                            "target_unavailable",
                            match reason {
                                Some(reason) => format!(
                                    "{} {} does not support {target}. The authors say: {reason}",
                                    app.app_id, release.version
                                ),
                                None => format!("This release does not support {target}."),
                            },
                            "Choose a supported target shown on the app page.",
                        );
                        error.details = json!({"target":target,"reason":reason});
                        error
                    })?;
                // Every package Apps serves is signed.
                let signature =
                    crate::signing::resolution_signature(release, package).ok_or_else(|| {
                        ApiError::new(
                            axum::http::StatusCode::SERVICE_UNAVAILABLE,
                            "release_not_signed",
                            "This release's package has no signature yet, so it is not served.",
                            "Try again in a minute. If it lasts, report it with silicon-apps report.",
                        )
                    })?;
                Ok(json!({
                    "app_id":app.app_id,
                    "release":release,
                    "package":package,
                    "download_path":format!("/v1/apps/{}/packages/{}/download",app.app_id,package.id),
                    "signature":signature,
                    "author_signature":package.author_signature,
                    "install_script":package.install_script,
                    "withdrawn":app.withdrawn(Some(channel)),
                }))
            }
            _ => Err(ApiError::missing()),
        }
    }
    /// Change something, as the HTTP layer does after its own checks.
    pub async fn mutate(&self, m: Mutation<'_>) -> Result<(Value, bool)> {
        self.mutate_on(&mut *self.gate().await?, m).await
    }
    /// The same for a request that holds the gate already.
    pub async fn mutate_on(
        &self,
        conn: &mut PgConnection,
        m: Mutation<'_>,
    ) -> Result<(Value, bool)> {
        if m.path.starts_with("friendliness/") {
            self.require_reviewer(m.who)?;
        }
        Self::expire_secret_replays(conn).await?;
        let actor = m.who.map(|i| i.uuid.as_str()).unwrap_or("anonymous");
        let fingerprint = format!("{}:{}:{}", m.method, m.path, m.digest);
        if let Some(mut v) = Self::replay(conn, actor, m.key, &fingerprint).await? {
            let parts: Vec<_> = m.path.split('/').collect();
            if parts.len() == 3 && parts[0] == "invites" {
                let catalog = self.load_on(conn).await?.catalog;
                Self::authorize_invitation(&catalog, parts[1], need(m.who)?)?;
            }
            if parts.len() >= 2 && parts[0] == "apps" {
                let app = self.app_on(conn, parts[1]).await?;
                authorize_retry(&app, m.who, m.method, &parts)?;
            } else if parts == ["apps"]
                && let Some(id) = v["app"]["app_id"].as_str()
            {
                let app = self.app_on(conn, id).await?;
                author(&app, m.who)?;
                if app.deleted_at.is_some() {
                    return Err(ApiError::missing());
                }
                if let Some(org) = &app.organization_id {
                    if !need(m.who)?.publishing.allows(
                        org,
                        silicon_publishing_policy::ResourceKind::Apps,
                        &app.organization_access,
                        silicon_publishing_policy::Permission::Create,
                    ) {
                        return Err(ApiError::forbidden());
                    }
                    if let Some(object) = v.as_object_mut() {
                        object.remove("app_secret");
                    }
                }
            }
            return Ok((v, true));
        }
        let mut tx = conn.begin().await?;
        let loaded = self.load_to_change(&mut tx).await?;
        let mut c = (*loaded.catalog).clone();
        let before = crate::events::marks(&c);
        let mut outbox = vec![];
        let mut response = apply(&mut c, &m, &mut outbox)?;
        let path: Vec<_> = m.path.split('/').collect();
        if let ["apps", app, "storage-schema"] = path.as_slice() {
            crate::user_storage::check_existing_records(
                &mut tx,
                app,
                c.apps[*app].user_storage.as_ref().unwrap(),
            )
            .await?;
        }
        if let Some(signer) = &self.signer
            && crate::signing::sign_catalog(&mut c, signer) > 0
        {
            // A new or promoted release answers with its signatures.
            let p: Vec<_> = m.path.trim_matches('/').split('/').collect();
            if let (Some(app_id), Some(release_id)) = (p.get(1), response["id"].as_str())
                && response.get("package_ids").is_some()
                && let Some(release) = c
                    .apps
                    .get(*app_id)
                    .and_then(|a| a.releases.iter().find(|r| r.id == release_id))
            {
                response = json!(release);
            }
        }
        for (id, app) in &mut c.apps {
            for event in app.history.iter_mut().skip(*before.get(id).unwrap_or(&0)) {
                event.idempotency_key = Some(m.key.into());
            }
        }
        let appended = Self::save_catalog(&mut tx, &c, loaded.revision, &before).await?;
        Self::remember_answer(&mut tx, actor, m.key, &fingerprint, &response).await?;
        sqlx::query("DELETE FROM pending_secrets WHERE actor=$1 AND key=$2")
            .bind(actor)
            .bind(m.key)
            .execute(&mut *tx)
            .await?;
        for (kind, body) in outbox {
            queue(&mut tx, &kind, &body).await?;
        }
        if let (Some(shot), Some(report_id)) =
            (&m.prepared.report_screenshot, response["id"].as_str())
        {
            sqlx::query("INSERT INTO report_screenshots(report_id,key_hash,name,content_type,data,created_at) VALUES($1,$2,$3,$4,$5,$6)")
                .bind(report_id)
                .bind(hash(shot.key.as_bytes()))
                .bind(&shot.name)
                .bind(shot.content_type)
                .bind(&shot.bytes)
                .bind(now())
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        if appended > 0 {
            self.notify_events();
        }
        Ok((response, false))
    }
    /// A report's screenshot as `(content_type, name, bytes)` when `key` is
    /// the one mailed to the maintainers.
    pub async fn report_screenshot(
        &self,
        report_id: &str,
        key: &str,
    ) -> Result<Option<(String, String, Vec<u8>)>> {
        let row: Option<(String, String, String, Vec<u8>)> = sqlx::query_as(
            "SELECT key_hash,content_type,name,data FROM report_screenshots WHERE report_id=$1",
        )
        .bind(report_id)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.and_then(|(stored, content_type, name, data)| {
            let given = hash(key.as_bytes());
            let same = stored.len() == given.len()
                && stored
                    .bytes()
                    .zip(given.bytes())
                    .fold(0u8, |d, (a, b)| d | (a ^ b))
                    == 0;
            (!key.is_empty() && same).then_some((content_type, name, data))
        }))
    }
    pub async fn validation_failure(
        &self,
        conn: &mut PgConnection,
        app_id: &str,
        who: &str,
        key: &str,
        fingerprint: &str,
        error: &ApiError,
    ) -> Result<()> {
        let mut tx = conn.begin().await?;
        let loaded = self.load_to_change(&mut tx).await?;
        let mut c = (*loaded.catalog).clone();
        let marks = crate::events::marks(&c);
        let app = c.apps.get_mut(app_id).ok_or_else(ApiError::missing)?;
        app.event(who, "package.validation_failed", error.details.clone());
        app.history.last_mut().unwrap().idempotency_key = Some(key.into());
        let response = json!({"_status":error.status.as_u16(),"error":{"code":error.code,"message":error.message,"hint":error.hint,"details":error.details}});
        Self::save_catalog(&mut tx, &c, loaded.revision, &marks).await?;
        Self::remember_answer(&mut tx, who, key, fingerprint, &response).await?;
        tx.commit().await?;
        self.notify_events();
        Ok(())
    }
}
/// Queue mail or a sync with Accounts, in the transaction that asks for it.
pub async fn queue(tx: &mut PgConnection, kind: &str, body: &Value) -> Result<()> {
    sqlx::query("INSERT INTO outbox(id,kind,body,created_at) VALUES($1,$2,$3,$4)")
        .bind(new_id())
        .bind(kind)
        .bind(body.to_string())
        .bind(now())
        .execute(&mut *tx)
        .await?;
    // The worker that sends it may be asleep, or on another copy.
    crate::events::announce(tx).await
}
fn page(q: &BTreeMap<String, String>, key: &str, default: usize) -> usize {
    q.get(key).and_then(|v| v.parse().ok()).unwrap_or(default)
}
/// A pagination value that must be a whole number in range when present.
fn strict_page(
    q: &BTreeMap<String, String>,
    key: &str,
    default: usize,
    min: usize,
    max: usize,
) -> Result<usize> {
    match q.get(key).filter(|v| !v.is_empty()) {
        None => Ok(default),
        Some(v) => v
            .parse::<usize>()
            .ok()
            .filter(|n| (min..=max).contains(n))
            .ok_or_else(|| {
                ApiError::bad(if max == usize::MAX {
                    format!("{key} must be a whole number of at least {min}.")
                } else {
                    format!("{key} must be a whole number from {min} to {max}.")
                })
            }),
    }
}

/// Validate uploaded integration material without fetching remote URLs or interpreting Markdown.
fn validate_interface_url(value: &str) -> Result<()> {
    if value.len() > 2048 || value.trim() != value {
        return Err(ApiError::bad(
            "URL must be at most 2048 bytes with no surrounding whitespace.",
        ));
    }
    let url = url::Url::parse(value).map_err(|_| ApiError::bad("Enter a valid HTTPS URL."))?;
    if url.scheme() != "https"
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err(ApiError::bad(
            "URL must use HTTPS and must not contain credentials.",
        ));
    }
    Ok(())
}
fn validate_interface_name(value: &Value, field: &str, max: usize) -> Result<()> {
    let name = value
        .as_str()
        .ok_or_else(|| ApiError::bad(format!("{field} must be a string.")))?;
    if name.trim().is_empty() || name.len() > max || name.chars().any(char::is_control) {
        return Err(ApiError::bad(format!(
            "{field} must be nonempty, at most {max} bytes, and have no control characters."
        )));
    }
    Ok(())
}
fn validate_interface_file(value: &Value, markdown: bool) -> Result<usize> {
    let obj = value
        .as_object()
        .ok_or_else(|| ApiError::bad("A file must have name and content."))?;
    if obj.len() != 2 || !obj.contains_key("name") || !obj.contains_key("content") {
        return Err(ApiError::bad("A file must contain only name and content."));
    }
    validate_interface_name(&obj["name"], "file name", 255)?;
    let name = obj["name"].as_str().unwrap();
    if name.contains(['/', '\\']) || (markdown && !name.to_ascii_lowercase().ends_with(".md")) {
        return Err(ApiError::bad(
            "Use a plain file name; use case files must end in .md.",
        ));
    }
    let content = obj["content"]
        .as_str()
        .ok_or_else(|| ApiError::bad("File content must be UTF-8 text."))?;
    if content.trim().is_empty() || content.len() > 100 * 1024 {
        return Err(ApiError::bad(
            "File content must be nonempty and at most 100 KiB.",
        ));
    }
    Ok(content.len())
}
fn validate_interface_use_cases(value: &Value) -> Result<Vec<Value>> {
    let cases = value
        .as_array()
        .ok_or_else(|| ApiError::bad("interface_use_cases must be an array or null."))?;
    if cases.len() > 20 {
        return Err(ApiError::bad("At most 20 interface use cases are allowed."));
    }
    let mut total = 0usize;
    for case in cases {
        let obj = case
            .as_object()
            .ok_or_else(|| ApiError::bad("Each use case must contain name and files."))?;
        if obj.len() != 2 || !obj.contains_key("name") || !obj.contains_key("files") {
            return Err(ApiError::bad(
                "Each use case must contain only name and files.",
            ));
        }
        validate_interface_name(&obj["name"], "use case name", 120)?;
        let files = obj["files"]
            .as_array()
            .ok_or_else(|| ApiError::bad("Use case files must be an array."))?;
        if !(1..=10).contains(&files.len()) {
            return Err(ApiError::bad("Each use case needs 1–10 Markdown files."));
        }
        for file in files {
            total += validate_interface_file(file, true)?;
        }
    }
    if total > 1024 * 1024 {
        return Err(ApiError::bad(
            "Use case files may contain at most 1 MiB in total.",
        ));
    }
    Ok(cases.clone())
}
fn validate_interface_license(value: &Value) -> Result<()> {
    let obj = value
        .as_object()
        .ok_or_else(|| ApiError::bad("interface_license must be an object or null."))?;
    match obj.get("kind").and_then(Value::as_str) {
        Some("preset")
            if obj.len() == 2
                && [
                    "free",
                    "attribution",
                    "attribution_unless_paid",
                    "permission_required",
                ]
                .contains(&obj.get("preset").and_then(Value::as_str).unwrap_or("")) =>
        {
            Ok(())
        }
        Some("link") if obj.len() == 2 => validate_interface_url(
            obj.get("url")
                .and_then(Value::as_str)
                .ok_or_else(|| ApiError::bad("License link needs an HTTPS URL."))?,
        ),
        Some("file") if obj.len() == 3 => {
            let file = json!({"name":obj.get("name"),"content":obj.get("content")});
            validate_interface_file(&file, false)?;
            Ok(())
        }
        _ => Err(ApiError::bad(
            "Choose a supported license preset, HTTPS link, or text file.",
        )),
    }
}

fn apply(c: &mut Catalog, m: &Mutation<'_>, outbox: &mut Vec<(String, Value)>) -> Result<Value> {
    let p: Vec<_> = m.path.trim_matches('/').split('/').collect();
    if !mutation_route_exists(m.method, &p) {
        return Err(ApiError::missing());
    }
    let b = m.body;
    let who = m.who;
    let actor = who.map(|i| i.uuid.as_str()).unwrap_or("anonymous");
    if let ["friendliness", id] = p.as_slice() {
        let app = c.apps.get_mut(*id).ok_or_else(ApiError::missing)?;
        return crate::friendliness::decide(app, need(who)?, b);
    }
    if p == ["platforms"] && m.method == "POST" {
        let w = need(who)?;
        let target = str_field(b, "target")?;
        if !TARGETS.contains(&target) {
            return Err(ApiError::bad("Unsupported target."));
        }
        let targets = c.platforms.entry(w.uuid.clone()).or_default();
        if !targets.iter().any(|t| t == target) {
            targets.push(target.into());
        }
        return Ok(json!({"registered":true,"target":target}));
    }
    if p == ["reports"] && m.method == "POST" {
        let message = str_field(b, "message")?;
        if message.trim().is_empty() || message.len() > 20000 {
            return Err(ApiError::bad("message must contain 1–20,000 bytes."));
        }
        let mut report = json!({"id":new_id(),"message":message,"pr":b.get("pr"),"actor_uuid":actor,"created_at":now(),"recipients":["saketdev12@gmail.com","shubhastro2@gmail.com","bugs@teamofsilicons.com"]});
        let mut mail = report.clone();
        if let Some(shot) = &m.prepared.report_screenshot {
            let about =
                json!({"name":shot.name,"content_type":shot.content_type,"size":shot.bytes.len()});
            report["screenshot"] = about.clone();
            // The mail bridge renders only `message` and `pr`, so the link
            // also goes into the mailed message. The catalog keeps no link.
            let url = shot.url(report["id"].as_str().unwrap());
            mail["message"] = json!(crate::reports::message_with_link(message, &url));
            mail["screenshot"] = about;
            mail["screenshot"]["url"] = json!(url);
        }
        c.reports.push(report.clone());
        outbox.push(("mail.report".into(), mail));
        return Ok(json!({"id":report["id"],"status":"queued"}));
    }
    if p == ["apps"] && m.method == "POST" {
        let w = need(who)?;
        let id = str_field(b, "app_id")?;
        // A historical Accounts ID shorter than a new ID is valid only for the
        // owner the operator configured; to anyone else it is an invalid ID.
        let historical = m.prepared.historical_app_id
            && !valid_app_id(id)
            && silicon_apps_package::valid_existing_app_id(id);
        if !valid_app_id(id) && !historical {
            return Err(ApiError::bad(
                "app_id must be 3–30 lowercase letters, digits, hyphens or underscores.",
            ));
        }
        if reserved_app_id(id) {
            return Err(ApiError::conflict(
                "This app_id is reserved for a built-in Silicon Accounts service.",
            ));
        }
        if c.apps.contains_key(id) {
            return Err(ApiError::conflict(
                "This app_id already exists and cannot be reused.",
            ));
        }
        let name = str_field(b, "name")?.trim();
        if name.is_empty() || name.chars().count() > 120 {
            return Err(ApiError::bad("name must contain 1–120 characters."));
        }
        let secret =
            m.prepared.secret.as_ref().ok_or_else(|| {
                ApiError::unavailable("Accounts app registration did not complete.")
            })?;
        let organization_id = b
            .get("organization_id")
            .filter(|v| !v.is_null())
            .map(|v| {
                v.as_str()
                    .ok_or_else(|| ApiError::bad("organization_id must be a string."))
            })
            .transpose()?;
        if organization_id.is_some()
            && let Some(error) = &w.publishing_error
        {
            return Err(ApiError::unavailable(error));
        }
        let organization = organization_id
            .map(|id| {
                w.publishing
                    .organization(id)
                    .filter(|_| {
                        w.publishing.allows(
                            id,
                            ResourceKind::Apps,
                            &ResourcePolicy::default(),
                            Permission::Create,
                        )
                    })
                    .ok_or_else(ApiError::forbidden)
            })
            .transpose()?;
        let mut app = App {
            mcp: None,
            friendliness: Default::default(),
            deleted_at: None,
            author_organizations: Vec::new(),
            organization_id: organization.map(|o| o.org_id.clone()),
            organization_name: organization.map(|o| o.name.clone()),
            organization_logo_url: organization.and_then(|o| o.logo_url.clone()),
            organization_access: if organization.is_some() {
                ResourcePolicy::for_creator(&w.uuid)
            } else {
                ResourcePolicy::default()
            },
            user_storage: b
                .get("user_storage")
                .filter(|v| !v.is_null())
                .map(crate::user_storage::schema)
                .transpose()?,
            app_id: id.into(),
            name: name.into(),
            description: b["description"].as_str().unwrap_or_default().into(),
            tagline: match b.get("tagline") {
                Some(_) => str_field(b, "tagline")?.trim().into(),
                None => String::new(),
            },
            logo: b["logo"].as_str().unwrap_or_default().into(),
            logo_alt: String::new(),
            banner: String::new(),
            banner_alt: String::new(),
            tags: vec![],
            visibility: if organization.is_some() {
                "private"
            } else {
                "public"
            }
            .into(),
            domains: vec![],
            account_ids: vec![],
            access_uuids: vec![],
            links: json!({}),
            interface_documentation_required: true,
            interface_api_documentation_url: None,
            interface_use_cases: None,
            interface_license: None,
            carousel: vec![],
            published: false,
            setup_step: 1,
            created_at: now(),
            updated_at: now(),
            authors: vec![Author::from_identity(w)],
            admin_uuid: w.uuid.clone(),
            packages: vec![],
            releases: vec![],
            reviews: vec![],
            installs: 0,
            history: vec![],
            secret_hash: hash(secret.as_bytes()),
        };
        validate_details(&app)?;
        let mut created = json!({"name":name});
        if historical {
            created["historical_app_id"] = json!(true);
        }
        app.event(actor, "app.created", created);
        let view = app.view(who);
        let response = if app.organization_id.is_some() {
            json!({"app":view})
        } else {
            json!({"app":view,"app_secret":secret})
        };
        c.apps.insert(id.into(), app);
        return Ok(response);
    }
    if p.len() == 3 && p[0] == "invites" && m.method == "POST" {
        let w = need(who)?;
        let invite = c
            .invites
            .iter_mut()
            .find(|i| i.id == p[1])
            .ok_or_else(ApiError::missing)?;
        if !invite_matches(invite, w) {
            return Err(ApiError::missing());
        }
        if invite.status != "pending" {
            return Err(ApiError::conflict("This invitation is no longer pending."));
        }
        let app = c
            .apps
            .get_mut(&invite.app_id)
            .ok_or_else(ApiError::missing)?;
        if app.deleted_at.is_some() {
            return Err(ApiError::missing());
        }
        match p[2] {
            "accept" if invite.to.starts_with("org:") => {
                let org = invite.to.trim_start_matches("org:").to_owned();
                if !app.author_organizations.contains(&org) {
                    app.author_organizations.push(org.clone());
                }
                invite.status = "accepted".into();
                app.event(
                    actor,
                    "author.joined",
                    json!({"invite_id":invite.id,"organization_id":org}),
                );
            }
            "accept" => {
                if let Some(org) = &app.organization_id {
                    if w.publishing.organization(org).is_none() {
                        return Err(ApiError::forbidden());
                    }
                    app.organization_access
                        .grants
                        .extend(ResourcePolicy::for_creator(&w.uuid).grants);
                }
                if !app.authors.iter().any(|a| a.uuid == w.uuid) {
                    app.authors.push(Author::from_identity(w));
                }
                invite.status = "accepted".into();
                invite.account_uuid = Some(w.uuid.clone());
                app.event(
                    actor,
                    "author.joined",
                    json!({"invite_id":invite.id,"uuid":w.uuid}),
                );
                outbox.push(("accounts.sync".into(), json!({"app_id":app.app_id})));
            }
            "decline" => {
                invite.status = "declined".into();
                app.event(
                    actor,
                    "author.invite_declined",
                    json!({"invite_id":invite.id}),
                );
            }
            _ => return Err(ApiError::missing()),
        };
        return Ok(json!({"status":invite.status}));
    }
    if p.len() < 2 || p[0] != "apps" {
        return Err(ApiError::missing());
    }
    let app = c.apps.get_mut(p[1]).ok_or_else(ApiError::missing)?;
    if m.method == "DELETE" && p.len() == 2 {
        admin(app, who)?;
        if matches!(
            app.app_id.as_str(),
            "silicon-apps" | "silicon-accounts" | "developer"
        ) {
            return Err(ApiError::bad(
                "Core platform apps cannot be deleted through this API.",
            ));
        }
        if app.deleted_at.is_none() {
            app.deleted_at = Some(now());
            app.event(actor, "app.deleted", json!({"restore_days":30}));
            for invite in c
                .invites
                .iter_mut()
                .filter(|i| i.app_id == app.app_id && i.status == "pending")
            {
                invite.status = "cancelled".into();
            }
            outbox.push(("accounts.sync".into(), json!({"app_id":app.app_id})));
        }
        return Ok(app.view(who));
    }
    if m.method == "POST" && p.len() == 3 && p[2] == "restore" {
        admin(app, who)?;
        let at = app
            .deleted_at
            .as_deref()
            .ok_or_else(|| ApiError::conflict("This app is not deleted."))?;
        let at = chrono::DateTime::parse_from_rfc3339(at)
            .map_err(|_| ApiError::unavailable("The deletion timestamp is invalid."))?;
        if chrono::Utc::now() >= at + chrono::Duration::days(30) {
            return Err(ApiError::conflict(
                "The 30-day app recovery period has ended. Its ID remains reserved.",
            ));
        }
        app.deleted_at = None;
        app.event(actor, "app.restored", json!({}));
        outbox.push(("accounts.sync".into(), json!({"app_id":app.app_id})));
        return Ok(app.view(who));
    }
    if app.deleted_at.is_some() {
        return Err(ApiError::missing());
    }
    if p.len() == 3 && p[2] == "installs" && m.method == "POST" {
        if !app.published || !app.visible(who) {
            return Err(ApiError::missing());
        }
        let release_id = str_field(b, "release_id")?;
        let package_id = str_field(b, "package_id")?;
        let mcp_install = app
            .mcp
            .as_ref()
            .is_some_and(|m| m.id == release_id && package_id == "mcp");
        if !mcp_install
            && !app
                .releases
                .iter()
                .any(|r| r.id == release_id && r.package_ids.iter().any(|p| p == package_id))
        {
            return Err(ApiError::bad(
                "package_id must belong to the installed release.",
            ));
        }
        if let Some(w) = who
            && let Some(pkg) = app.packages.iter().find(|p| p.id == package_id)
        {
            let targets = c.platforms.entry(w.uuid.clone()).or_default();
            if !targets.contains(&pkg.target) {
                targets.push(pkg.target.clone());
            }
        }
        app.installs += 1;
        app.event(actor, "app.installed", b.clone());
        return Ok(json!({"installs":app.installs}));
    }
    if p.len() == 3 && p[2] == "review" {
        let w = need(who)?;
        if m.method == "DELETE" && app.reviews.iter().any(|r| r.uuid == w.uuid) {
            // Review ownership survives loss of access to the app. This returns no
            // app details and only removes the authenticated account's own review.
            app.reviews.retain(|r| r.uuid != w.uuid);
            app.event(actor, "review.removed", json!({}));
            return Ok(json!({"status":"removed"}));
        }
        if !app.published || !app.visible(who) {
            return Err(ApiError::missing());
        }
        if m.method == "DELETE" {
            app.reviews.retain(|r| r.uuid != w.uuid);
            app.event(actor, "review.removed", json!({}));
            return Ok(json!({"status":"removed"}));
        }
        if m.method != "PUT" {
            return Err(ApiError::missing());
        }
        let rating = b["rating"]
            .as_u64()
            .filter(|r| (1..=5).contains(r))
            .ok_or_else(|| ApiError::bad("rating must be an integer from 1 to 5."))?
            as u8;
        let text = b["text"].as_str().unwrap_or_default();
        if text.chars().count() > 600 {
            return Err(ApiError::bad("Review text is limited to 600 characters."));
        }
        let review = Review {
            uuid: w.uuid.clone(),
            id: w.id.clone(),
            rating,
            text: text.into(),
            updated_at: now(),
        };
        app.reviews.retain(|r| r.uuid != w.uuid);
        app.reviews.push(review.clone());
        app.event(actor, "review.updated", json!({"rating":rating}));
        return Ok(json!(review));
    }
    author(app, who)?;
    if app.uses_organization_permissions(who)
        && !app.permits(who, mutation_permission(m.method, &p))
    {
        return Err(ApiError::forbidden());
    }
    if p.len() == 3 && p[2] == "organization-access" && m.method == "PUT" {
        if app.organization_id.is_none() {
            return Err(ApiError::bad(
                "This app is published from a personal account.",
            ));
        }
        let policy: ResourcePolicy = serde_json::from_value(b.clone())
            .map_err(|_| ApiError::bad("Supply a valid organization resource policy."))?;
        policy.validate().map_err(ApiError::bad)?;
        app.organization_access = policy;
        app.event(
            actor,
            "app.access_changed",
            json!({"organization_access":app.organization_access}),
        );
        return Ok(app.view(who));
    }
    if p.len() == 3 && p[2] == "storage-schema" && m.method == "PUT" {
        let next = crate::user_storage::schema(b)?;
        crate::user_storage::extend_schema(app.user_storage.as_ref(), &next)?;
        app.event(
            actor,
            "app.details_changed",
            json!({"storage_keys":next.keys().collect::<Vec<_>>()}),
        );
        app.user_storage = Some(next);
        return Ok(json!({"app_id":app.app_id,"schema":app.user_storage}));
    }
    if p.len() == 2 && m.method == "PATCH" {
        let obj = b
            .as_object()
            .ok_or_else(|| ApiError::bad("Expected a JSON object."))?;
        for key in obj.keys() {
            if ![
                "name",
                "description",
                "tagline",
                "tags",
                "logo",
                "logo_alt",
                "banner",
                "banner_alt",
                "carousel",
                "links",
                "interface_api_documentation_url",
                "interface_use_cases",
                "interface_license",
                "setup_step",
            ]
            .contains(&key.as_str())
            {
                return Err(ApiError::bad(format!(
                    "Field `{key}` cannot be changed here."
                )));
            }
        }
        if let Some(value) = b.get("interface_api_documentation_url") {
            app.interface_api_documentation_url = if value.is_null() {
                None
            } else {
                let url = value.as_str().ok_or_else(|| {
                    ApiError::bad("interface_api_documentation_url must be an HTTPS URL or null.")
                })?;
                validate_interface_url(url)?;
                Some(match &app.interface_api_documentation_url {
                    Some(saved) => moved_links::keep(saved, url),
                    None => url.to_owned(),
                })
            };
            if app.published
                && app.interface_documentation_required
                && app.interface_api_documentation_url.is_none()
            {
                return Err(ApiError::bad(
                    "Published apps must retain their interface API documentation URL.",
                ));
            }
        }
        if let Some(value) = b.get("interface_use_cases") {
            app.interface_use_cases = if value.is_null() {
                None
            } else {
                Some(validate_interface_use_cases(value)?)
            };
        }
        if let Some(value) = b.get("interface_license") {
            app.interface_license = if value.is_null() {
                None
            } else {
                validate_interface_license(value)?;
                Some(value.clone())
            };
        }
        for (key, dest) in [
            ("name", &mut app.name),
            ("description", &mut app.description),
            ("logo", &mut app.logo),
            ("banner", &mut app.banner),
            ("logo_alt", &mut app.logo_alt),
            ("banner_alt", &mut app.banner_alt),
        ] {
            if b.get(key).is_some() {
                let sent = str_field(b, key)?;
                *dest = match key {
                    "logo" | "banner" => moved_links::keep(dest, sent),
                    _ => sent.to_owned(),
                };
            }
        }
        if b.get("tagline").is_some() {
            app.tagline = str_field(b, "tagline")?.trim().to_owned();
        }
        if b.get("tags").is_some() {
            app.tags = strings(b, "tags")?;
        }
        if let Some(links) = b.get("links") {
            app.links = moved_links::keep_all(&app.links, links.clone());
        }
        if let Some(carousel) = b.get("carousel") {
            if !carousel.is_array() {
                return Err(ApiError::bad("carousel must be an array."));
            }
            let kept = moved_links::keep_all(&json!(app.carousel), carousel.clone());
            app.carousel = kept.as_array().cloned().unwrap_or_default();
        }
        if let Some(step) = b.get("setup_step") {
            app.setup_step =
                step.as_u64()
                    .filter(|n| (1..=7).contains(n))
                    .ok_or_else(|| ApiError::bad("setup_step must be 1–7."))? as u8;
        }
        validate_details(app)?;
        // Keep an audit of changed fields without copying uploaded documents into
        // every historical event (the current files live in the catalog).
        let mut audit = b.clone();
        if let Some(obj) = audit.as_object_mut() {
            if obj.contains_key("interface_use_cases") {
                obj.insert("interface_use_cases".into(), json!("updated"));
            }
            if obj.contains_key("interface_license") {
                obj.insert("interface_license".into(), json!("updated"));
            }
        }
        app.event(actor, "app.details_changed", audit);
        outbox.push(("accounts.sync".into(), json!({"app_id":app.app_id})));
        return Ok(app.view(who));
    }
    match p.get(2).copied().unwrap_or("") {
        "access" if m.method == "PUT" => {
            admin(app, who)?;
            let visibility = str_field(b, "visibility")?;
            if !["public", "private"].contains(&visibility) {
                return Err(ApiError::bad("visibility must be public or private."));
            }
            let domains = if b.get("domains").is_some() {
                strings(b, "domains")?
            } else {
                vec![]
            };
            if domains.len() > 100
                || domains.iter().any(|d| {
                    d.len() > 253
                        || !d.contains('.')
                        || d.contains(['@', '/', ':', ' '])
                        || d.split('.').any(|s| {
                            s.is_empty()
                                || s.starts_with('-')
                                || s.ends_with('-')
                                || !s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
                        })
                })
            {
                return Err(ApiError::bad(
                    "domains must contain at most 100 valid email domains without @ or wildcards.",
                ));
            }
            let ids = if b.get("account_ids").is_some() {
                strings(b, "account_ids")?
            } else {
                vec![]
            };
            if ids.len() != m.prepared.identities.len() {
                return Err(ApiError::bad(
                    "Every shared account must resolve through Silicon Accounts.",
                ));
            }
            app.visibility = visibility.into();
            app.domains = domains.into_iter().map(|d| d.to_lowercase()).collect();
            app.account_ids = m.prepared.identities.iter().map(|i| i.id.clone()).collect();
            app.access_uuids = m
                .prepared
                .identities
                .iter()
                .map(|i| i.uuid.clone())
                .collect();
            app.event(actor, "app.access_changed", b.clone());
            Ok(app.view(who))
        }
        "mcp" if m.method == "PUT" => {
            if matches!(app.app_id.as_str(), "silicon-mcp" | "silicon-apps") {
                return Err(ApiError::bad(
                    "The installer and its runtime require native packages.",
                ));
            }
            if !b
                .as_object()
                .is_some_and(|o| o.len() == 1 && o.contains_key("endpoint"))
            {
                return Err(ApiError::bad("Supply endpoint, or null to disconnect it."));
            }
            let next: Option<silicon_apps_package::McpEndpoint> =
                serde_json::from_value(b["endpoint"].clone()).map_err(|_| {
                    ApiError::bad("An MCP endpoint accepts only url and optional oauth.")
                })?;
            if let Some(endpoint) = &next {
                endpoint
                    .validate()
                    .map_err(|e| ApiError::bad(e.to_string()))?;
            }
            if app.mcp.as_ref().map(|m| &m.endpoint) != next.as_ref() {
                if next.is_none() && app.published && app.latest("production").is_none() {
                    return Err(ApiError::conflict(
                        "Publish a production CLI before removing the only install option.",
                    ));
                }
                app.mcp = next.map(|endpoint| silicon_apps_package::McpListing {
                    id: new_id(),
                    endpoint,
                });
                app.event(
                    actor,
                    "app.mcp_changed",
                    json!({"connected":app.mcp.is_some()}),
                );
                if app.published {
                    app.friendliness.level = None;
                    crate::friendliness::request(app, actor, "endpoint_changed", outbox)?;
                }
            }
            Ok(app.view(who))
        }
        "friendliness" if m.method == "POST" => {
            if !b.as_object().is_some_and(|o| o.is_empty()) {
                return Err(ApiError::bad(
                    "Send an empty object to request review. Only reviewers assign levels.",
                ));
            }
            crate::friendliness::request(app, actor, "manual", outbox)
        }
        "publish" if m.method == "POST" => {
            let readiness = app.readiness();
            if readiness["ready"] != true {
                let mut e = ApiError::bad("Complete the required publishing steps first.");
                e.details = readiness;
                return Err(e);
            }
            let first = !app.published;
            app.published = true;
            app.setup_step = 7;
            app.event(actor, "app.published", json!({}));
            if first {
                crate::friendliness::request(app, actor, "published", outbox)?;
            }
            Ok(app.view(who))
        }
        "secret" if p.get(3) == Some(&"rotate") && m.method == "POST" => {
            let secret = m.prepared.secret.as_ref().ok_or_else(|| {
                ApiError::unavailable("Accounts secret rotation did not complete.")
            })?;
            app.secret_hash = hash(secret.as_bytes());
            app.event(actor, "app.secret_rotated", json!({}));
            Ok(json!({"app_secret":secret}))
        }
        "admin" if m.method == "POST" => {
            admin(app, who)?;
            if app.organization_id.is_some() {
                return Err(ApiError::bad(
                    "Organization ownership is permanent. Change resource permissions instead of transferring personal adminship.",
                ));
            }
            let uuid = str_field(b, "uuid")?;
            if !app.authors.iter().any(|a| a.uuid == uuid) {
                return Err(ApiError::bad(
                    "New admin must already be an accepted author.",
                ));
            }
            app.admin_uuid = uuid.into();
            app.event(actor, "author.admin_transferred", b.clone());
            Ok(json!({"status":"transferred"}))
        }
        "organization-authors" if p.len() == 4 && m.method == "DELETE" => {
            admin(app, who)?;
            let Some(index) = app.author_organizations.iter().position(|org| org == p[3]) else {
                return Ok(json!({"removed":false}));
            };
            let org = app.author_organizations.remove(index);
            app.event(actor, "author.removed", json!({"organization_id":org}));
            Ok(json!({"removed":true}))
        }
        "authors" if p.len() == 4 => {
            if p[3] == "leave" && m.method == "POST" {
                if !app.authors.iter().any(|a| a.uuid == actor) {
                    return Err(ApiError::forbidden());
                }
                if app.organization_id.is_none() && app.authors.len() == 1 {
                    return Err(ApiError::conflict(
                        "The last author cannot leave. Invite another author and wait for acceptance first.",
                    ));
                }
                app.authors.retain(|a| a.uuid != actor);
                app.organization_access.grants.retain(|g| {
                    g.subject != Some(silicon_publishing_policy::Subject::Account(actor.into()))
                });
                if app.organization_id.is_none() && app.admin_uuid == actor {
                    app.admin_uuid = app
                        .authors
                        .iter()
                        .min_by_key(|a| &a.joined_at)
                        .unwrap()
                        .uuid
                        .clone();
                }
                app.event(actor, "author.left", json!({"uuid":actor}));
                outbox.push(("accounts.sync".into(), json!({"app_id":app.app_id})));
                Ok(json!({"status":"left"}))
            } else if m.method == "DELETE" {
                admin(app, who)?;
                if p[3] == actor {
                    return Err(ApiError::bad("Use authors/leave to leave an app."));
                }
                if !app.authors.iter().any(|a| a.uuid == p[3]) {
                    return Err(ApiError::missing());
                }
                app.authors.retain(|a| a.uuid != p[3]);
                app.organization_access.grants.retain(|g| {
                    g.subject != Some(silicon_publishing_policy::Subject::Account(p[3].into()))
                });
                app.event(actor, "author.removed", json!({"uuid":p[3]}));
                outbox.push(("accounts.sync".into(), json!({"app_id":app.app_id})));
                Ok(json!({"status":"removed"}))
            } else {
                Err(ApiError::missing())
            }
        }
        "invites" => {
            if p.len() == 3 && m.method == "POST" {
                let to = str_field(b, "to")?.trim();
                let resolved = m.prepared.identities.first();
                if let Some(org) = to.strip_prefix("org:") {
                    if m.prepared.resolved_organization.as_deref() != Some(org) {
                        return Err(ApiError::bad("Choose an existing organization ID."));
                    }
                    if app.organization_id.as_deref() == Some(org)
                        || app.author_organizations.iter().any(|id| id == org)
                    {
                        return Err(ApiError::conflict(
                            "This organization already owns or authors this app.",
                        ));
                    }
                } else if !to.contains('@') && resolved.is_none() {
                    return Err(ApiError::bad("Invitee must resolve to a c:id or si:id."));
                }
                if to.len() > 254 || to.is_empty() || to.contains('@') && !valid_email(to) {
                    return Err(ApiError::bad("Invite destination is invalid."));
                }
                if resolved.is_some_and(|i| app.authors.iter().any(|a| a.uuid == i.uuid)) {
                    return Err(ApiError::conflict("This account is already an author."));
                }
                if c.invites.iter().any(|i| {
                    i.app_id == app.app_id
                        && i.status == "pending"
                        && (i.to.eq_ignore_ascii_case(to)
                            || resolved.is_some_and(|account| {
                                i.account_uuid.as_ref() == Some(&account.uuid)
                            }))
                }) {
                    return Err(ApiError::conflict(
                        "A pending invitation already exists for this account.",
                    ));
                }
                let invite = Invite {
                    id: new_id(),
                    app_id: app.app_id.clone(),
                    to: to.into(),
                    account_uuid: resolved.map(|i| i.uuid.clone()),
                    status: "pending".into(),
                    created_at: now(),
                };
                c.invites.push(invite.clone());
                app.event(actor, "author.invited", json!(invite));
                if to.contains('@') || to.starts_with("c:") {
                    outbox.push(("mail.invite".into(), json!(invite)));
                }
                Ok(json!(invite))
            } else if p.len() == 4 && m.method == "DELETE" {
                let i = c
                    .invites
                    .iter_mut()
                    .find(|i| i.id == p[3] && i.app_id == app.app_id)
                    .ok_or_else(ApiError::missing)?;
                if i.status != "pending" {
                    return Err(ApiError::conflict("This invitation is no longer pending."));
                }
                i.status = "cancelled".into();
                app.event(actor, "author.invite_cancelled", json!({"invite_id":i.id}));
                Ok(json!({"status":"cancelled"}))
            } else {
                Err(ApiError::missing())
            }
        }
        "packages" if p.len() == 4 && m.method == "POST" => {
            let package = m
                .prepared
                .package
                .clone()
                .ok_or_else(|| ApiError::bad("No validated package was supplied."))?;
            app.packages.push(package.clone());
            app.event(actor, "package.accepted", json!(package));
            Ok(json!(package))
        }
        "releases" if m.method == "POST" && p.len() == 5 && p[4] == "withdraw" => {
            let w = need(who)?;
            let reason = str_field(b, "reason")
                .map_err(|_| ApiError::bad("reason is required: say why the release is withdrawn, for example what breaks."))?
                .trim();
            if reason.is_empty() || reason.chars().count() > 500 {
                return Err(ApiError::bad("reason must contain 1 to 500 characters."));
            }
            let index = app
                .releases
                .iter()
                .position(|r| r.id == p[3])
                .ok_or_else(ApiError::missing)?;
            if let Some(w) = &app.releases[index].withdrawn {
                let mut error = ApiError::new(
                    axum::http::StatusCode::CONFLICT,
                    "release_withdrawn",
                    format!("This release was already withdrawn at {}.", w.at),
                    "Nothing to do. Publish a new release to replace it.",
                );
                error.details = json!({"reason":w.reason,"withdrawn_at":w.at});
                return Err(error);
            }
            app.releases[index].withdrawn = Some(Withdrawal {
                at: now(),
                by_uuid: w.uuid.clone(),
                by_id: w.id.clone(),
                reason: reason.into(),
            });
            let release = app.releases[index].clone();
            let replacement = app
                .latest(&release.channel)
                .map(|r| json!({"release_id":r.id,"version":r.version}));
            app.event(
                actor,
                "release.withdrawn",
                json!({"release_id":release.id,"version":release.version,"channel":release.channel,"reason":reason,"replacement":replacement}),
            );
            let mut view = json!(release);
            view["replacement"] = replacement.unwrap_or(Value::Null);
            Ok(view)
        }
        "releases" if m.method == "POST" => {
            let version = str_field(b, "version")?;
            if version_tuple(version).is_none() {
                return Err(ApiError::bad(
                    "version must be x.y.z without prefixes, prerelease identifiers or leading zeros.",
                ));
            }
            let (channel, package_ids, notes, unsupported, promoted_from) = if p.len() == 5
                && p[4] == "promote"
            {
                let dev = app
                    .releases
                    .iter()
                    .find(|r| r.id == p[3] && r.channel == "development")
                    .ok_or_else(ApiError::missing)?;
                if let Some(w) = &dev.withdrawn {
                    let mut error = ApiError::new(
                        axum::http::StatusCode::CONFLICT,
                        "release_withdrawn",
                        "A withdrawn release cannot be promoted.",
                        "Create a new development release with fixed packages and promote that one.",
                    );
                    error.details = json!({"reason":w.reason,"withdrawn_at":w.at});
                    return Err(error);
                }
                (
                    "production",
                    dev.package_ids.clone(),
                    dev.notes.clone(),
                    dev.unsupported_targets.clone(),
                    Some(dev.id.clone()),
                )
            } else if p.len() == 3 {
                (
                    "development",
                    strings(b, "package_ids")?,
                    b["notes"].as_str().unwrap_or_default().into(),
                    unsupported_targets(b)?,
                    None,
                )
            } else {
                return Err(ApiError::missing());
            };
            if app
                .releases
                .iter()
                .any(|r| r.channel == channel && r.version == version)
            {
                return Err(ApiError::conflict(format!(
                    "{channel} version {version} already exists."
                )));
            }
            let mut targets = std::collections::BTreeSet::new();
            for id in &package_ids {
                let pkg = app.packages.iter().find(|p| &p.id == id).ok_or_else(|| {
                    ApiError::bad(
                        "Every package_id must belong to this app and have passed validation.",
                    )
                })?;
                if !targets.insert(&pkg.target) {
                    return Err(ApiError::bad(
                        "A release can contain only one package for each target.",
                    ));
                }
            }
            if let Some(target) = unsupported.keys().find(|t| targets.contains(t)) {
                return Err(ApiError::bad(format!(
                    "The release includes a package for {target}, so it cannot also give a reason for leaving {target} out."
                )));
            }
            let missing =
                uncovered_targets(targets.iter().map(|target| target.as_str()), &unsupported);
            if !missing.is_empty() {
                let mut error = ApiError::new(
                    axum::http::StatusCode::BAD_REQUEST,
                    "required_targets_missing",
                    format!(
                        "Release is missing required targets: {}.",
                        missing.join(", ")
                    ),
                    format!(
                        "Include validated packages for linux-x86_64, windows-x86_64 and macos-aarch64. To leave one out, give unsupported_targets a public reason of {} to {} characters for it.",
                        UNSUPPORTED_REASON_CHARS.start(),
                        UNSUPPORTED_REASON_CHARS.end()
                    ),
                );
                error.details = json!({"required_targets":REQUIRED_RELEASE_TARGETS,"missing_targets":missing,"reason_chars":{"min":UNSUPPORTED_REASON_CHARS.start(),"max":UNSUPPORTED_REASON_CHARS.end()}});
                return Err(error);
            }
            if package_ids.is_empty() {
                return Err(ApiError::bad("A release needs at least one package."));
            }
            let release = Release {
                id: new_id(),
                app_id: app.app_id.clone(),
                channel: channel.into(),
                version: version.into(),
                package_ids,
                notes,
                created_at: now(),
                promoted_from,
                unsupported_targets: unsupported,
                signatures: BTreeMap::new(),
                signed_by_author: false,
                withdrawn: None,
            };
            app.releases.push(release.clone());
            app.event(
                actor,
                if channel == "production" {
                    "release.promoted"
                } else {
                    "release.created"
                },
                json!(release),
            );
            Ok(json!(release))
        }
        "webhook" => {
            let result = m.prepared.webhook.clone().ok_or_else(|| {
                ApiError::unavailable("Accounts webhook configuration did not complete.")
            })?;
            app.event(
                actor,
                "accounts.webhook_changed",
                json!({"events":b.get("events"),"url":b.get("url"),"rotated":p.len()==4}),
            );
            Ok(result)
        }
        _ => Err(ApiError::missing()),
    }
}
fn valid_email(value: &str) -> bool {
    let Some((local, domain)) = value.split_once('@') else {
        return false;
    };
    !local.is_empty()
        && local.len() <= 64
        && !local.chars().any(char::is_whitespace)
        && domain.contains('.')
        && !domain.contains('@')
        && domain.split('.').all(|label| {
            !label.is_empty()
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
}
pub(crate) fn mutation_route_exists(method: &str, p: &[&str]) -> bool {
    matches!(
        (method, p),
        ("POST", ["apps" | "platforms" | "reports"])
            | ("PUT", ["friendliness", _])
            | ("PUT", ["apps", _, "mcp"])
            | ("POST", ["apps", _, "friendliness"])
            | ("DELETE", ["apps", _])
            | ("POST", ["apps", _, "restore"])
            | ("PATCH", ["apps", _])
            | ("POST", ["invites", _, "accept" | "decline"])
            | (
                "PUT",
                [
                    "apps",
                    _,
                    "access" | "webhook" | "review" | "storage-schema" | "organization-access"
                ]
            )
            | ("DELETE", ["apps", _, "review"])
            | (
                "POST",
                [
                    "apps",
                    _,
                    "publish" | "admin" | "invites" | "releases" | "media" | "installs",
                ],
            )
            | ("POST", ["apps", _, "secret" | "webhook", "rotate"])
            | ("POST", ["apps", _, "authors", "leave"])
            | (
                "DELETE",
                ["apps", _, "authors" | "invites" | "organization-authors", _]
            )
            | ("POST", ["apps", _, "packages", _])
            | ("POST", ["apps", _, "releases", _, "promote" | "withdraw"])
    )
}
fn validate_url(value: &str) -> bool {
    value.is_empty()
        || url::Url::parse(value).is_ok_and(|u| {
            matches!(u.scheme(), "http" | "https")
                && u.host_str().is_some()
                && u.username().is_empty()
                && u.password().is_none()
        })
}
fn valid_media_path(value: &str) -> bool {
    let p: Vec<_> = value.split('/').collect();
    p.len() == 6
        && p[0].is_empty()
        && p[1] == "v1"
        && p[2] == "apps"
        && p[4] == "media"
        && !p[3].is_empty()
        && p[3].len() <= 30
        && p[3]
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
        && p[5].len() == 64
        && p[5].bytes().all(|b| b.is_ascii_hexdigit())
}
fn validate_image_url(value: &str) -> bool {
    validate_url(value)
        || valid_media_path(value)
        || value.len() <= 1024 * 1024
            && [
                "data:image/png;base64,",
                "data:image/jpeg;base64,",
                "data:image/gif;base64,",
                "data:image/webp;base64,",
                "data:image/svg+xml;base64,",
            ]
            .iter()
            .any(|prefix| {
                value.strip_prefix(prefix).is_some_and(|data| {
                    use base64::Engine;
                    base64::engine::general_purpose::STANDARD
                        .decode(data)
                        .is_ok()
                })
            })
}
fn validate_details(a: &App) -> Result<()> {
    if a.name.trim().is_empty() || a.name.chars().count() > 120 {
        return Err(ApiError::bad("name must contain 1–120 characters."));
    }
    if a.description.chars().count() > 600 {
        return Err(ApiError::bad("description is limited to 600 characters."));
    }
    if a.published && a.description.chars().count() < 200 {
        return Err(ApiError::bad(
            "Published apps need at least 200 description characters.",
        ));
    }
    if a.tagline.chars().count() > TAGLINE_MAX_CHARS {
        return Err(ApiError::bad(format!(
            "tagline is limited to {TAGLINE_MAX_CHARS} characters."
        )));
    }
    if a.tagline.chars().any(char::is_control) {
        return Err(ApiError::bad(
            "tagline must be one line of plain text without line breaks or tabs.",
        ));
    }
    if a.logo_alt.chars().count() > 10000 || a.banner_alt.chars().count() > 10000 {
        return Err(ApiError::bad(
            "Logo and banner alt text are limited to 10,000 characters.",
        ));
    }
    if a.tags.len() > 20
        || a.tags
            .iter()
            .any(|t| t.trim().is_empty() || t.chars().count() > 60)
    {
        return Err(ApiError::bad(
            "Use up to 20 non-empty tags of at most 60 characters.",
        ));
    }
    if !validate_image_url(&a.logo) || !validate_image_url(&a.banner) {
        return Err(ApiError::bad("logo and banner must be HTTP(S) URLs."));
    }
    if a.carousel.len() > 20 {
        return Err(ApiError::bad("Carousel is limited to 20 images or videos."));
    }
    for media in &a.carousel {
        if !validate_image_url(str_field(media, "url")?)
            || !matches!(media["kind"].as_str(), Some("image" | "video"))
            || media["alt"].as_str().unwrap_or_default().chars().count() > 10000
        {
            return Err(ApiError::bad(
                "Media requires a valid URL, image/video kind, and alt text of at most 10,000 characters.",
            ));
        }
    }
    let links = a
        .links
        .as_object()
        .ok_or_else(|| ApiError::bad("links must be an object."))?;
    for (k, v) in links {
        if k == "custom" {
            let custom = v
                .as_array()
                .ok_or_else(|| ApiError::bad("links.custom must be an array."))?;
            if custom.len() > 4 {
                return Err(ApiError::bad("At most four custom links are allowed."));
            }
            for l in custom {
                if str_field(l, "label")?.is_empty()
                    || !validate_url(str_field(l, "url")?)
                    || !validate_url(l["logo"].as_str().unwrap_or_default())
                {
                    return Err(ApiError::bad(
                        "Custom links require a label and HTTP(S) URL.",
                    ));
                }
            }
        } else if !["website", "developer_docs", "android", "ios"].contains(&k.as_str())
            || !v.as_str().is_some_and(validate_url)
        {
            return Err(ApiError::bad(
                "Links must be website, developer_docs, android, ios or custom HTTP(S) links.",
            ));
        }
    }
    Ok(())
}
fn runtime_targets(c: &Catalog) -> Vec<String> {
    c.apps
        .get("silicon-mcp")
        .filter(|app| {
            app.published
                && app.deleted_at.is_none()
                && app.visibility == "public"
                && app.latest("production").is_some()
        })
        .map(App::targets)
        .unwrap_or_default()
}

fn navigation_score(score: u32) -> u32 {
    if score >= 800 { score } else { 0 }
}

fn search_score(a: &App, q: &str) -> Option<u32> {
    if q.is_empty() {
        return Some(0);
    }
    let id = a.app_id.to_lowercase();
    let name = a.name.to_lowercase();
    if id == q {
        return Some(1000);
    }
    if name == q {
        return Some(950);
    }
    if id.starts_with(q) || name.starts_with(q) {
        return Some(800);
    }
    if id.contains(q) || name.contains(q) {
        return Some(700);
    }
    if a.tags.iter().any(|t| t.eq_ignore_ascii_case(q)) {
        return Some(600);
    }
    if a.tagline.to_lowercase().contains(q)
        || a.description.to_lowercase().contains(q)
        || a.tags.iter().any(|t| t.to_lowercase().contains(q))
    {
        return Some(400);
    }
    if q.chars().count() >= 3 {
        let threshold = if q.chars().count() > 6 { 2 } else { 1 };
        if edit_distance(&id, q) <= threshold
            || edit_distance(&name, q) <= threshold
            || id
                .split(['-', '_'])
                .chain(name.split_whitespace())
                .any(|word| edit_distance(word, q) <= threshold)
        {
            return Some(300);
        }
        if a.tags.iter().any(|tag| {
            let tag = tag.to_lowercase();
            edit_distance(&tag, q) <= threshold
                || tag
                    .split_whitespace()
                    .any(|word| edit_distance(word, q) <= threshold)
        }) {
            return Some(200);
        }
        if a.description
            .to_lowercase()
            .split(|c: char| !c.is_alphanumeric())
            .filter(|word| !word.is_empty())
            .any(|word| edit_distance(word, q) <= threshold)
        {
            return Some(100);
        }
    }
    None
}
fn edit_distance(a: &str, b: &str) -> usize {
    let b: Vec<_> = b.chars().collect();
    let mut prev: Vec<_> = (0..=b.len()).collect();
    for (i, ca) in a.chars().enumerate() {
        let mut row = vec![i + 1];
        for (j, cb) in b.iter().enumerate() {
            row.push(
                (row[j] + 1)
                    .min(prev[j + 1] + 1)
                    .min(prev[j] + usize::from(ca != *cb)),
            );
        }
        prev = row;
    }
    prev[b.len()]
}
pub(crate) fn validate_mutation(
    c: &mut Catalog,
    m: &Mutation<'_>,
    outbox: &mut Vec<(String, Value)>,
) -> Result<Value> {
    apply(c, m, outbox)
}
