use crate::{
    Shared,
    error::{ApiError, Result},
    integrations::accounts_error,
    model::{APP_ID, CATALOG_AUDIENCE, Identity},
    store::Store,
};
use axum::{
    Json,
    body::Bytes,
    http::{HeaderMap, Method},
    response::{IntoResponse, Redirect, Response},
};
use serde_json::{Value, json};
use silicon_accounts_client::{AuthorizeParams, VerifyOptions, types::Jwks, verify_access_token};
use sqlx::PgConnection;
use std::{
    collections::BTreeMap,
    sync::Arc,
    time::{Duration, Instant},
};

fn cookie(headers: &HeaderMap, name: &str) -> Option<String> {
    headers
        .get("Cookie")?
        .to_str()
        .ok()?
        .split(';')
        .find_map(|part| {
            let (k, v) = part.trim().split_once('=')?;
            (k == name).then(|| v.to_owned())
        })
}
/// The browser's session. Its value means nothing outside the `sessions` table.
const SESSION_COOKIE: &str = "silicon_apps_session";
/// Its name while the store passed sign-in through its own address. The website
/// from before that ended (2026-12-29) knows only this one. Remove it, here and
/// in `session_cookies`, 30 days after the website changed.
const OLD_SESSION_COOKIE: &str = "apps_session";
pub(crate) fn session_id(headers: &HeaderMap) -> Option<String> {
    cookie(headers, SESSION_COOKIE).or_else(|| cookie(headers, OLD_SESSION_COOKIE))
}
fn session_cookies(s: &Shared, id: &str, max_age: i64) -> [String; 2] {
    let secure = if s.config.pages_url.starts_with("https:") {
        "; Secure"
    } else {
        ""
    };
    let domain = s
        .config
        .session_domain()
        .map(|host| format!("; Domain={host}"))
        .unwrap_or_default();
    [(SESSION_COOKIE, domain.as_str()), (OLD_SESSION_COOKIE, "")].map(|(name, domain)| {
        format!("{name}={id}; Path=/; HttpOnly; SameSite=Lax; Max-Age={max_age}{domain}{secure}")
    })
}
fn set_cookies(response: &mut Response, cookies: impl IntoIterator<Item = String>) {
    for cookie in cookies {
        response
            .headers_mut()
            .append("Set-Cookie", cookie.parse().unwrap());
    }
}
/// One cookie per sign-in attempt, named for its state, so starting sign-in again (another tab, a second click) never
/// overwrites an attempt still on its way back from Silicon Accounts. `apps_oauth_state` was the single cookie before;
/// the callback still accepts it until the last such attempt expires.
const STATE_COOKIE: &str = "apps_oauth_state";
fn state_cookie(s: &Shared, name: &str, value: &str, max_age: i64) -> String {
    format!(
        "{name}={value}; Path=/v1/auth; HttpOnly; SameSite=Lax; Max-Age={max_age}{}",
        if s.config.pages_url.starts_with("https:") {
            "; Secure"
        } else {
            ""
        }
    )
}
fn attempt_cookie(state: &str) -> String {
    format!("{STATE_COOKIE}_{state}")
}
pub fn check_csrf(s: &Shared, headers: &HeaderMap) -> Result<()> {
    if session_id(headers).is_none() {
        return Ok(());
    }
    let origin = headers.get("Origin").and_then(|v| v.to_str().ok());
    if !origin.is_some_and(|origin| {
        s.config
            .allowed_origins
            .iter()
            .any(|allowed| allowed == origin)
    }) {
        return Err(ApiError::new(
            axum::http::StatusCode::FORBIDDEN,
            "origin_mismatch",
            "Browser mutation origin does not match the configured Apps origin.",
            "Send the request from the configured application website.",
        ));
    }
    Ok(())
}
/// Whether a browser on `origin` that is sent to `path` stays on `origin`.
/// Browsers drop tabs and line breaks inside a URL, which would turn
/// `/<tab>/other.example` into another site, so no control character is allowed.
fn is_local_path(origin: &str, path: &str) -> bool {
    path.starts_with('/')
        && !path.starts_with("//")
        && !path.contains(|c: char| c == '\\' || c.is_control())
        && url::Url::parse(origin).is_ok_and(|site| {
            site.join(path)
                .is_ok_and(|target| target.origin() == site.origin())
        })
}
fn request_origin(s: &Shared, headers: &HeaderMap) -> String {
    for name in ["X-Forwarded-Host", "Host"] {
        if let Some(host) = headers.get(name).and_then(|v| v.to_str().ok())
            && let Some(origin) = s.config.allowed_origins.iter().find(|origin| {
                url::Url::parse(origin).ok().is_some_and(|url| {
                    url[url::Position::BeforeHost..url::Position::AfterPort] == *host
                })
            })
        {
            return origin.clone();
        }
    }
    s.config.pages_origin()
}
/// The full address of a page of `origin`. Sign-in ends on this backend's
/// address, so a path alone would lead to the wrong site.
fn page(origin: &str, path: &str) -> String {
    url::Url::parse(origin)
        .and_then(|site| site.join(path))
        .map_or_else(|_| origin.to_owned(), String::from)
}
/// What the Accounts backend says about itself. Its issuer is a name, not an
/// address to call, and its sign-in page is a page on its website.
pub struct Provider {
    pub issuer: String,
    authorization_endpoint: url::Url,
}
const PROVIDER_FRESH: Duration = Duration::from_secs(600);
pub async fn provider(s: &Shared) -> Result<std::sync::Arc<Provider>> {
    let known = s.accounts_provider.lock().unwrap().clone();
    if let Some((read, provider)) = &known
        && read.elapsed() < PROVIDER_FRESH
    {
        return Ok(provider.clone());
    }
    let document = match (s.accounts.oidc_discovery().await, known) {
        (Ok(document), _) => document,
        // Keep the last answer through a short Accounts outage.
        (Err(_), Some((_, provider))) => return Ok(provider),
        (Err(error), None) => return Err(accounts_error(error)),
    };
    let unusable =
        || ApiError::unavailable("Silicon Accounts published an unusable sign-in configuration.");
    let endpoint = |raw: &str| {
        crate::config::service_address("Accounts configuration", raw)
            .ok()
            .and_then(|url| url::Url::parse(&url).ok())
            .ok_or_else(unusable)
    };
    endpoint(&document.issuer)?;
    let provider = std::sync::Arc::new(Provider {
        issuer: document.issuer.trim_end_matches('/').to_owned(),
        authorization_endpoint: endpoint(&document.authorization_endpoint)?,
    });
    *s.accounts_provider.lock().unwrap() = Some((std::time::Instant::now(), provider.clone()));
    Ok(provider)
}
/// One part of a token (0: header, 1: claims), before anything is verified.
fn token_part(token: &str, part: usize) -> Option<Value> {
    use base64::Engine;
    let json = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(token.trim().split('.').nth(part)?)
        .ok()?;
    serde_json::from_slice(&json).ok()
}
/// The issuer named in an access token this server saved. Only compared here;
/// every use of the token verifies its signature as well.
fn token_issuer(token: &str) -> Option<String> {
    let claims = token_part(token, 1)?;
    Some(claims["iss"].as_str()?.trim_end_matches('/').to_owned())
}
/// The public keys of Accounts, kept for as long as Accounts itself says
/// (`Cache-Control: max-age`). A token that names a key not among them is
/// checked against a fresh copy, so a new key counts at once.
async fn accounts_keys(s: &Shared, token: &str) -> Result<Arc<Jwks>> {
    let header = token_part(token, 0);
    let kid = header.as_ref().and_then(|header| header["kid"].as_str());
    let kept = s.accounts_keys.lock().unwrap().clone();
    if let Some((until, keys)) = kept
        && Instant::now() < until
        && kid.is_some_and(|kid| keys.find(kid).is_some())
    {
        return Ok(keys);
    }
    let url = format!(
        "{}/.well-known/jwks.json",
        s.config.accounts_url.trim_end_matches('/')
    );
    let answer = async {
        let sent = s.http.get(url).timeout(Duration::from_secs(10)).send();
        let answer = sent.await?.error_for_status()?;
        let fresh = max_age(answer.headers());
        reqwest::Result::Ok((answer.json::<Jwks>().await?, fresh))
    };
    let Ok((mut keys, fresh)) = answer.await else {
        // Its own client tries again and says what is wrong.
        let keys = s.accounts.jwks().await.map_err(accounts_error)?;
        return Ok(Arc::new(keys));
    };
    keys.issuer = Some(
        s.accounts
            .issuer()
            .await
            .map_err(accounts_error)?
            .to_owned(),
    );
    let keys = Arc::new(keys);
    *s.accounts_keys.lock().unwrap() = Some((Instant::now() + fresh, keys.clone()));
    Ok(keys)
}
fn max_age(headers: &HeaderMap) -> Duration {
    let seconds = headers
        .get("Cache-Control")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| {
            value
                .split(',')
                .find_map(|part| part.trim().strip_prefix("max-age=")?.parse::<u64>().ok())
        });
    Duration::from_secs(seconds.unwrap_or(0).min(24 * 3600))
}
pub async fn bearer(s: &Shared, headers: &HeaderMap) -> Result<Option<String>> {
    if let Some(auth) = headers.get("Authorization") {
        return auth
            .to_str()
            .ok()
            .and_then(|v| v.strip_prefix("Bearer "))
            .filter(|v| !v.is_empty())
            .map(|v| Some(v.to_owned()))
            .ok_or_else(ApiError::auth);
    }
    let Some(id) = session_id(headers) else {
        return Ok(None);
    };
    let secret = s.config.accounts_app_secret.as_deref().ok_or_else(|| {
        ApiError::unavailable("APPS_ACCOUNTS_APP_SECRET is required for browser sign-in.")
    })?;
    // A sign-in from another Accounts is over: its tokens never leave this server.
    let saved: Option<(String, i64, Option<String>)> =
        sqlx::query_as("SELECT access_token,expires_at,refresh_key FROM sessions WHERE id=$1")
            .bind(&id)
            .fetch_optional(&s.store.pool)
            .await?;
    let Some((access, expiry, operation)) = saved else {
        return Ok(None);
    };
    if let Some(issuer) = token_issuer(&access)
        && issuer != provider(s).await?.issuer
    {
        return Ok(None);
    }
    if operation.is_none() && expiry > chrono::Utc::now().timestamp() + 30 {
        return Ok(Some(access));
    }
    // One renewal at a time, over all copies. All of it uses the connection of
    // the gate.
    let mut gate = s.store.gate().await?;
    for _ in 0..8 {
        // Re-read ALL fields after the lock: the old refresh token may already have rotated.
        let row: Option<(String, Option<String>, i64, Option<String>)> = sqlx::query_as(
            "SELECT access_token,refresh_token,expires_at,refresh_key FROM sessions WHERE id=$1",
        )
        .bind(&id)
        .fetch_optional(&mut *gate)
        .await?;
        let Some((access, refresh, expiry, operation)) = row else {
            return Ok(None);
        };
        if operation.is_none() && expiry > chrono::Utc::now().timestamp() + 30 {
            return Ok(Some(access));
        }
        let Some(refresh) = refresh else {
            return Ok(None);
        };
        let Some(operation) = operation else {
            sqlx::query("UPDATE sessions SET refresh_key=$1 WHERE id=$2 AND refresh_token=$3 AND refresh_key IS NULL")
                .bind(uuid::Uuid::new_v4().to_string())
                .bind(&id)
                .bind(&refresh)
                .execute(&mut *gate)
                .await?;
            continue;
        };
        let tokens = match s
            .accounts
            .as_app(APP_ID, secret)
            .refresh_with_key(&refresh, &operation)
            .await
        {
            Ok(tokens) => tokens,
            Err(error) if error.code() == "invalid_grant" => {
                sqlx::query(
                    "DELETE FROM sessions WHERE id=$1 AND refresh_token=$2 AND refresh_key=$3",
                )
                .bind(&id)
                .bind(&refresh)
                .bind(&operation)
                .execute(&mut *gate)
                .await?;
                return Ok(None);
            }
            // Conflicts, credential/config errors and network failures preserve the saved operation.
            Err(_) => {
                return Err(ApiError::unavailable(
                    "Your sign-in could not be renewed. Retry shortly; the session is preserved.",
                ));
            }
        };
        let expires = tokens
            .access_token_expires_at
            .map(|t| t.unix_timestamp())
            .unwrap_or_else(|| {
                chrono::Utc::now()
                    .timestamp()
                    .saturating_add(i64::try_from(tokens.expires_in).unwrap_or(i64::MAX))
            });
        let successor = tokens.refresh_token.as_ref().ok_or_else(|| {
            ApiError::unavailable("Accounts did not return the successor refresh token.")
        })?;
        // Never recreate a deleted sign-in or overwrite a newer rotation. Save expired recovered results too.
        sqlx::query("UPDATE sessions SET access_token=$1,refresh_token=$2,expires_at=$3,refresh_key=NULL WHERE id=$4 AND refresh_token=$5 AND refresh_key=$6")
            .bind(tokens.access_token.expose())
            .bind(successor.expose())
            .bind(expires)
            .bind(&id)
            .bind(&refresh)
            .bind(&operation)
            .execute(&mut *gate)
            .await?;
    }
    Err(ApiError::unavailable(
        "Your sign-in is being renewed. Please retry shortly.",
    ))
}

