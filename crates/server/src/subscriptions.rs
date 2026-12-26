//! Subscriptions to event feeds and their signed webhook deliveries.
//!
//! A signed-in Carbon or Silicon subscribes to one app it can see, or to its
//! own account feed, choosing event types and how events reach it: a webhook
//! signed with a per-subscription `whsec_` secret, or a stream it reads with
//! `GET /v1/events/stream?subscription=ID`. Deliveries follow the Silicon
//! Accounts webhook conventions: `v1=` HMAC-SHA256 signatures over
//! `"{timestamp}.{raw body}"`, retries for 72 hours and no redirects.

use crate::{
    Shared,
    error::{ApiError, Result},
    events::{self, Event, PUBLIC_TYPES, TypeFilter},
    model::*,
    store::Store,
};
use axum::{
    Json,
    body::Bytes,
    http::{HeaderMap, Method, StatusCode},
    response::{IntoResponse, Response},
};
use hmac::{Hmac, Mac};
use serde_json::{Value, json};
use sqlx::{AssertSqlSafe, Connection, PgConnection, Row, postgres::PgRow};
use std::{
    collections::BTreeMap,
    net::{IpAddr, SocketAddr},
    time::Duration,
};

/// Waits after each failed attempt; the last one repeats.
pub const RETRY_SECONDS: [u64; 7] = [10, 30, 60, 300, 900, 1800, 3600];
/// A delivery fails for good once this long has passed since its event.
pub const RETRY_WINDOW_HOURS: i64 = 72;
pub const DELIVERY_TIMEOUT_SECONDS: u64 = 10;
pub const MAX_SUBSCRIPTIONS: i64 = 50;
const WORKER_BATCH: usize = 16;
const CLAIM_MS: i64 = 60_000;

pub fn missing() -> ApiError {
    ApiError::new(
        StatusCode::NOT_FOUND,
        "subscription_not_found",
        "No subscription with this ID belongs to your account.",
        "List your subscriptions with GET /v1/subscriptions.",
    )
}
fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}
fn ms_to_rfc3339(ms: i64) -> String {
    chrono::DateTime::from_timestamp_millis(ms)
        .unwrap_or_default()
        .to_rfc3339()
}

#[derive(Clone, Debug)]
pub struct Subscription {
    pub id: String,
    pub owner_uuid: String,
    pub owner_id: String,
    pub owner_emails: Vec<String>,
    pub app_id: Option<String>,
    pub types: Vec<String>,
    pub channels: Vec<String>,
    pub delivery: String,
    pub url: Option<String>,
    pub secret: Option<String>,
    pub status: String,
    pub description: String,
    pub cursor: i64,
    pub created_at: String,
    pub updated_at: String,
    pub cancelled_at: Option<String>,
}
const COLUMNS: &str = "id,owner_uuid,owner_id,owner_emails,app_id,types,channels,delivery,url,secret,status,description,cursor,created_at,updated_at,cancelled_at";
fn from_row(r: &PgRow) -> sqlx::Result<Subscription> {
    let list = |i: usize| -> sqlx::Result<Vec<String>> {
        Ok(serde_json::from_str(r.try_get(i)?).unwrap_or_default())
    };
    Ok(Subscription {
        id: r.try_get(0)?,
        owner_uuid: r.try_get(1)?,
        owner_id: r.try_get(2)?,
        owner_emails: list(3)?,
        app_id: r.try_get(4)?,
        types: list(5)?,
        channels: list(6)?,
        delivery: r.try_get(7)?,
        url: r.try_get(8)?,
        secret: r.try_get(9)?,
        status: r.try_get(10)?,
        description: r.try_get(11)?,
        cursor: r.try_get(12)?,
        created_at: r.try_get(13)?,
        updated_at: r.try_get(14)?,
        cancelled_at: r.try_get(15)?,
    })
}
impl Subscription {
    pub fn owner(&self) -> Identity {
        Identity {
            publishing: Default::default(),
            publishing_error: None,
            app_audience: String::new(),
            uuid: self.owner_uuid.clone(),
            id: self.owner_id.clone(),
            display_name: String::new(),
            pfp_url: None,
            verified_emails: self.owner_emails.clone(),
        }
    }
    /// Whether this subscription receives an event. Access is checked when the
    /// event happens, so losing access to an app stops its deliveries.
    pub fn matches(&self, event: &Event, c: &Catalog) -> bool {
        self.matches_for(event, c, &self.owner())
    }
    pub fn matches_for(&self, event: &Event, c: &Catalog, owner: &Identity) -> bool {
        let visible = match &self.app_id {
            Some(app_id) => events::app_subscriber_can_see(event, app_id, &owner, c),
            None => events::account_can_see(event, &owner, c),
        };
        visible
            && TypeFilter(self.types.clone()).allows(&event.kind)
            && (self.channels.is_empty()
                || !event.kind.starts_with("release.")
                || event
                    .channel()
                    .is_some_and(|channel| self.channels.iter().any(|c| c == channel)))
    }
    pub fn candidate(&self, event: &Event, c: &Catalog) -> bool {
        if let Some(id) = &self.app_id {
            if event.app_id.as_ref() == Some(id)
                && c.apps.get(id).is_some_and(|a| {
                    a.organization_id.is_some() || !a.author_organizations.is_empty()
                })
            {
                return TypeFilter(self.types.clone()).allows(&event.kind)
                    && (self.channels.is_empty()
                        || !event.kind.starts_with("release.")
                        || event
                            .channel()
                            .is_some_and(|ch| self.channels.iter().any(|c| c == ch)));
            }
        }
        self.matches(event, c)
    }
    pub fn view(&self) -> Value {
        json!({
            "id":self.id,
            "app_id":self.app_id,
            "types":self.types,
            "channels":self.channels,
            "delivery":match self.delivery.as_str() {
                "webhook" => json!({"mode":"webhook","url":self.url}),
                _ => json!({"mode":"stream"}),
            },
            "stream_url":format!("/v1/events/stream?subscription={}",self.id),
            "status":self.status,
            "description":self.description,
            "cursor":self.cursor,
            "created_at":self.created_at,
            "updated_at":self.updated_at,
            "cancelled_at":self.cancelled_at,
        })
    }
}
pub async fn get(conn: &mut PgConnection, id: &str) -> Result<Option<Subscription>> {
    let row = sqlx::query(AssertSqlSafe(format!(
        "SELECT {COLUMNS} FROM subscriptions WHERE id=$1"
    )))
    .bind(id)
    .fetch_optional(conn)
    .await?;
    Ok(row.as_ref().map(from_row).transpose()?)
}
/// Webhook subscriptions that queue deliveries. Paused ones are included:
/// their deliveries are held and go out if they resume within the window.
pub async fn webhook_targets(conn: &mut PgConnection) -> Result<Vec<Subscription>> {
    let rows = sqlx::query(AssertSqlSafe(format!(
        "SELECT {COLUMNS} FROM subscriptions WHERE delivery='webhook' AND status IN ('active','paused')"
    )))
    .fetch_all(conn)
    .await?;
    Ok(rows.iter().map(from_row).collect::<sqlx::Result<_>>()?)
}
pub async fn queue_delivery(
    conn: &mut PgConnection,
    subscription_id: &str,
    seq: i64,
) -> Result<String> {
    if sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM event_identity_retirements WHERE event_seq=$1)",
    )
    .bind(seq)
    .fetch_one(&mut *conn)
    .await?
    {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "account_uuid_migrated",
            "This historical event contains a retired account identity.",
            "Refresh the current app catalog instead of replaying this event.",
        ));
    }
    let id = format!("dlv_{}", uuid::Uuid::new_v4().simple());
    let now = now_ms();
    sqlx::query("INSERT INTO subscription_deliveries(id,subscription_id,event_seq,status,attempts,next_attempt_ms,created_ms,created_at) VALUES($1,$2,$3,'pending',0,$4,$4,$5) ON CONFLICT (subscription_id,event_seq) DO NOTHING")
        .bind(&id)
        .bind(subscription_id)
        .bind(seq)
        .bind(now)
        .bind(ms_to_rfc3339(now))
        .execute(conn)
        .await?;
    Ok(id)
}
/// Record the last event a subscription's reader acknowledged.
pub async fn advance_cursor(s: &Shared, id: &str, seq: i64) {
    let _ = sqlx::query("UPDATE subscriptions SET cursor=$1 WHERE id=$2 AND cursor<$1")
        .bind(seq)
        .bind(id)
        .execute(&s.store.pool)
        .await;
}

