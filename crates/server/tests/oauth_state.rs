//! The website's sign-in, from `/v1/auth/login` to `/v1/auth/callback`, against a stand-in for Silicon Accounts. Each
//! one finishes once, in the browser that started it, and several tabs don't disturb each other.
mod common;
use axum::{
    Form, Json, Router,
    extract::State,
    http::HeaderMap,
    response::{IntoResponse, Response as Answer},
    routing::{get, post},
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use common::*;
use ed25519_dalek::{Signer, SigningKey};
use serde_json::{Value, json};
use silicon_apps_server::{AppState, router, store::hash};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::Duration,
};

const STORE: &str = "https://apps.example.test";
const NAMES: [&str; 2] = ["alice", "bob"];

/// Like Accounts: a code works once, and the same key gets the same answer again.
#[derive(Default)]
struct Accounts {
    /// Code: the challenge it was asked for with, and whose it is.
    codes: HashMap<String, (String, String)>,
    /// Key: the request, and its answer once there is one.
    receipts: HashMap<String, (HashMap<String, String>, Option<Value>)>,
    keys: Vec<String>,
    /// All tokens it gave out.
    given: Vec<String>,
    /// Refresh tokens it was sent.
    renewed: Vec<String>,
    grants: usize,
    lose_answers: bool,
    delay: Duration,
}
type Known = Arc<Mutex<Accounts>>;

