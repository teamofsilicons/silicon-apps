//! The store's pages use this backend from the browser, at its own address: signing in and out,
//! the session cookie both hosts receive, and who may read an answer with that cookie.
mod common;
use axum::{Json, Router, http::HeaderMap, routing::get, routing::post};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use common::*;
use ed25519_dalek::{Signer, SigningKey};
use serde_json::json;
use silicon_apps_server::{Shared, config::Config, router};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};

const STORE: &str = "https://apps.example.test";
const BACKEND: &str = "https://backend.apps.example.test";

/// What Accounts was asked, and how it answers.
#[derive(Default)]
struct Accounts {
    keys_read: AtomicUsize,
    kid: Mutex<String>,
    max_age: AtomicUsize,
    revoked: AtomicUsize,
    down: AtomicBool,
}
fn signed(kid: &str, issuer: &str) -> String {
    let part = |value: serde_json::Value| URL_SAFE_NO_PAD.encode(value.to_string());
    let expiry = chrono::Utc::now().timestamp() + 1800;
    let message = format!(
        "{}.{}",
        part(json!({"alg":"EdDSA","kid":kid,"typ":"JWT"})),
        part(
            json!({"iss":issuer,"sub":"alice","aud":"silicon-apps","exp":expiry,"id":"c:alice","kind":"carbon","fid":"family","mid":"silicon-apps:alice"})
        )
    );
    let signature = SigningKey::from_bytes(&[9; 32]).sign(message.as_bytes());
    format!("{message}.{}", URL_SAFE_NO_PAD.encode(signature.to_bytes()))
}
async fn accounts(max_age: usize) -> (String, Arc<Accounts>) {
    let state = Arc::new(Accounts::default());
    *state.kid.lock().unwrap() = "first".into();
    state.max_age.store(max_age, Ordering::SeqCst);
    let (keys, tokens, revoked) = (state.clone(), state.clone(), state.clone());
    let app = Router::new()
        .route("/.well-known/openid-configuration", get(openid))
        .route(
            "/.well-known/jwks.json",
            get(move || async move {
                keys.keys_read.fetch_add(1, Ordering::SeqCst);
                let x = SigningKey::from_bytes(&[9; 32]).verifying_key();
                let x = URL_SAFE_NO_PAD.encode(x.to_bytes());
                let kid = keys.kid.lock().unwrap().clone();
                let max_age = keys.max_age.load(Ordering::SeqCst);
                (
                    [("Cache-Control", format!("public, max-age={max_age}"))],
                    Json(json!({"keys":[{"kty":"OKP","crv":"Ed25519","alg":"EdDSA","kid":kid,"x":x}]})),
                )
            }),
        )
        .route(
            "/v1/userinfo",
            get(|| async {
                Json(json!({"uuid":"alice","kind":"carbon","id":"c:alice","display_name":"Alice"}))
            }),
        )
        .route(
            "/v1/oauth/token",
            post(move |headers: HeaderMap| async move {
                let issuer = format!("http://{}", headers["host"].to_str().unwrap());
                let kid = tokens.kid.lock().unwrap().clone();
                Json(json!({"access_token":signed(&kid, &issuer),"refresh_token":"refresh","token_type":"Bearer","expires_in":1800}))
            }),
        )
        .route(
            "/v1/oauth/revoke",
            post(move || async move {
                if revoked.down.load(Ordering::SeqCst) {
                    return axum::http::StatusCode::SERVICE_UNAVAILABLE;
                }
                revoked.revoked.fetch_add(1, Ordering::SeqCst);
                axum::http::StatusCode::OK
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (base, state)
}
/// The store and its backend at two addresses, as in production.
fn two_hosts(dir: &std::path::Path, accounts: String) -> Config {
    let mut cfg = config(dir);
    cfg.dev_auth = false;
    cfg.accounts_url = accounts;
    cfg.accounts_app_secret = Some("test-secret".into());
    cfg.public_url = BACKEND.into();
    cfg.pages_url = STORE.into();
    cfg.allowed_origins = vec![STORE.into(), "https://developers.example.test".into()];
    cfg.signing_keys = Some(silicon_apps_server::signing::generate("store-pages").0);
    cfg
}
fn set_cookies(r: &Response) -> Vec<String> {
    r.headers
        .get_all("Set-Cookie")
        .iter()
        .map(|value| value.to_str().unwrap().to_owned())
        .collect()
}
/// Sign in the way a browser does. Returns the answer that ends it.
async fn sign_in(app: &Router, return_to: &str, host: &str) -> Response {
    let query: String = url::form_urlencoded::byte_serialize(return_to.as_bytes()).collect();
    let started = send(
        app,
        "GET",
        &format!("/v1/auth/login?return_to={query}"),
        None,
        None,
        None,
        &[("Host", host)],
    )
    .await;
    assert_eq!(started.status, 303, "{}", started.body);
    let attempt = set_cookies(&started)[0].clone();
    // Only the backend reads this one, so it stays there.
    assert!(!attempt.contains("Domain"), "{attempt}");
    let pair = attempt.split(';').next().unwrap();
    let state = pair
        .trim_start_matches("apps_oauth_state_")
        .trim_end_matches("=1");
    let accounts = url::Url::parse(started.headers["Location"].to_str().unwrap()).unwrap();
    let back = accounts
        .query_pairs()
        .find(|(k, _)| k == "redirect_uri")
        .unwrap()
        .1;
    assert_eq!(back, format!("{STORE}/v1/auth/callback"));
    let path = format!("/v1/auth/callback?state={state}&code=c");
    send(app, "GET", &path, None, None, None, &[("Cookie", pair)]).await
}
async fn session(app: &Router, cookie: &str) -> Response {
    let cookie = [("Cookie", cookie), ("Origin", STORE)];
    send(app, "GET", "/v1/session", None, None, None, &cookie).await
}
async fn sign_out(app: &Router, cookie: &str, origin: Option<&str>, form: &str) -> Response {
    use http_body_util::BodyExt;
    use tower::ServiceExt;
    let mut request = axum::http::Request::post("/v1/auth/logout")
        .header("Content-Type", "application/x-www-form-urlencoded")
        .header("Cookie", cookie);
    if let Some(origin) = origin {
        request = request.header("Origin", origin);
    }
    let request = request
        .body(axum::body::Body::from(form.to_owned()))
        .unwrap();
    let response = app.clone().oneshot(request).await.unwrap();
    let (status, headers) = (response.status(), response.headers().clone());
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    Response {
        status,
        headers,
        body: serde_json::from_slice(&bytes).unwrap_or_default(),
    }
}
async fn sessions(state: &Shared) -> i64 {
    one(&state.store, "SELECT COUNT(*) FROM sessions").await
}

#[tokio::test]
async fn signing_in_ends_on_the_store_with_a_cookie_that_both_hosts_receive() {
    let dir = tempfile::tempdir().unwrap();
    let (address, _) = accounts(0).await;
    let app = router(open_state(two_hosts(dir.path(), address)).await);
    // Straight at the backend, and through the store's address as the earlier website does.
    for host in ["backend.apps.example.test", "apps.example.test"] {
        for (return_to, page) in [
            (
                "/apps/ring?tab=reviews#install",
                "/apps/ring?tab=reviews#install",
            ),
            ("/", "/"),
            ("/?q=caf\u{e9}", "/?q=caf%C3%A9"),
        ] {
            let done = sign_in(&app, return_to, host).await;
            assert_eq!(done.status, 303, "{}", done.body);
            assert_eq!(done.headers["Location"], format!("{STORE}{page}"));
            let cookies = set_cookies(&done);
            let (name, rest) = cookies[0].split_once('=').unwrap();
            assert_eq!(name, "silicon_apps_session");
            let (id, attributes) = rest.split_once("; ").unwrap();
            assert!(id.len() >= 32);
            assert_eq!(
                attributes,
                "Path=/; HttpOnly; SameSite=Lax; Max-Age=2592000; Domain=apps.example.test; Secure"
            );
            // For the earlier website, on one host only.
            assert_eq!(
                cookies[1],
                format!(
                    "apps_session={id}; Path=/; HttpOnly; SameSite=Lax; Max-Age=2592000; Secure"
                )
            );
            for name in ["silicon_apps_session", "apps_session"] {
                let r = session(&app, &format!("{name}={id}")).await;
                assert_eq!(r.body["authenticated"], true, "{name}: {}", r.body);
            }
        }
    }
}

#[test]
fn the_cookie_belongs_to_the_store_only_when_the_backend_is_below_it() {
    let mut cfg = Config::from_lookup(|name| match name {
        "DATABASE_URL" => Some("postgres://127.0.0.1/apps".into()),
        "APPS_FILES_DIR" => Some(".data/files".into()),
        _ => None,
    })
    .unwrap();
    for (store, backend, domain) in [
        (STORE, BACKEND, Some("apps.example.test")),
        (
            "https://apps.teamofsilicons.com",
            "https://backend.apps.teamofsilicons.com",
            Some("apps.teamofsilicons.com"),
        ),
        // One host, whatever the ports: nothing to share.
        ("http://127.0.0.1:4311", "http://127.0.0.1:4310", None),
        ("http://localhost:4311", "http://localhost:4310", None),
        (
            "http://localhost:4311",
            "http://backend.localhost:4310",
            None,
        ),
        (
            "https://apps.example.test",
            "https://apps.example.test",
            None,
        ),
        // Never a host above the store's, nor one that only ends the same.
        (
            "https://apps.example.test",
            "https://api.example.test",
            None,
        ),
        (
            "https://apps.example.test",
            "https://myapps.example.test",
            None,
        ),
        ("https://apps.example.test", "https://example.test", None),
    ] {
        (cfg.pages_url, cfg.public_url) = (store.into(), backend.into());
        assert_eq!(cfg.session_domain().as_deref(), domain, "{store} {backend}");
    }
}

#[tokio::test]
async fn sign_out_is_a_form_of_the_store_and_always_ends_the_session() {
    let dir = tempfile::tempdir().unwrap();
    let (address, asked) = accounts(0).await;
    let state = open_state(two_hosts(dir.path(), address)).await;
    let app = router(state.clone());
    let signed_in = async || {
        let done = sign_in(&app, "/", "backend.apps.example.test").await;
        let cookie = set_cookies(&done)[0].clone();
        cookie.split(';').next().unwrap().to_owned()
    };
    let cookie = signed_in().await;
    // Only the store may end it.
    for origin in [
        None,
        Some("null"),
        Some("https://evil.example"),
        Some(BACKEND),
        Some("https://apps.example.test.evil.example"),
    ] {
        let r = sign_out(&app, &cookie, origin, "return_to=%2F").await;
        assert_eq!(r.status, 403, "{origin:?}");
        assert_eq!(r.body["error"]["code"], "origin_mismatch");
        assert!(set_cookies(&r).is_empty());
    }
    assert_eq!(sessions(&state).await, 1);

    let r = sign_out(
        &app,
        &cookie,
        Some(STORE),
        "return_to=%2Fapps%2Fring%3Fa%3D1",
    )
    .await;
    assert_eq!(r.status, 303, "{}", r.body);
    assert_eq!(r.headers["Location"], format!("{STORE}/apps/ring?a=1"));
    assert_eq!(
        set_cookies(&r),
        [
            "silicon_apps_session=; Path=/; HttpOnly; SameSite=Lax; Max-Age=0; Domain=apps.example.test; Secure",
            "apps_session=; Path=/; HttpOnly; SameSite=Lax; Max-Age=0; Secure",
        ]
    );
    assert_eq!(asked.revoked.load(Ordering::SeqCst), 1);
    assert_eq!(sessions(&state).await, 0);
    assert_eq!(session(&app, &cookie).await.body["authenticated"], false);

    // Accounts does not answer: this browser is signed out all the same. And a form never
    // sends anybody to another site.
    asked.down.store(true, Ordering::SeqCst);
    for wrong in ["https%3A%2F%2Fevil.example", "%2F%2Fevil.example", ""] {
        let cookie = signed_in().await;
        let r = sign_out(&app, &cookie, Some(STORE), &format!("return_to={wrong}")).await;
        assert_eq!(r.status, 303, "{}", r.body);
        assert_eq!(r.headers["Location"], format!("{STORE}/"));
        assert_eq!(sessions(&state).await, 0);
    }
}

#[tokio::test]
async fn only_the_store_may_read_answers_with_the_visitors_cookie() {
    let dir = tempfile::tempdir().unwrap();
    let (address, _) = accounts(0).await;
    let mut cfg = two_hosts(dir.path(), address);
    cfg.rate_limit_reads_per_minute = 40;
    let app = router(open_state(cfg).await);
    let ask = async |method: &str, path: &str, origin: Option<&str>, more: &[(&str, &str)]| {
        let mut headers = more.to_vec();
        headers.extend(origin.map(|origin| ("Origin", origin)));
        send(&app, method, path, None, None, None, &headers).await
    };
    let varies = |r: &Response| {
        r.headers.get_all("Vary").iter().any(|value| {
            let value = value.to_str().unwrap();
            value.split(',').any(|name| name.trim() == "Origin")
        })
    };
    let readable = |r: &Response| {
        assert_eq!(r.headers["Access-Control-Allow-Origin"], STORE);
        assert_eq!(r.headers["Access-Control-Allow-Credentials"], "true");
        assert!(varies(r));
    };
    // Every kind of answer: what is there, what needs a sign-in, what is not there, a wrong request.
    let answers = [
        ("/v1/apps", 200),
        ("/v1/session", 200),
        ("/v1/events/stream", 401),
        ("/v1/apps/nothing", 404),
        ("/v1/no/such/route", 404),
        ("/v1/apps?limit=x", 400),
    ];
    for (path, status) in answers {
        let r = ask("GET", path, Some(STORE), &[]).await;
        assert_eq!(r.status, status, "{path}: {}", r.body);
        readable(&r);
    }
    readable(
        &ask(
            "GET",
            "/v1/apps",
            Some(STORE),
            &[("Apps-Version", "1999-01-01")],
        )
        .await,
    );
    for origin in [
        None,
        Some("null"),
        Some("https://evil.example"),
        Some("http://apps.example.test"),
        Some("https://apps.example.test:8443"),
        Some("https://apps.example.test.evil.example"),
        Some("https://evilapps.example.test"),
        Some("https://x.apps.example.test"),
        Some("https://apps.example.test/"),
        Some("HTTPS://APPS.EXAMPLE.TEST"),
        Some(BACKEND),
        // It may write, but nothing of it reads this API from a browser.
        Some("https://developers.example.test"),
    ] {
        let r = ask("GET", "/v1/session", origin, &[]).await;
        assert_eq!(r.status, 200);
        for name in [
            "Access-Control-Allow-Origin",
            "Access-Control-Allow-Credentials",
        ] {
            assert!(!r.headers.contains_key(name), "{origin:?} {name}");
        }
        assert!(varies(&r), "{origin:?}");
        let question = [("Access-Control-Request-Method", "POST")];
        let r = ask("OPTIONS", "/v1/apps", origin, &question).await;
        assert!(!r.headers.contains_key("Access-Control-Allow-Origin"));
        assert!(varies(&r), "{origin:?}");
    }
    // The question a browser asks before a request that is not plain.
    let question = [
        ("Access-Control-Request-Method", "PATCH"),
        ("Access-Control-Request-Headers", "content-type"),
    ];
    let r = ask("OPTIONS", "/v1/apps/ring", Some(STORE), &question).await;
    assert_eq!(r.status, 204);
    readable(&r);
    assert_eq!(r.headers["Access-Control-Allow-Methods"], "GET");
    assert_eq!(r.headers["Access-Control-Max-Age"], "7200");
    assert!(!r.headers.contains_key("Access-Control-Allow-Headers"));
    // Public documents stay readable for everybody, and never with a cookie.
    let r = ask("GET", "/v1/openapi.json", Some("https://evil.example"), &[]).await;
    assert_eq!(r.headers["Access-Control-Allow-Origin"], "*");
    assert!(!r.headers.contains_key("Access-Control-Allow-Credentials"));
    // A refusal for too many requests is readable too.
    let mut last = ask("GET", "/v1/apps", Some(STORE), &[]).await;
    for _ in 0..45 {
        last = ask("GET", "/v1/apps", Some(STORE), &[]).await;
    }
    assert_eq!(last.status, 429);
    readable(&last);
}

#[tokio::test]
async fn the_keys_of_accounts_are_read_again_only_when_they_ran_out_or_changed() {
    for (max_age, reads) in [(300, 1), (0, 4)] {
        let dir = tempfile::tempdir().unwrap();
        let (address, asked) = accounts(max_age).await;
        let state = open_state(two_hosts(dir.path(), address.clone())).await;
        let app = router(state);
        let who =
            async |token: String| send(&app, "GET", "/v1/me", Some(&token), None, None, &[]).await;
        for _ in 0..4 {
            let r = who(signed("first", &address)).await;
            assert_eq!(r.status, 200, "{}", r.body);
        }
        assert_eq!(asked.keys_read.load(Ordering::SeqCst), reads, "{max_age}");
        // A new key counts at once, and one that nobody published never does.
        *asked.kid.lock().unwrap() = "second".into();
        assert_eq!(who(signed("second", &address)).await.status, 200);
        assert_eq!(asked.keys_read.load(Ordering::SeqCst), reads + 1);
        assert_eq!(who(signed("invented", &address)).await.status, 401);
    }
}

#[tokio::test]
async fn health_says_no_more_than_healthz() {
    let (_dir, _state, app) = fresh().await;
    for path in ["/health", "/healthz"] {
        let r = send(&app, "GET", path, None, None, None, &[]).await;
        assert_eq!((r.status.as_u16(), r.body), (200, json!({"status":"ok"})));
    }
}