fn new_secret() -> String {
    use base64::Engine;
    format!(
        "whsec_{}",
        base64::engine::general_purpose::STANDARD.encode(rand::random::<[u8; 32]>())
    )
}
/// `v1=` signature value for one attempt.
pub fn sign(secret: &str, timestamp: i64, body: &str) -> String {
    let mut mac = Hmac::<sha2::Sha256>::new_from_slice(secret.as_bytes())
        .expect("HMAC accepts keys of any length");
    mac.update(format!("{timestamp}.").as_bytes());
    mac.update(body.as_bytes());
    format!("v1={}", hex::encode(mac.finalize().into_bytes()))
}

/// Addresses deliveries may never reach outside local development.
fn public_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let o = v4.octets();
            !(v4.is_private()
                || v4.is_loopback()
                || v4.is_link_local()
                || v4.is_unspecified()
                || v4.is_broadcast()
                || v4.is_multicast()
                || v4.is_documentation()
                || o[0] == 0
                || o[0] == 100 && (64..128).contains(&o[1])
                || o[0] == 192 && o[1] == 0 && o[2] == 0
                || o[0] == 198 && (18..20).contains(&o[1])
                || o[0] >= 240)
        }
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return public_ip(IpAddr::V4(v4));
            }
            let first = v6.segments()[0];
            !(v6.is_loopback()
                || v6.is_unspecified()
                || v6.is_multicast()
                || first & 0xfe00 == 0xfc00
                || first & 0xffc0 == 0xfe80
                || first == 0x2001 && v6.segments()[1] == 0xdb8
                || first == 0x64 && v6.segments()[1] == 0xff9b)
        }
    }
}
fn local_host_name(host: &str) -> bool {
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    host == "localhost"
        || host.ends_with(".localhost")
        || host.ends_with(".internal")
        || host.ends_with(".local")
        || !host.contains('.')
}
/// Check a webhook URL when it is set. Production accepts only HTTPS URLs on
/// public host names or addresses; local development also accepts loopback HTTP.
pub fn check_url(raw: &str, local: bool) -> Result<String> {
    let bad = |message: &str| {
        let mut error = ApiError::new(
            StatusCode::BAD_REQUEST,
            "invalid_webhook_url",
            message,
            "Use an https:// URL on a public host, without credentials or a fragment.",
        );
        error.details = json!({"url":raw});
        error
    };
    if raw.len() > 2048 {
        return Err(bad("The webhook URL is limited to 2048 characters."));
    }
    let url = url::Url::parse(raw).map_err(|_| bad("The webhook URL is not a valid URL."))?;
    if !url.username().is_empty() || url.password().is_some() || url.fragment().is_some() {
        return Err(bad(
            "The webhook URL cannot contain credentials or a fragment.",
        ));
    }
    let Some(host) = url.host() else {
        return Err(bad("The webhook URL needs a host."));
    };
    if local {
        if !matches!(url.scheme(), "http" | "https") {
            return Err(bad("The webhook URL must use HTTP or HTTPS."));
        }
        return Ok(url.to_string());
    }
    if url.scheme() != "https" {
        return Err(bad("Webhook deliveries go only to https:// URLs."));
    }
    let public = match host {
        url::Host::Domain(name) => !local_host_name(name),
        url::Host::Ipv4(ip) => public_ip(IpAddr::V4(ip)),
        url::Host::Ipv6(ip) => public_ip(IpAddr::V6(ip)),
    };
    if !public {
        return Err(bad(
            "Webhook deliveries never go to local host names or private, loopback or reserved addresses.",
        ));
    }
    Ok(url.to_string())
}