fn refused(status: u16, code: &str) -> Answer {
    let status = axum::http::StatusCode::from_u16(status).unwrap();
    (status, Json(json!({"error": code}))).into_response()
}
fn access_token(issuer: &str, account: &str, seconds: i64) -> String {
    let header = URL_SAFE_NO_PAD.encode(br#"{"alg":"EdDSA","kid":"k","typ":"JWT"}"#);
    let claims = json!({
        "iss": issuer, "sub": account, "aud": "silicon-apps", "kind": "carbon", "fid": "f", "id": format!("c:{account}"),
        "exp": chrono::Utc::now().timestamp() + seconds, "mid": format!("silicon-apps:{account}"),
    });
    let message = format!("{header}.{}", URL_SAFE_NO_PAD.encode(claims.to_string()));
    let signature = SigningKey::from_bytes(&[9; 32]).sign(message.as_bytes());
    format!("{message}.{}", URL_SAFE_NO_PAD.encode(signature.to_bytes()))
}
async fn token(
    State(accounts): State<Known>,
    headers: HeaderMap,
    Form(form): Form<HashMap<String, String>>,
) -> Answer {
    let issuer = format!("http://{}", headers["host"].to_str().unwrap());
    let key = match headers.get("idempotency-key") {
        Some(key) => key.to_str().unwrap().to_owned(),
        None => silicon_accounts_client::random_state(),
    };
    let delay = {
        let mut a = accounts.lock().unwrap();
        if let Some(refresh) = form.get("refresh_token") {
            a.renewed.push(refresh.clone());
            let access = access_token(&issuer, refresh.split('-').next().unwrap(), 1800);
            let next = format!("{refresh}-next");
            a.given.extend([access.clone(), next.clone()]);
            return Json(json!({"access_token": access, "refresh_token": next, "token_type": "Bearer", "expires_in": 1800}))
                .into_response();
        }
        a.keys.push(key.clone());
        match a.receipts.get(&key) {
            Some((_, None)) => return refused(409, "exchange_in_progress"),
            Some((asked, _)) if *asked != form => return refused(409, "idempotency_conflict"),
            Some(_) if a.lose_answers => return refused(503, "unavailable"),
            Some((_, Some(answer))) => return Json(answer.clone()).into_response(),
            None => a.receipts.insert(key.clone(), (form.clone(), None)),
        };
        a.delay
    };
    tokio::time::sleep(delay).await;
    let mut a = accounts.lock().unwrap();
    let challenge = silicon_accounts_client::pkce_challenge(&form["code_verifier"]);
    let account = match a.codes.remove(&form["code"]) {
        Some((expected, account)) if expected == challenge => account,
        _ => {
            a.receipts.remove(&key);
            return refused(400, "invalid_grant");
        }
    };
    a.grants += 1;
    let access = access_token(&issuer, &account, 1800);
    let refresh = format!("{account}-refresh-{}", a.grants);
    a.given.extend([access.clone(), refresh.clone()]);
    let answer = json!({"access_token": access, "refresh_token": refresh, "token_type": "Bearer", "expires_in": 1800});
    a.receipts.insert(key, (form, Some(answer.clone())));
    if a.lose_answers {
        return refused(503, "unavailable");
    }
    Json(answer).into_response()
}
async fn userinfo(headers: HeaderMap) -> Json<Value> {
    let token = headers["authorization"].to_str().unwrap();
    let claims = URL_SAFE_NO_PAD
        .decode(token.split('.').nth(1).unwrap())
        .unwrap();
    let claims: Value = serde_json::from_slice(&claims).unwrap();
    let name = claims["sub"].as_str().unwrap();
    assert!(NAMES.contains(&name));
    Json(json!({"uuid": name, "kind": "carbon", "id": format!("c:{name}"), "display_name": name}))
}

/// Copies of the server with one database and one Accounts.
struct Site {
    accounts: Known,
    issuer: String,
    copies: Vec<Router>,
    state: silicon_apps_server::Shared,
    _dir: tempfile::TempDir,
}
/// A sign-in that a browser has started and Accounts has approved.
struct Started {
    location: String,
    /// All `Set-Cookie` of the answer. The first is its own.
    cookies: Vec<String>,
    state: String,
    /// What the browser asks for when it comes back.
    back: String,
}
impl Started {
    /// `name=value` of its own cookie.
    fn cookie(&self) -> &str {
        pair(&self.cookies[0])
    }
}
impl Site {
    async fn new(copies: usize) -> Self {
        let accounts = Known::default();
        let public = SigningKey::from_bytes(&[9; 32]).verifying_key().to_bytes();
        let keys = json!({"keys":[{"kty":"OKP","crv":"Ed25519","alg":"EdDSA","kid":"k","x":URL_SAFE_NO_PAD.encode(public)}]});
        let provider = Router::new()
            .route("/.well-known/openid-configuration", get(openid))
            .route(
                "/.well-known/jwks.json",
                get(move || async move { Json(keys) }),
            )
            .route("/v1/userinfo", get(userinfo))
            .route("/v1/oauth/token", post(token))
            .with_state(accounts.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let issuer = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, provider).await.unwrap() });
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = config(dir.path());
        cfg.dev_auth = false;
        cfg.accounts_url = issuer.clone();
        cfg.accounts_app_secret = Some("test-secret".into());
        cfg.public_url = "https://backend.apps.example.test".into();
        cfg.pages_url = STORE.into();
        cfg.allowed_origins = vec![STORE.into()];
        cfg.signing_keys = Some(silicon_apps_server::signing::generate("sign-in").0);
        let state = open_state(cfg.clone()).await;
        let mut routers = vec![router(state.clone())];
        for _ in 1..copies {
            routers.push(router(AppState::new(cfg.clone()).await.unwrap()));
        }
        Self {
            accounts,
            issuer,
            copies: routers,
            state,
            _dir: dir,
        }
    }
    async fn get(&self, copy: usize, path: &str, cookies: &str) -> Response {
        let extra = [("Cookie", cookies)];
        let extra = if cookies.is_empty() { &[] } else { &extra[..] };
        send(&self.copies[copy], "GET", path, None, None, None, extra).await
    }
    async fn start(&self, return_to: &str, cookies: &str, account: &str) -> Started {
        let to: String = url::form_urlencoded::byte_serialize(return_to.as_bytes()).collect();
        let path = format!("/v1/auth/login?return_to={to}");
        let r = self.get(0, &path, cookies).await;
        assert_eq!(r.status, 303, "{}", r.body);
        let location = r.headers["Location"].to_str().unwrap().to_owned();
        let asked: HashMap<String, String> = url::Url::parse(&location)
            .unwrap()
            .query_pairs()
            .into_owned()
            .collect();
        let state = asked["state"].clone();
        let code = silicon_accounts_client::random_state();
        self.accounts.lock().unwrap().codes.insert(
            code.clone(),
            (asked["code_challenge"].clone(), account.into()),
        );
        Started {
            location,
            cookies: set(&r),
            back: format!("/v1/auth/callback?state={state}&code={code}"),
            state,
        }
    }
    async fn sessions(&self) -> i64 {
        one(&self.state.store, "SELECT COUNT(*) FROM sessions").await
    }
    async fn who(&self, session: &str) -> Option<String> {
        let r = self.get(0, "/v1/session", session).await;
        assert_eq!(r.status, 200, "{}", r.body);
        r.body["account"]["uuid"].as_str().map(str::to_owned)
    }
    /// Everything the database keeps about sign-ins.
    async fn rows(&self) -> String {
        one(
            &self.state.store,
            "SELECT concat((SELECT json_agg(s) FROM sessions s),(SELECT json_agg(o) FROM oauth_pending o))",
        )
        .await
    }
}
fn set(r: &Response) -> Vec<String> {
    let cookies = r.headers.get_all("Set-Cookie").iter();
    cookies.map(|c| c.to_str().unwrap().to_owned()).collect()
}
fn pair(cookie: &str) -> &str {
    cookie.split(';').next().unwrap()
}
/// The session cookie that this answer hands out.
fn session(r: &Response) -> Option<String> {
    let cookies = set(r);
    let found = cookies
        .iter()
        .find(|c| c.starts_with("silicon_apps_session="))?;
    Some(pair(found).to_owned())
}
fn on_the_page(r: &Response, path: &str) {
    assert_eq!(r.status, 303, "{}", r.body);
    assert_eq!(r.headers["Location"], format!("{STORE}{path}"));
}
fn mismatch(r: &Response) -> bool {
    r.status == 403 && r.body["error"]["code"] == "oauth_state_mismatch"
}