pub async fn identity(s: &Shared, token: Option<&str>) -> Result<Option<Identity>> {
    verified_identity(s, None, token, false, false).await
}

/// Revalidate a long-lived stream without starting a rotating token refresh
/// inside a cancellable response body. Expiry closes the stream; its next HTTP
/// request performs the normal serialized refresh before opening a new receiver.
pub(crate) async fn stream_identity(s: &Shared, headers: &HeaderMap) -> Result<Option<Identity>> {
    let token = if headers.contains_key("Authorization") {
        bearer(s, headers).await?
    } else if let Some(id) = session_id(headers) {
        sqlx::query_scalar("SELECT access_token FROM sessions WHERE id=$1 AND expires_at>$2")
            .bind(id)
            .bind(chrono::Utc::now().timestamp())
            .fetch_optional(&s.store.pool)
            .await?
    } else {
        None
    };
    identity(s, token.as_deref()).await
}

/// The first-party developer portal acts through its own sealed Accounts session.
/// Its token is accepted only for the authoring API; it is never exchanged for an
/// Apps membership or used to authorize store activity.
pub async fn authoring_identity(
    s: &Shared,
    token: Option<&str>,
    method: &Method,
    path: &str,
) -> Result<Option<Identity>> {
    let (developer, catalog) = (developer_route(method, path), catalog_route(method, path));
    verified_identity(s, None, token, developer, catalog).await
}
/// The same for a request that holds the gate.
pub async fn authoring_identity_on(
    s: &Shared,
    conn: &mut PgConnection,
    token: Option<&str>,
    method: &Method,
    path: &str,
) -> Result<Option<Identity>> {
    let (developer, catalog) = (developer_route(method, path), catalog_route(method, path));
    verified_identity(s, Some(conn), token, developer, catalog).await
}