fn body_object(raw: &Bytes) -> Result<serde_json::Map<String, Value>> {
    if raw.is_empty() {
        return Ok(Default::default());
    }
    match serde_json::from_slice::<Value>(raw)
        .map_err(|e| ApiError::bad(format!("Request JSON is invalid: {e}")))?
    {
        Value::Object(map) => Ok(map),
        _ => Err(ApiError::bad("Expected a JSON object.")),
    }
}
fn string_list(v: &Value, field: &str) -> Result<Vec<String>> {
    v.as_array()
        .ok_or_else(|| ApiError::bad(format!("`{field}` must be an array of strings.")))?
        .iter()
        .map(|item| {
            item.as_str()
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
                .ok_or_else(|| ApiError::bad(format!("`{field}` must contain non-empty strings.")))
        })
        .collect()
}
fn channels(v: &Value) -> Result<Vec<String>> {
    let mut list = string_list(v, "channels")?;
    if list
        .iter()
        .any(|c| !["production", "development"].contains(&c.as_str()))
    {
        return Err(ApiError::bad(
            "channels may contain production and development.",
        ));
    }
    list.sort();
    list.dedup();
    Ok(list)
}
/// Types a subscriber can receive from one app, checked when it subscribes.
fn check_types(types: &[String], author: bool) -> Result<()> {
    TypeFilter::from_list(types.to_vec())?;
    if author {
        return Ok(());
    }
    let hidden: Vec<_> = types
        .iter()
        .filter(|pattern| {
            !PUBLIC_TYPES
                .iter()
                .any(|kind| events::pattern_matches(pattern, kind))
        })
        .cloned()
        .collect();
    if !hidden.is_empty() {
        let mut error = ApiError::new(
            StatusCode::FORBIDDEN,
            "event_type_not_visible",
            format!(
                "Only the app's authors can subscribe to {}.",
                hidden.join(", ")
            ),
            "Subscribe to app.published, release.created, release.promoted or release.withdrawn, or ask an author to invite you.",
        );
        error.details = json!({"not_visible":hidden,"visible":PUBLIC_TYPES});
        return Err(error);
    }
    Ok(())
}

struct Delivery {
    mode: String,
    url: Option<String>,
}
fn delivery(v: &Value, local: bool) -> Result<Delivery> {
    let mode = v["mode"]
        .as_str()
        .ok_or_else(|| ApiError::bad("delivery.mode must be webhook or stream."))?;
    match mode {
        "webhook" => {
            let url = v["url"]
                .as_str()
                .ok_or_else(|| ApiError::bad("delivery.url is required for webhook delivery."))?;
            Ok(Delivery {
                mode: mode.into(),
                url: Some(check_url(url, local)?),
            })
        }
        "stream" => {
            if v.get("url").is_some_and(|u| !u.is_null()) {
                return Err(ApiError::bad("Stream delivery takes no url."));
            }
            Ok(Delivery {
                mode: mode.into(),
                url: None,
            })
        }
        _ => Err(ApiError::bad("delivery.mode must be webhook or stream.")),
    }
}
fn description(v: &Value) -> Result<String> {
    let text = v
        .as_str()
        .ok_or_else(|| ApiError::bad("description must be a string."))?
        .trim()
        .to_owned();
    if text.chars().count() > 200 {
        return Err(ApiError::bad("description is limited to 200 characters."));
    }
    Ok(text)
}

async fn refresh_owner(conn: &mut PgConnection, who: &Identity) -> Result<()> {
    sqlx::query("UPDATE subscriptions SET owner_id=$1,owner_emails=$2 WHERE owner_uuid=$3 AND status!='cancelled' AND (owner_id!=$1 OR owner_emails!=$2)")
        .bind(&who.id)
        .bind(json!(who.verified_emails).to_string())
        .bind(&who.uuid)
        .execute(conn)
        .await?;
    Ok(())
}
async fn owned(conn: &mut PgConnection, id: &str, who: &Identity) -> Result<Subscription> {
    get(conn, id)
        .await?
        .filter(|sub| sub.owner_uuid == who.uuid)
        .ok_or_else(missing)
}
async fn view(conn: &mut PgConnection, id: &str) -> Result<Value> {
    Ok(get(conn, id).await?.ok_or_else(missing)?.view())
}
async fn delivery_counts(conn: &mut PgConnection, id: &str) -> Result<Value> {
    let mut counts = json!({"pending":0,"delivered":0,"failed":0});
    let rows: Vec<(String, i64)> = sqlx::query_as(
        "SELECT status,COUNT(*) FROM subscription_deliveries WHERE subscription_id=$1 GROUP BY status",
    )
    .bind(id)
    .fetch_all(conn)
    .await?;
    for (status, count) in rows {
        counts[status] = json!(count);
    }
    Ok(counts)
}