#[tokio::test]
async fn a_sign_in_finishes_once() {
    let site = Site::new(1).await;
    let started = site.start("/apps/ring?tab=reviews", "", "alice").await;
    let r = site.get(0, &started.back, started.cookie()).await;
    on_the_page(&r, "/apps/ring?tab=reviews");
    let mine = session(&r).expect("the first answer signs the browser in");
    // Asked twice, reloaded, reloaded after signing out.
    let both = format!("{}; {mine}", started.cookie());
    for cookies in [started.cookie(), &both] {
        let r = site.get(0, &started.back, cookies).await;
        on_the_page(&r, "/apps/ring?tab=reviews");
        assert!(
            set(&r).is_empty(),
            "a finished sign-in hands out no cookie: {:?}",
            set(&r)
        );
    }
    // Another browser learns nothing.
    assert!(mismatch(&site.get(0, &started.back, "").await));
    assert_eq!(site.who(&mine).await.as_deref(), Some("alice"));
    assert_eq!(site.sessions().await, 1);
    assert_eq!(site.accounts.lock().unwrap().grants, 1);
}

#[tokio::test]
async fn the_browser_cookie_is_separate_from_the_state() {
    let site = Site::new(1).await;
    let started = site.start("/", "", "alice").await;
    let (name, secret) = started.cookie().split_once('=').unwrap();
    let state = &started.state;
    assert!(secret.len() >= 32, "the cookie's value can't be guessed");
    assert!(!started.location.contains(secret));
    assert!(!name.contains(state.as_str()));
    assert!(name.starts_with("__Host-"));
    assert_eq!(
        started.cookies[0],
        format!("{name}={secret}; Path=/; HttpOnly; SameSite=Lax; Max-Age=600; Secure")
    );
    let other = site.start("/", "", "bob").await;
    let other_secret = other.cookie().split_once('=').unwrap().1;
    for cookies in [
        String::new(),
        format!("apps_oauth_state_{state}=1"),
        format!("apps_oauth_state={state}"),
        format!("{name}={state}"),
        format!("{name}=1"),
        format!("{name}="),
        format!("{name}={}", hash(secret.as_bytes())),
        format!("{name}={other_secret}"),
        other.cookie().to_owned(),
    ] {
        let r = site.get(0, &started.back, &cookies).await;
        assert!(mismatch(&r), "{cookies}: {} {}", r.status, r.body);
        assert!(set(&r).is_empty() && !r.body.to_string().contains(secret));
    }
    assert!(site.accounts.lock().unwrap().keys.is_empty());
    let r = site.get(0, &started.back, started.cookie()).await;
    on_the_page(&r, "/");
    assert!(session(&r).is_some());
}