fn catalog_route(method: &Method, path: &str) -> bool {
    let segments: Vec<_> = path.split('/').collect();
    method == Method::GET
        && matches!(
            segments.as_slice(),
            ["apps" | "targets"]
                | ["apps", _]
                | ["apps", _, "reviews" | "resolve"]
                | ["apps", _, "media", _]
                | ["apps", _, "packages", _, "download"]
        )
}

#[cfg(test)]
mod catalog_route_tests {
    use super::*;

    #[test]
    fn catalog_tokens_are_limited_to_consumer_reads() {
        for path in [
            "apps",
            "apps/sample",
            "apps/sample/reviews",
            "apps/sample/resolve",
            "apps/sample/media/image",
            "apps/sample/packages/pkg/download",
        ] {
            assert!(catalog_route(&Method::GET, path));
            assert!(!catalog_route(&Method::DELETE, path));
            assert!(!catalog_route(&Method::PATCH, path));
        }
        for path in [
            "people",
            "organizations",
            "apps/sample/organization-access",
            "apps/sample/authors",
            "keys",
            "events",
            "apps/sample/webhook",
            "apps/sample/storage-schema",
        ] {
            assert!(!catalog_route(&Method::GET, path));
        }
    }
}

fn developer_route(method: &Method, path: &str) -> bool {
    let p: Vec<_> = path.split('/').collect();
    matches!(
        (method.as_str(), p.as_slice()),
        (
            "GET",
            ["me" | "session" | "targets" | "invites" | "apps" | "organizations" | "people"]
        ) | ("GET", ["apps", "availability", _])
            | ("GET", ["apps", _])
            | ("GET" | "PUT", ["apps", _, "storage-schema"])
            | ("GET" | "PUT", ["apps", _, "organization-access"])
            | (
                "GET",
                [
                    "apps",
                    _,
                    "authors"
                        | "invites"
                        | "history"
                        | "packages"
                        | "releases"
                        | "readiness"
                        | "webhook"
                ]
            )
            | ("GET", ["apps", _, "media", _])
            | ("GET", ["apps", _, "packages", _, "download"])
            | ("POST", ["apps"])
            | ("PATCH", ["apps", _])
            | ("DELETE", ["apps", _])
            | ("POST", ["apps", _, "restore"])
            | ("POST", ["invites", _, "accept" | "decline"])
            | ("PUT", ["apps", _, "access" | "webhook" | "mcp"])
            | ("POST", ["apps", _, "friendliness"])
            | (
                "POST",
                [
                    "apps",
                    _,
                    "publish" | "admin" | "invites" | "releases" | "media"
                ]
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

async fn retired(s: &Shared, conn: &mut Option<&mut PgConnection>, uuid: &str) -> Result<bool> {
    match conn {
        Some(conn) => Store::account_uuid_retired_on(conn, uuid).await,
        None => s.store.account_uuid_retired(uuid).await,
    }
}
async fn verified_identity(
    s: &Shared,
    mut conn: Option<&mut PgConnection>,
    token: Option<&str>,
    allow_developer: bool,
    allow_catalog: bool,
) -> Result<Option<Identity>> {
    let Some(token) = token else { return Ok(None) };
    if s.config.dev_auth && token.starts_with("dev:") {
        let parts: Vec<_> = token.splitn(3, ':').collect();
        if parts.len() != 3
            || parts[1].is_empty()
            || !matches!(parts[2].split(':').next(), Some("c" | "si"))
        {
            return Err(ApiError::auth());
        }
        if retired(s, &mut conn, parts[1]).await? {
            return Err(ApiError::auth());
        }
        return Ok(Some(Identity {
            publishing: Default::default(),
            publishing_error: None,
            app_audience: String::new(),
            uuid: parts[1].into(),
            id: parts[2].into(),
            display_name: parts[2].into(),
            pfp_url: None,
            verified_emails: vec![],
        }));
    }
    let jwks = accounts_keys(s, token).await?;
    let mut options = VerifyOptions::for_app(APP_ID).with_issuer(&provider(s).await?.issuer);
    if allow_developer {
        options.audiences.push("developer".into());
    }
    if allow_catalog {
        options.audiences.push(CATALOG_AUDIENCE.into());
    }
    let claims = verify_access_token(&jwks, token, &options).map_err(|e| {
        ApiError::new(
            axum::http::StatusCode::UNAUTHORIZED,
            "invalid_token",
            e.to_string(),
            "Sign in to Silicon Apps again.",
        )
    })?;
    if retired(s, &mut conn, &claims.sub).await? {
        return Err(ApiError::auth());
    }
    // First-party reuse is deliberately one exact audience, not a general
    // multi-audience fallback. Existing Apps token validation stays unchanged.
    let catalog = claims.aud == [CATALOG_AUDIENCE];
    if (claims.aud.iter().any(|aud| aud == CATALOG_AUDIENCE) && !(catalog && allow_catalog))
        || (!catalog && !claims.aud.iter().any(|aud| aud == APP_ID) && claims.aud != ["developer"])
    {
        return Err(ApiError::auth());
    }
    let secret = s.config.accounts_app_secret.as_deref().unwrap_or("");
    let info = s
        .accounts
        .as_app(APP_ID, secret)
        .userinfo(token)
        .await
        .map_err(accounts_error)?;
    let user = info.account;
    if user.uuid != claims.sub {
        return Err(ApiError::auth());
    }
    let verified_emails = if claims.aud == ["developer"] {
        // The first-party portal already has permission to read its own full
        // profile. Use that contract for email invitations even when the OAuth
        // userinfo view contains only profile scope. Never broaden Apps grants.
        let me = s
            .accounts
            .with_token(token)
            .me()
            .await
            .map_err(accounts_error)?;
        if me.uuid != claims.sub {
            return Err(ApiError::auth());
        }
        me.emails
            .into_iter()
            .filter(|email| email.verified_at.is_some())
            .map(|email| email.email)
            .collect()
    } else {
        info.verified_emails.unwrap_or_else(|| {
            if user.email_verified == Some(true) {
                user.email.into_iter().collect()
            } else {
                vec![]
            }
        })
    };
    let audience = if catalog {
        CATALOG_AUDIENCE
    } else if claims.aud == ["developer"] {
        "developer"
    } else {
        APP_ID
    };
    let context = match &s.config.organizations_url {
        Some(base) if catalog => {
            silicon_publishing_policy::fetch_service(base, APP_ID, secret, &user.uuid).await
        }
        Some(base) => silicon_publishing_policy::fetch(base, audience, token, &user.uuid).await,
        None => Err("Organization publishing is not configured.".to_owned()),
    };
    let (publishing, publishing_error) = match context {
        Ok(context) => (context, None),
        Err(message) => (Default::default(), Some(message)),
    };
    Ok(Some(Identity {
        publishing,
        publishing_error,
        app_audience: audience.into(),
        uuid: user.uuid,
        id: user.id,
        display_name: user.display_name,
        pfp_url: (!user.pfp_url.is_empty()).then_some(user.pfp_url),
        verified_emails,
    }))
}
fn is_form(headers: &HeaderMap) -> bool {
    headers.get("Content-Type").is_some_and(|value| {
        value
            .as_bytes()
            .starts_with(b"application/x-www-form-urlencoded")
    })
}
/// Sign Out on a page of the store: a plain form, which needs no script. It ends
/// the session here even while Accounts does not answer, and goes back to the page.
async fn sign_out_form(s: &Shared, headers: &HeaderMap, raw: &Bytes) -> Result<Response> {
    check_csrf(s, headers)?;
    let form: BTreeMap<String, String> =
        serde_urlencoded::from_bytes(raw).map_err(|_| ApiError::bad("The form is invalid."))?;
    if let Some(id) = session_id(headers) {
        if let (Ok(Some(token)), Some(secret)) =
            (bearer(s, headers).await, &s.config.accounts_app_secret)
            && !(s.config.dev_auth && token.starts_with("dev:"))
        {
            let _ = s.accounts.as_app(APP_ID, secret).revoke(&token).await;
        }
        sqlx::query("DELETE FROM sessions WHERE id=$1")
            .bind(id)
            .execute(&s.store.pool)
            .await?;
    }
    let store = s.config.pages_origin();
    let back = form
        .get("return_to")
        .filter(|path| is_local_path(&store, path))
        .map_or("/", String::as_str);
    let mut response = Redirect::to(&page(&store, back)).into_response();
    set_cookies(&mut response, session_cookies(s, "", 0));
    Ok(response)
}
pub async fn handle_auth(
    s: &Shared,
    path: &str,
    method: &Method,
    q: &BTreeMap<String, String>,
    headers: &HeaderMap,
    raw: &Bytes,
) -> Result<Response> {
    let secret = s.config.accounts_app_secret.as_deref();
    if path == "auth/login" && *method == Method::GET {
        secret.ok_or_else(|| {
            ApiError::unavailable("Browser sign-in requires APPS_ACCOUNTS_APP_SECRET.")
        })?;
        let return_to = q.get("return_to").map(String::as_str).unwrap_or("/");
        let origin = request_origin(s, headers);
        if !is_local_path(&origin, return_to) {
            return Err(ApiError::bad(
                "return_to must be a local path beginning with one slash.",
            ));
        }
        let state = silicon_accounts_client::random_state();
        let pkce = silicon_accounts_client::pkce_pair();
        let now = chrono::Utc::now().timestamp();
        sqlx::query("DELETE FROM oauth_pending WHERE expires_at<$1")
            .bind(now)
            .execute(&s.store.pool)
            .await?;
        sqlx::query("INSERT INTO oauth_pending(state,verifier,return_to,expires_at,origin) VALUES($1,$2,$3,$4,$5)")
            .bind(&state)
            .bind(&pkce.verifier)
            .bind(return_to)
            .bind(now + 600)
            .bind(&origin)
            .execute(&s.store.pool)
            .await?;
        let params = AuthorizeParams::new(APP_ID, format!("{origin}/v1/auth/callback"))
            .state(&state)
            .pkce(&pkce)
            .scopes(["profile", "email"]);
        let mut url = provider(s).await?.authorization_endpoint.clone();
        let request = s
            .accounts
            .authorize_url(&params)
            .await
            .map_err(accounts_error)?;
        url.set_query(request.query());
        return Ok((
            [(
                "Set-Cookie",
                state_cookie(s, &attempt_cookie(&state), "1", 600),
            )],
            Redirect::to(url.as_str()),
        )
            .into_response());
    }
    if path == "auth/callback" && *method == Method::GET {
        let state = q
            .get("state")
            .ok_or_else(|| ApiError::bad("The sign-in callback is missing state."))?;
        let this_browser = cookie(headers, &attempt_cookie(state)).as_deref() == Some("1")
            || cookie(headers, STATE_COOKIE).as_deref() == Some(state);
        if !this_browser {
            return Err(ApiError::new(
                axum::http::StatusCode::FORBIDDEN,
                "oauth_state_mismatch",
                "Sign-in state does not match this browser.",
                "Start sign-in again from Silicon Apps.",
            ));
        }
        let pending: Option<(String, String, String)> = sqlx::query_as(
            "DELETE FROM oauth_pending WHERE state=$1 AND expires_at>$2 RETURNING verifier,return_to,origin",
        )
        .bind(state)
        .bind(chrono::Utc::now().timestamp())
        .fetch_optional(&s.store.pool)
        .await?;
        let (verifier, return_to, origin) = pending.ok_or_else(|| {
            ApiError::bad("The sign-in attempt expired or was already completed.")
        })?;
        let code = q.get("code").ok_or_else(|| {
            ApiError::bad("Sign-in was declined or the callback is missing its code.")
        })?;
        let tokens = s
            .accounts
            .as_app(
                APP_ID,
                secret.ok_or_else(|| {
                    ApiError::unavailable("APPS_ACCOUNTS_APP_SECRET is required.")
                })?,
            )
            .exchange_code(
                code,
                &format!(
                    "{}/v1/auth/callback",
                    if origin.is_empty() {
                        &s.config.pages_url
                    } else {
                        &origin
                    }
                ),
                Some(&verifier),
            )
            .await
            .map_err(accounts_error)?;
        identity(s, Some(tokens.access_token.expose())).await?;
        let id = silicon_accounts_client::random_token(32);
        sqlx::query(
            "INSERT INTO sessions(id,access_token,refresh_token,expires_at) VALUES($1,$2,$3,$4)",
        )
        .bind(&id)
        .bind(tokens.access_token.expose())
        .bind(tokens.refresh_token.as_ref().map(|v| v.expose()))
        .bind(chrono::Utc::now().timestamp() + tokens.expires_in as i64)
        .execute(&s.store.pool)
        .await?;
        let store = s.config.pages_origin();
        let origin = if origin.is_empty() { &store } else { &origin };
        let mut response = Redirect::to(&page(origin, &return_to)).into_response();
        set_cookies(&mut response, session_cookies(s, &id, 30 * 24 * 3600));
        let done = [attempt_cookie(state), STATE_COOKIE.to_owned()];
        set_cookies(
            &mut response,
            done.map(|name| state_cookie(s, &name, "", 0)),
        );
        return Ok(response);
    }
    if *method != Method::POST {
        return Err(ApiError::missing());
    }
    if path == "auth/logout" && is_form(headers) {
        return sign_out_form(s, headers, raw).await;
    }
    let body: Value = if raw.is_empty() {
        json!({})
    } else {
        serde_json::from_slice(raw).map_err(|_| ApiError::bad("Expected JSON auth request."))?
    };
    if path == "auth/logout" {
        check_csrf(s, headers)?;
        let session_id = session_id(headers);
        let token = body["token"]
            .as_str()
            .map(str::to_owned)
            .or(bearer(s, headers).await?);
        if let Some(token) = token
            && (!s.config.dev_auth || !token.starts_with("dev:"))
        {
            s.accounts
                .as_app(
                    APP_ID,
                    secret.ok_or_else(|| {
                        ApiError::unavailable("APPS_ACCOUNTS_APP_SECRET is required.")
                    })?,
                )
                .revoke(&token)
                .await
                .map_err(accounts_error)?;
        }
        if let Some(id) = session_id {
            sqlx::query("DELETE FROM sessions WHERE id=$1")
                .bind(id)
                .execute(&s.store.pool)
                .await?;
        }
        let mut response = Json(json!({"authenticated":false})).into_response();
        set_cookies(&mut response, session_cookies(s, "", 0));
        return Ok(response);
    }
    let app = s.accounts.as_app(
        APP_ID,
        secret.ok_or_else(|| {
            ApiError::unavailable("APPS_ACCOUNTS_APP_SECRET is required for token exchange.")
        })?,
    );
    let tokens = match path {
        "auth/exchange" => {
            app.exchange_slt(crate::store::str_field(&body, "slt")?)
                .await
        }
        "auth/refresh" => {
            let token = crate::store::str_field(&body, "refresh_token")?;
            // A program names its renewal. When the answer gets lost it sends the same one again,
            // and Accounts repeats its answer instead of ending the sign-in.
            match headers.get("Idempotency-Key").and_then(|v| v.to_str().ok()) {
                Some(key) => app.refresh_with_key(token, key).await,
                None => app.refresh(token).await,
            }
        }
        _ => return Err(ApiError::missing()),
    }
    .map_err(accounts_error)?;
    Ok(Json(json!(tokens)).into_response())
}