/// `/v1/subscriptions` routes. The route table has already matched the path.
pub async fn handle(
    s: &Shared,
    method: &Method,
    p: &[&str],
    q: &BTreeMap<String, String>,
    headers: &HeaderMap,
    raw: &Bytes,
    who: Option<&Identity>,
) -> Result<Response> {
    let who = who.ok_or_else(ApiError::auth)?;
    if *method != Method::GET {
        refresh_owner(&mut *s.store.db().await?, who).await?;
    } else {
        let mut db = s.store.db().await?;
        let conn: &mut PgConnection = &mut db;
        refresh_owner(conn, who).await?;
        return Ok(Json(match p {
            ["subscriptions"] => {
                let status = q.get("status").map(String::as_str).unwrap_or("");
                let statuses: &[&str] = match status {
                    "" => &["active", "paused"],
                    "active" => &["active"],
                    "paused" => &["paused"],
                    "cancelled" => &["cancelled"],
                    "all" => &["active", "paused", "cancelled"],
                    _ => {
                        return Err(ApiError::bad(
                            "status must be active, paused, cancelled or all.",
                        ));
                    }
                };
                let rows = sqlx::query(AssertSqlSafe(format!(
                    "SELECT {COLUMNS} FROM subscriptions WHERE owner_uuid=$1 ORDER BY created_at COLLATE \"C\",id COLLATE \"C\""
                )))
                .bind(&who.uuid)
                .fetch_all(conn)
                .await?;
                let items: Vec<Value> = rows
                    .iter()
                    .map(from_row)
                    .collect::<sqlx::Result<Vec<_>>>()?
                    .into_iter()
                    .filter(|sub| statuses.contains(&sub.status.as_str()))
                    .map(|sub| sub.view())
                    .collect();
                json!({"items":items})
            }
            ["subscriptions", id] => {
                let sub = owned(conn, id, who).await?;
                let mut view = sub.view();
                view["deliveries"] = delivery_counts(conn, id).await?;
                view
            }
            ["subscriptions", id, "deliveries"] => {
                owned(conn, id, who).await?;
                let status = q.get("status").map(String::as_str).unwrap_or("");
                if !["", "pending", "delivered", "failed"].contains(&status) {
                    return Err(ApiError::bad(
                        "status must be pending, delivered or failed.",
                    ));
                }
                let limit = match q.get("limit").filter(|v| !v.is_empty()) {
                    None => 50,
                    Some(v) => v
                        .parse::<i64>()
                        .ok()
                        .filter(|n| (1..=100).contains(n))
                        .ok_or_else(|| ApiError::bad("limit must be an integer from 1 to 100."))?,
                };
                let rows = sqlx::query(
                    "SELECT d.id,e.id,e.type,d.event_seq,d.status,d.attempts,d.next_attempt_ms,d.created_at,d.delivered_at,d.last_attempt_at,d.last_status,d.last_error FROM subscription_deliveries d JOIN events e ON e.seq=d.event_seq WHERE d.subscription_id=$1 AND ($2='' OR d.status=$2) ORDER BY d.created_ms DESC,d.event_seq DESC LIMIT $3",
                )
                .bind(id)
                .bind(status)
                .bind(limit)
                .fetch_all(conn)
                .await?;
                let items: Vec<Value> = rows
                    .iter()
                    .map(|r| {
                        let status: String = r.try_get(4)?;
                        let next: i64 = r.try_get(6)?;
                        Ok(json!({
                            "id":r.try_get::<String,_>(0)?,
                            "event_id":r.try_get::<String,_>(1)?,
                            "event_type":r.try_get::<String,_>(2)?,
                            "event_seq":r.try_get::<i64,_>(3)?,
                            "status":status,
                            "attempts":r.try_get::<i64,_>(5)?,
                            "next_attempt_at":(status=="pending").then(||ms_to_rfc3339(next)),
                            "created_at":r.try_get::<String,_>(7)?,
                            "delivered_at":r.try_get::<Option<String>,_>(8)?,
                            "last_attempt_at":r.try_get::<Option<String>,_>(9)?,
                            "last_status":r.try_get::<Option<i64>,_>(10)?,
                            "last_error":r.try_get::<Option<String>,_>(11)?,
                        }))
                    })
                    .collect::<sqlx::Result<_>>()?;
                json!({"items":items})
            }
            _ => return Err(ApiError::missing()),
        })
        .into_response());
    }

    crate::auth::check_csrf(s, headers)?;
    let key = crate::idempotency_key(headers)?;
    let mut gate = s.store.gate().await?;
    let fingerprint = format!(
        "{}:{}:{}",
        method.as_str(),
        p.join("/"),
        crate::store::hash(raw)
    );
    let created_status = if p == ["subscriptions"] {
        StatusCode::CREATED
    } else {
        StatusCode::OK
    };
    Store::expire_secret_replays(&mut gate).await?;
    if let Some(prior) = Store::replay(&mut gate, &who.uuid, key, &fingerprint).await? {
        return Ok((
            created_status,
            [("Idempotent-Replayed", "true")],
            Json(prior),
        )
            .into_response());
    }
    let body = body_object(raw)?;
    let local = s.config.local_development();
    let catalog = s.store.load_on(&mut gate).await?.catalog;
    let mut tx = gate.begin().await?;
    let now = now();
    let (response, notify) = match (method.as_str(), p) {
        ("POST", ["subscriptions"]) => {
            for field in body.keys() {
                if !["app_id", "types", "channels", "delivery", "description"]
                    .contains(&field.as_str())
                {
                    return Err(ApiError::bad(format!(
                        "Field `{field}` is not part of a subscription."
                    )));
                }
            }
            let count: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM subscriptions WHERE owner_uuid=$1 AND status!='cancelled'",
            )
            .bind(&who.uuid)
            .fetch_one(&mut *tx)
            .await?;
            if count >= MAX_SUBSCRIPTIONS {
                let mut error = ApiError::new(
                    StatusCode::CONFLICT,
                    "subscription_limit_reached",
                    format!(
                        "An account can have {MAX_SUBSCRIPTIONS} active or paused subscriptions."
                    ),
                    "Cancel a subscription you no longer need, then retry with a new idempotency key.",
                );
                error.details = json!({"limit":MAX_SUBSCRIPTIONS});
                return Err(error);
            }
            let app_id = match body.get("app_id") {
                None | Some(Value::Null) => None,
                Some(Value::String(id)) => Some(id.clone()),
                Some(_) => return Err(ApiError::bad("app_id must be a string or null.")),
            };
            let author = match &app_id {
                Some(id) => {
                    let app = catalog.apps.get(id).ok_or_else(ApiError::missing)?;
                    if !app.visible(Some(who)) {
                        return Err(ApiError::missing());
                    }
                    app.is_author(Some(who))
                }
                None => true,
            };
            let types = match body.get("types") {
                None | Some(Value::Null) => {
                    if author {
                        vec!["*".to_owned()]
                    } else {
                        PUBLIC_TYPES.iter().map(|t| t.to_string()).collect()
                    }
                }
                Some(v) => string_list(v, "types")?,
            };
            if types.is_empty() {
                return Err(ApiError::bad("types needs at least one event type."));
            }
            check_types(&types, author)?;
            let channels = match body.get("channels") {
                None | Some(Value::Null) => vec![],
                Some(v) => channels(v)?,
            };
            let target = delivery(
                body.get("delivery").ok_or_else(|| {
                    ApiError::bad("delivery is required: {\"mode\":\"webhook\",\"url\":\"https://...\"} or {\"mode\":\"stream\"}.")
                })?,
                local,
            )?;
            let description = match body.get("description") {
                None | Some(Value::Null) => String::new(),
                Some(v) => description(v)?,
            };
            let secret = (target.mode == "webhook").then(new_secret);
            let id = format!("sub_{}", uuid::Uuid::new_v4().simple());
            let cursor = events::head(&mut tx).await?;
            sqlx::query(AssertSqlSafe(format!("INSERT INTO subscriptions({COLUMNS}) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,'active',$11,$12,$13,$13,NULL)")))
                .bind(&id)
                .bind(&who.uuid)
                .bind(&who.id)
                .bind(json!(who.verified_emails).to_string())
                .bind(app_id)
                .bind(json!(types).to_string())
                .bind(json!(channels).to_string())
                .bind(target.mode)
                .bind(target.url)
                .bind(&secret)
                .bind(description)
                .bind(cursor)
                .bind(&now)
                .execute(&mut *tx)
                .await?;
            let mut response = json!({"subscription":view(&mut tx, &id).await?});
            if let Some(secret) = secret {
                response["secret"] = json!(secret);
            }
            (response, false)
        }
        ("PATCH", ["subscriptions", id]) => {
            let sub = owned(&mut tx, id, who).await?;
            if sub.status == "cancelled" {
                return Err(ApiError::new(
                    StatusCode::CONFLICT,
                    "subscription_cancelled",
                    "A cancelled subscription cannot change.",
                    "Create a new subscription.",
                ));
            }
            for field in body.keys() {
                if !["types", "channels", "delivery", "description", "status"]
                    .contains(&field.as_str())
                {
                    return Err(ApiError::bad(format!(
                        "Field `{field}` cannot be changed. Cancel and create a new subscription to follow another app."
                    )));
                }
            }
            let author = match &sub.app_id {
                Some(app_id) => {
                    let app = catalog.apps.get(app_id).ok_or_else(ApiError::missing)?;
                    if !app.visible(Some(who)) {
                        return Err(ApiError::missing());
                    }
                    app.is_author(Some(who))
                }
                None => true,
            };
            let types = match body.get("types") {
                Some(v) => {
                    let types = string_list(v, "types")?;
                    if types.is_empty() {
                        return Err(ApiError::bad("types needs at least one event type."));
                    }
                    check_types(&types, author)?;
                    types
                }
                None => sub.types.clone(),
            };
            let channels = match body.get("channels") {
                Some(Value::Null) => vec![],
                Some(v) => channels(v)?,
                None => sub.channels.clone(),
            };
            let status = match body.get("status") {
                None => sub.status.clone(),
                Some(v) => match v.as_str() {
                    Some("active" | "paused") => v.as_str().unwrap().to_owned(),
                    _ => {
                        return Err(ApiError::bad(
                            "status must be active or paused. DELETE the subscription to cancel it.",
                        ));
                    }
                },
            };
            let description = match body.get("description") {
                Some(v) => description(v)?,
                None => sub.description.clone(),
            };
            let (mode, url, mut secret, new_secret_value) = match body.get("delivery") {
                Some(v) => {
                    let target = delivery(v, local)?;
                    if target.mode == "webhook" {
                        if sub.delivery == "webhook" {
                            (target.mode, target.url, sub.secret.clone(), None)
                        } else {
                            let secret = new_secret();
                            (target.mode, target.url, Some(secret.clone()), Some(secret))
                        }
                    } else {
                        (target.mode, None, None, None)
                    }
                }
                None => (
                    sub.delivery.clone(),
                    sub.url.clone(),
                    sub.secret.clone(),
                    None,
                ),
            };
            if mode == "stream" {
                secret = None;
                sqlx::query("UPDATE subscription_deliveries SET status='failed',last_error='The subscription changed to stream delivery.' WHERE subscription_id=$1 AND status='pending'")
                    .bind(id)
                    .execute(&mut *tx)
                    .await?;
            }
            sqlx::query("UPDATE subscriptions SET types=$1,channels=$2,delivery=$3,url=$4,secret=$5,status=$6,description=$7,updated_at=$8 WHERE id=$9")
                .bind(json!(types).to_string())
                .bind(json!(channels).to_string())
                .bind(mode)
                .bind(url)
                .bind(secret)
                .bind(&status)
                .bind(description)
                .bind(&now)
                .bind(id)
                .execute(&mut *tx)
                .await?;
            let mut response = json!({"subscription":view(&mut tx, id).await?});
            if let Some(secret) = new_secret_value {
                response["secret"] = json!(secret);
            }
            (response, status == "active" && sub.status == "paused")
        }
        ("DELETE", ["subscriptions", id]) => {
            let sub = owned(&mut tx, id, who).await?;
            if sub.status != "cancelled" {
                sqlx::query("UPDATE subscriptions SET status='cancelled',cancelled_at=$1,updated_at=$1 WHERE id=$2")
                    .bind(&now)
                    .bind(id)
                    .execute(&mut *tx)
                    .await?;
                sqlx::query("UPDATE subscription_deliveries SET status='failed',last_error='The subscription was cancelled.' WHERE subscription_id=$1 AND status='pending'")
                    .bind(id)
                    .execute(&mut *tx)
                    .await?;
            }
            (json!({"subscription":view(&mut tx, id).await?}), false)
        }
        ("POST", ["subscriptions", id, "secret", "rotate"]) => {
            let sub = owned(&mut tx, id, who).await?;
            if sub.status == "cancelled" || sub.delivery != "webhook" {
                return Err(ApiError::new(
                    StatusCode::CONFLICT,
                    "not_a_webhook_subscription",
                    "Only an active or paused webhook subscription has a signing secret.",
                    "Switch delivery to a webhook with PATCH first.",
                ));
            }
            let secret = new_secret();
            sqlx::query("UPDATE subscriptions SET secret=$1,updated_at=$2 WHERE id=$3")
                .bind(&secret)
                .bind(&now)
                .bind(id)
                .execute(&mut *tx)
                .await?;
            (json!({"secret":secret}), false)
        }
        ("POST", ["subscriptions", id, "ping"]) => {
            let sub = owned(&mut tx, id, who).await?;
            if sub.status != "active" || sub.delivery != "webhook" {
                return Err(ApiError::new(
                    StatusCode::CONFLICT,
                    "not_a_webhook_subscription",
                    "Only an active webhook subscription can be pinged.",
                    "Resume the subscription or switch it to webhook delivery first.",
                ));
            }
            let event_id = new_id();
            events::lock_log(&mut tx).await?;
            let seq: i64 = sqlx::query_scalar("INSERT INTO events(id,type,app_id,actor_uuid,visibility,data,idempotency_key,occurred_at) VALUES($1,'ping',$2,$3,'direct',$4,$5,$6) RETURNING seq")
                .bind(&event_id)
                .bind(&sub.app_id)
                .bind(&who.uuid)
                .bind(json!({"subscription_id":sub.id}).to_string())
                .bind(key)
                .bind(&now)
                .fetch_one(&mut *tx)
                .await?;
            let delivery_id = queue_delivery(&mut tx, id, seq).await?;
            (
                json!({"delivery_id":delivery_id,"event_id":event_id,"status":"pending"}),
                true,
            )
        }
        _ => return Err(ApiError::missing()),
    };
    Store::remember_answer(&mut tx, &who.uuid, key, &fingerprint, &response).await?;
    if notify {
        events::announce(&mut tx).await?;
    }
    tx.commit().await?;
    if notify {
        s.store.notify_events();
    }
    Ok((
        created_status,
        [("Idempotent-Replayed", "false")],
        Json(response),
    )
        .into_response())
}