#[tokio::test]
async fn the_database_keeps_nothing_readable_of_a_sign_in() {
    let site = Site::new(1).await;
    let started = site.start("/?q=voice%20calls", "", "alice").await;
    let secret = started.cookie().split_once('=').unwrap().1.to_owned();
    let waiting = site.rows().await;
    let r = site.get(0, &started.back, started.cookie()).await;
    let mine = session(&r).unwrap();
    let id = mine.split_once('=').unwrap().1.to_owned();
    let finished = site.rows().await;
    // Renewed once, so what a renewal saves is looked at too.
    run(&site.state.store, "UPDATE sessions SET expires_at=0").await;
    assert_eq!(site.who(&mine).await.as_deref(), Some("alice"));
    let renewed = site.rows().await;
    let a = site.accounts.lock().unwrap();
    assert_eq!(a.renewed, ["alice-refresh-1"]);
    assert_eq!(a.given.len(), 4);
    let form = &a.receipts.values().next().unwrap().0;
    let mut private = a.given.clone();
    private.extend([started.state.clone(), secret, id, "voice".into()]);
    private.push(form["code_verifier"].clone());
    for rows in [waiting, finished, renewed] {
        for value in &private {
            assert!(!rows.contains(value.as_str()), "{value} is in {rows}");
        }
    }
}

#[tokio::test]
async fn two_tabs_sign_in_side_by_side() {
    let site = Site::new(1).await;
    let one = site.start("/apps/one", "", "alice").await;
    let two = site.start("/apps/two", one.cookie(), "bob").await;
    assert_eq!(two.cookies.len(), 1, "the second leaves the first alone");
    let both = format!("{}; {}", one.cookie(), two.cookie());
    let r = site.get(0, &one.back, &both).await;
    on_the_page(&r, "/apps/one");
    let first = session(&r).unwrap();
    let r = site.get(0, &two.back, &format!("{both}; {first}")).await;
    on_the_page(&r, "/apps/two");
    let second = session(&r).unwrap();
    assert_eq!(site.who(&first).await.as_deref(), Some("alice"));
    assert_eq!(site.who(&second).await.as_deref(), Some("bob"));
    let r = site.get(0, &one.back, &format!("{both}; {second}")).await;
    on_the_page(&r, "/apps/one");
    assert!(set(&r).is_empty(), "reloading the first keeps the second");

    // Of many that nobody finishes, the browser keeps the newest three.
    let mut kept: Vec<String> = Vec::new();
    for n in 0..5 {
        let next = site.start("/", &kept.join("; "), "alice").await;
        assert_eq!(next.cookies.len(), if n < 3 { 1 } else { 2 });
        for gone in &next.cookies[1..] {
            let name = kept.remove(0).split_once('=').unwrap().0.to_owned();
            assert!(gone.starts_with(&format!("{name}=;")) && gone.contains("Max-Age=0"));
        }
        kept.push(next.cookie().to_owned());
    }
}

#[tokio::test]
async fn a_lost_answer_is_asked_for_again() {
    let site = Site::new(1).await;
    let started = site.start("/", "", "alice").await;
    site.accounts.lock().unwrap().lose_answers = true;
    let r = site.get(0, &started.back, started.cookie()).await;
    assert!(r.status.is_server_error(), "{}", r.status);
    assert!(set(&r).is_empty());
    assert_eq!(site.sessions().await, 0);
    site.accounts.lock().unwrap().lose_answers = false;
    let r = site.get(0, &started.back, started.cookie()).await;
    on_the_page(&r, "/");
    assert!(session(&r).is_some());
    assert_eq!(site.sessions().await, 1);
    let a = site.accounts.lock().unwrap();
    assert_eq!(a.grants, 1);
    assert!(a.keys.len() > 1 && a.keys.iter().all(|key| *key == a.keys[0]));
}

#[tokio::test]
async fn two_copies_finish_a_sign_in_once() {
    let site = Site::new(2).await;
    let started = site.start("/apps", "", "alice").await;
    site.accounts.lock().unwrap().delay = Duration::from_millis(300);
    let (one, two) = tokio::join!(
        site.get(0, &started.back, started.cookie()),
        site.get(1, &started.back, started.cookie()),
    );
    on_the_page(&one, "/apps");
    on_the_page(&two, "/apps");
    let sessions: Vec<String> = [&one, &two].into_iter().filter_map(session).collect();
    assert_eq!(sessions.len(), 1, "one of the two answers signs in");
    assert_eq!(site.who(&sessions[0]).await.as_deref(), Some("alice"));
    assert_eq!(site.sessions().await, 1);
    assert_eq!(site.accounts.lock().unwrap().grants, 1);
}