struct Due {
    id: String,
    subscription_id: String,
    seq: i64,
    attempts: i64,
    /// Until when this copy holds the delivery. Another copy takes it over
    /// after that, and then this value is no longer in the row.
    held_until: i64,
}
/// Claim due deliveries of active subscriptions and expire old ones. Every
/// copy asks; a row that another copy is taking right now is skipped.
async fn claim(s: &Shared) -> Result<Vec<Due>> {
    let mut db = s.store.db().await?;
    let now = now_ms();
    sqlx::query(
        "UPDATE subscription_deliveries SET status='failed',last_error=COALESCE(last_error||' ','')||'No successful attempt within 72 hours of the event.' WHERE id IN (SELECT id FROM subscription_deliveries WHERE status='pending' AND created_ms<$1 FOR UPDATE SKIP LOCKED)",
    )
    .bind(now - RETRY_WINDOW_HOURS * 3600 * 1000)
    .execute(&mut *db)
    .await?;
    let held_until = now + CLAIM_MS;
    let rows: Vec<(String, String, i64, i64)> = sqlx::query_as(
        "WITH due AS MATERIALIZED (
           SELECT d.id FROM subscription_deliveries d JOIN subscriptions s ON s.id=d.subscription_id
           WHERE d.status='pending' AND d.next_attempt_ms<=$1 AND s.status='active' AND s.delivery='webhook' AND NOT EXISTS(SELECT 1 FROM event_identity_retirements r WHERE r.event_seq=d.event_seq)
           ORDER BY d.next_attempt_ms LIMIT $2 FOR UPDATE OF d SKIP LOCKED)
         UPDATE subscription_deliveries d SET next_attempt_ms=$3 FROM due WHERE d.id=due.id
         RETURNING d.id,d.subscription_id,d.event_seq,d.attempts",
    )
    .bind(now)
    .bind(WORKER_BATCH as i64)
    .bind(held_until)
    .fetch_all(&mut *db)
    .await?;
    Ok(rows
        .into_iter()
        .map(|(id, subscription_id, seq, attempts)| Due {
            id,
            subscription_id,
            seq,
            attempts,
            held_until,
        })
        .collect())
}
/// How long until the next delivery is due.
async fn until_next(s: &Shared) -> Result<Option<Duration>> {
    let next: Option<i64> = sqlx::query_scalar(
        "SELECT MIN(d.next_attempt_ms) FROM subscription_deliveries d JOIN subscriptions s ON s.id=d.subscription_id WHERE d.status='pending' AND s.status='active' AND s.delivery='webhook' AND NOT EXISTS(SELECT 1 FROM event_identity_retirements r WHERE r.event_seq=d.event_seq)",
    )
    .fetch_one(&s.store.pool)
    .await?;
    Ok(next.map(|at| Duration::from_millis((at - now_ms()).max(0) as u64)))
}

/// Resolve and check every address a delivery would connect to.
async fn resolve(url: &url::Url, local: bool) -> std::result::Result<Vec<SocketAddr>, String> {
    let host = url.host_str().ok_or("The webhook URL has no host.")?;
    let port = url.port_or_known_default().unwrap_or(443);
    let bare = host.trim_start_matches('[').trim_end_matches(']');
    let addresses: Vec<SocketAddr> = match bare.parse::<IpAddr>() {
        Ok(ip) => vec![SocketAddr::new(ip, port)],
        Err(_) => tokio::net::lookup_host((bare, port))
            .await
            .map_err(|_| format!("Could not resolve {host}."))?
            .collect(),
    };
    if addresses.is_empty() {
        return Err(format!("{host} has no addresses."));
    }
    if !local && addresses.iter().any(|a| !public_ip(a.ip())) {
        return Err(
            "The webhook host resolves to a private, loopback or reserved address; deliveries go only to public HTTPS endpoints."
                .into(),
        );
    }
    Ok(addresses)
}

/// The first words of an answer, for the owner of the subscription. Reads at
/// most 64 KB of it.
async fn beginning(mut answer: reqwest::Response) -> String {
    const MOST: usize = 64 * 1024;
    let mut bytes = vec![];
    while bytes.len() < MOST
        && let Ok(Some(chunk)) = answer.chunk().await
    {
        bytes.extend_from_slice(&chunk[..chunk.len().min(MOST - bytes.len())]);
    }
    String::from_utf8_lossy(&bytes).chars().take(300).collect()
}