#[tokio::test]
async fn a_sign_in_from_the_version_before_starts_again() {
    let site = Site::new(1).await;
    // What that version writes.
    let later = chrono::Utc::now().timestamp() + 600;
    sqlx::query("INSERT INTO oauth_pending(state,verifier,return_to,expires_at,origin) VALUES('old','v','/',$1,$2)")
        .bind(later)
        .bind(STORE)
        .execute(&site.state.store.pool)
        .await
        .unwrap();
    let name = format!("__Host-apps_login_{}", &hash(b"old")[..16]);
    for cookie in ["apps_oauth_state_old=1", &format!("{name}=1")] {
        let r = site
            .get(0, "/v1/auth/callback?state=old&code=c", cookie)
            .await;
        assert!(r.status.is_client_error(), "{}", r.status);
        assert!(set(&r).is_empty());
        let text = r.body.to_string();
        assert!(
            text.contains("tart sign-in again") || text.contains("expired"),
            "{text}"
        );
    }
    assert!(site.accounts.lock().unwrap().keys.is_empty());
}

/// Whoever is signed in when this version arrives stays signed in. The first renewal saves the row in the new form.
#[tokio::test]
async fn a_session_from_the_version_before_goes_on() {
    let site = Site::new(1).await;
    let later = chrono::Utc::now().timestamp() + 1800;
    let access = access_token(&site.issuer, "alice", 1800);
    sqlx::query(
        "INSERT INTO sessions(id,access_token,refresh_token,expires_at) VALUES('old',$1,'alice-r',$2)",
    )
    .bind(&access)
    .bind(later)
    .execute(&site.state.store.pool)
    .await
    .unwrap();
    let cookie = "silicon_apps_session=old";
    assert_eq!(site.who(cookie).await.as_deref(), Some("alice"));
    for _ in 0..2 {
        run(&site.state.store, "UPDATE sessions SET expires_at=0").await;
        assert_eq!(site.who(cookie).await.as_deref(), Some("alice"));
    }
    assert_eq!(
        site.accounts.lock().unwrap().renewed,
        ["alice-r", "alice-r-next"]
    );
    assert_eq!(site.sessions().await, 1);
    // What the database has is no cookie.
    let id: String = one(&site.state.store, "SELECT id FROM sessions").await;
    assert_ne!(id, "old");
    for cookie in [&id, id.trim_start_matches("sha256:")] {
        let cookie = format!("silicon_apps_session={cookie}");
        assert_eq!(site.who(&cookie).await, None);
    }
    let form = axum::http::Request::post("/v1/auth/logout")
        .header("Content-Type", "application/x-www-form-urlencoded")
        .header("Cookie", cookie)
        .header("Origin", STORE)
        .body(axum::body::Body::empty())
        .unwrap();
    let r = tower::ServiceExt::oneshot(site.copies[0].clone(), form)
        .await
        .unwrap();
    assert_eq!(r.status(), 303);
    assert_eq!(site.sessions().await, 0);
}

/// Browsers drop tabs and line breaks inside a URL, so `/<tab>/evil.example` is another site to them.
#[tokio::test]
async fn sign_in_returns_only_to_this_site() {
    let app = &Site::new(1).await.copies[0];
    let mut wrong = vec![];
    for (return_to, allowed) in [
        ("/", true),
        ("/apps/ring?tab=reviews&sort=new#install", true),
        ("/search?q=voice%20calls", true),
        ("/search?q=caf\u{e9}", true),
        ("/search?next=https://evil.example/", true),
        ("", false),
        ("apps/ring", false),
        ("https://evil.example/", false),
        ("//evil.example/", false),
        ("///evil.example/", false),
        ("/\\evil.example/", false),
        ("/\t/evil.example/", false),
        ("\t//evil.example/", false),
        ("/\n/evil.example/", false),
        ("/\r/evil.example/", false),
        ("/apps\u{0}", false),
        ("/apps\u{b}", false),
        ("/apps\u{7f}", false),
        ("/apps\u{85}", false),
    ] {
        let query: String = url::form_urlencoded::byte_serialize(return_to.as_bytes()).collect();
        let path = format!("/v1/auth/login?return_to={query}");
        let r = send(app, "GET", &path, None, None, None, &[]).await;
        if r.status != if allowed { 303 } else { 400 } {
            // Where a browser would really go after sign-in.
            let page = url::Url::parse("https://apps.example.test/").unwrap();
            let lands = page.join(return_to).map(|url| url.to_string());
            wrong.push(format!(
                "{return_to:?}: {}, browser lands on {lands:?}",
                r.status
            ));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}