async fn attempt(s: &Shared, due: &Due) -> std::result::Result<u16, (Option<u16>, String)> {
    let (sub, event) = async {
        let mut db = s.store.db().await?;
        let sub = get(&mut db, &due.subscription_id).await?;
        Result::Ok((sub, events::get(&mut db, due.seq).await?))
    }
    .await
    .map_err(|e| (None, e.message))?;
    let (Some(sub), Some(event)) = (sub, event) else {
        return Err((
            None,
            "The subscription or its event no longer exists.".into(),
        ));
    };
    let ping = event.kind == "ping"
        && event.visibility == "direct"
        && event.actor_uuid == sub.owner_uuid
        && event.data["subscription_id"].as_str() == Some(sub.id.as_str());
    let mut owner = sub.owner();
    let org = s
        .store
        .catalog()
        .await
        .map_err(|e| (None, e.message))?
        .apps
        .get(event.app_id.as_deref().unwrap_or(""))
        .is_some_and(|a| a.organization_id.is_some() || !a.author_organizations.is_empty());
    if org && !ping {
        let base = s
            .config
            .organizations_url
            .as_deref()
            .ok_or((None, "Organizations is unavailable.".into()))?;
        let secret = s
            .config
            .accounts_app_secret
            .as_deref()
            .ok_or((None, "The Apps service is not configured.".into()))?;
        owner.publishing = silicon_publishing_policy::fetch_service(
            base,
            crate::model::APP_ID,
            secret,
            &owner.uuid,
        )
        .await
        .map_err(|e| (None, e))?;
    }
    let catalog = s.store.catalog().await.map_err(|e| (None, e.message))?;
    if sub.status != "active" || (!ping && !sub.matches_for(&event, &catalog, &owner)) {
        return Err((
            Some(403),
            "access_revoked: the event is no longer visible to this subscription.".into(),
        ));
    }
    let (Some(raw_url), Some(secret)) = (sub.url.as_deref(), sub.secret.as_deref()) else {
        return Err((
            None,
            "The subscription has no webhook URL or secret.".into(),
        ));
    };
    let url = url::Url::parse(raw_url).map_err(|_| (None, "The webhook URL is invalid.".into()))?;
    let local = s.config.local_development();
    let addresses = resolve(&url, local).await.map_err(|e| (None, e))?;
    let body = json!({
        "actor_uuid":event.actor_uuid,
        "app_id":event.app_id,
        "data":event.data,
        "event_id":event.id,
        "occurred_at":event.occurred_at,
        "seq":event.seq,
        "subscription_id":sub.id,
        "type":event.kind,
    })
    .to_string();
    let timestamp = chrono::Utc::now().timestamp();
    let mut builder = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(DELIVERY_TIMEOUT_SECONDS))
        .no_proxy()
        .user_agent("SiliconApps-Webhooks/1");
    if let Some(url::Host::Domain(domain)) = url.host() {
        builder = builder.resolve_to_addrs(domain, &addresses);
    }
    let client = builder
        .build()
        .map_err(|e| (None, format!("Could not prepare the request: {e}")))?;
    let response = client
        .post(url)
        .header("Content-Type", "application/json")
        .header("X-Apps-Event-Id", &event.id)
        .header("X-Apps-Event-Type", &event.kind)
        .header("X-Apps-Delivery-Id", &due.id)
        .header("X-Apps-Subscription-Id", &sub.id)
        .header("X-Apps-Timestamp", timestamp.to_string())
        .header("X-Apps-Signature", sign(secret, timestamp, &body))
        .body(body)
        .send()
        .await
        .map_err(|e| {
            (
                None,
                if e.is_timeout() {
                    format!("No response within {DELIVERY_TIMEOUT_SECONDS} seconds.")
                } else {
                    "Could not connect to the webhook URL.".into()
                },
            )
        })?;
    let status = response.status();
    if status.is_success() {
        return Ok(status.as_u16());
    }
    let text = beginning(response).await;
    Err((
        Some(status.as_u16()),
        format!(
            "HTTP {status}: the endpoint must answer with a 2xx status within {DELIVERY_TIMEOUT_SECONDS} seconds{}{}",
            if status.is_redirection() {
                " (redirects are not followed)"
            } else {
                ""
            },
            if text.is_empty() {
                ".".to_owned()
            } else {
                format!(". Response body: {text}")
            }
        ),
    ))
}

/// Save how an attempt ended. A failure is saved only while this copy still
/// holds the delivery; a success always is, because the receiver has it.
async fn record(
    s: &Shared,
    due: &Due,
    result: std::result::Result<u16, (Option<u16>, String)>,
) -> Result<()> {
    let now = now_ms();
    let at = ms_to_rfc3339(now);
    match result {
        Ok(status) => {
            sqlx::query("UPDATE subscription_deliveries SET status='delivered',attempts=attempts+1,delivered_at=$1,last_attempt_at=$1,last_status=$2,last_error=NULL WHERE id=$3 AND status!='delivered'")
                .bind(at)
                .bind(i64::from(status))
                .bind(&due.id)
        }
        Err((status, error)) if error.starts_with("access_revoked:") => {
            sqlx::query("UPDATE subscription_deliveries SET status='failed',last_error=$1,last_status=$2,last_attempt_at=$3 WHERE id=$4 AND status='pending' AND next_attempt_ms=$5")
                .bind(text(error))
                .bind(status.map(i64::from))
                .bind(at)
                .bind(&due.id)
                .bind(due.held_until)
        }
        Err((status, error)) => {
            let wait = RETRY_SECONDS[(due.attempts as usize).min(RETRY_SECONDS.len() - 1)];
            sqlx::query("UPDATE subscription_deliveries SET attempts=attempts+1,last_attempt_at=$1,last_status=$2,last_error=$3,next_attempt_ms=$4 WHERE id=$5 AND status='pending' AND next_attempt_ms=$6")
                .bind(at)
                .bind(status.map(i64::from))
                .bind(text(error))
                .bind(now + wait as i64 * 1000)
                .bind(&due.id)
                .bind(due.held_until)
        }
    }
    .execute(&s.store.pool)
    .await?;
    Ok(())
}
/// An answer from somewhere else, as text that Postgres can keep.
fn text(answer: String) -> String {
    answer.replace('\0', "")
}

/// Send due webhook deliveries, up to 16 at a time: when one is due, and
/// immediately after new events. Runs on every copy.
pub async fn delivery_worker(s: Shared) {
    let mut news = s.store.events.subscribe();
    loop {
        let mut pause = crate::QUIET;
        match claim(&s).await {
            Ok(due) => {
                let full = due.len() == WORKER_BATCH;
                let mut tasks = tokio::task::JoinSet::new();
                for item in due {
                    let s = s.clone();
                    tasks.spawn(async move {
                        let result = attempt(&s, &item).await;
                        if let Err(error) = record(&s, &item, result).await {
                            // It is sent again after the hold ends. The
                            // delivery ID tells the receiver it is the same.
                            crate::log::error(
                                "a webhook delivery was not recorded",
                                json!({"delivery":item.id,"error":error.message}),
                            );
                        }
                    });
                }
                while tasks.join_next().await.is_some() {}
                if full {
                    pause = Duration::ZERO;
                } else if let Ok(Some(next)) = until_next(&s).await {
                    pause = next.clamp(Duration::from_millis(50), crate::QUIET);
                }
            }
            Err(error) => {
                crate::log::error("webhook delivery worker", json!({"error":error.message}));
                pause = Duration::from_secs(1);
            }
        }
        if !s.wait_for_work(&mut news, pause).await {
            return;
        }
    }
}
