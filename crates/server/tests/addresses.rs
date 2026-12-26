//! The store website and the backend live at different addresses, and Accounts
//! says who it is in its own configuration document.
mod common;
use axum::{Form, Json, Router, http::HeaderMap, routing::get, routing::post};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use common::*;
use ed25519_dalek::{Signer, SigningKey};
use serde_json::{Value, json};
use silicon_apps_server::{
    AppState, Shared,
    ratelimit::{ClientKey, PAGES_KEY_HEADER, VISITOR_HEADER},
    router,
};
use std::sync::{Arc, Mutex};

/// What the official Accounts calls itself, wherever its backend answers.
const ISSUER: &str = "https://accounts.example.test";

fn token(key: &SigningKey, issuer: &str) -> String {
    let header = URL_SAFE_NO_PAD.encode(br#"{"alg":"EdDSA","kid":"test-key","typ":"JWT"}"#);
    let expiry = chrono::Utc::now().timestamp() + 600;
    let claims = URL_SAFE_NO_PAD.encode(
        json!({"iss":issuer,"sub":"alice","aud":"silicon-apps","exp":expiry,"id":"c:alice","kind":"carbon"})
            .to_string(),
    );
    let message = format!("{header}.{claims}");
    let signature = URL_SAFE_NO_PAD.encode(key.sign(message.as_bytes()).to_bytes());
    format!("{message}.{signature}")
}

/// An Accounts backend whose issuer name and sign-in page are on its website.
/// Returns its address and every refresh token it was sent.
async fn accounts(key: &SigningKey) -> (String, Arc<Mutex<Vec<String>>>) {
    let x = URL_SAFE_NO_PAD.encode(key.verifying_key().to_bytes());
    let sent = Arc::new(Mutex::new(vec![]));
    let seen = sent.clone();
    let app = Router::new()
        .route(
            "/.well-known/openid-configuration",
            get(|| async {
                Json(json!({
                    "issuer": ISSUER,
                    "authorization_endpoint": format!("{ISSUER}/authorize"),
                    "token_endpoint": format!("{ISSUER}/v1/oauth/token"),
                    "jwks_uri": format!("{ISSUER}/.well-known/jwks.json"),
                }))
            }),
        )
        .route(
            "/.well-known/jwks.json",
            get(move || {
                let x = x.clone();
                async move {
                    Json(json!({"keys":[{"kty":"OKP","crv":"Ed25519","alg":"EdDSA","kid":"test-key","x":x}]}))
                }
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
            post(
                move |Form(form): Form<std::collections::HashMap<String, String>>| {
                    let seen = seen.clone();
                    async move {
                        seen.lock().unwrap().push(form["refresh_token"].clone());
                        Json(json!({"access_token":"unused","refresh_token":"next","expires_in":1800}))
                    }
                },
            ),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (base, sent)
}

fn split(dir: &std::path::Path, accounts_url: String) -> Shared {
    let mut cfg = config(dir);
    cfg.dev_auth = false;
    cfg.accounts_url = accounts_url;
    cfg.accounts_app_secret = Some("test-secret".into());
    cfg.public_url = "http://127.0.0.1:4311".into();
    cfg.pages_url = "http://127.0.0.1:4320".into();
    cfg.allowed_origins = vec!["http://127.0.0.1:4320".into()];
    AppState::new(cfg).unwrap()
}

#[tokio::test]
async fn sign_in_uses_the_accounts_page_and_returns_to_the_store_website() {
    let key = SigningKey::from_bytes(&[3; 32]);
    let dir = tempfile::tempdir().unwrap();
    let (backend, _) = accounts(&key).await;
    let app = router(split(dir.path(), backend));
    // However the request arrived, only the website is a return address.
    for host in ["127.0.0.1:4320", "127.0.0.1:4311", "attacker.example"] {
        let r = send(
            &app,
            "GET",
            "/v1/auth/login?return_to=%2F",
            None,
            None,
            None,
            &[("X-Forwarded-Host", host)],
        )
        .await;
        assert_eq!(r.status, 303, "{}", r.body);
        let url = url::Url::parse(r.headers["Location"].to_str().unwrap()).unwrap();
        assert!(
            url.as_str().starts_with(&format!("{ISSUER}/authorize?")),
            "{url}"
        );
        let redirect = url
            .query_pairs()
            .find(|(k, _)| k == "redirect_uri")
            .unwrap()
            .1
            .into_owned();
        assert_eq!(redirect, "http://127.0.0.1:4320/v1/auth/callback");
    }
    let r = send(&app, "GET", "/v1/capabilities", None, None, None, &[]).await;
    assert_eq!(r.body["auth"]["issuer"], ISSUER);
    assert_eq!(
        r.body["auth"]["browser_login"],
        "http://127.0.0.1:4320/sign-in"
    );
    assert_eq!(
        r.body["links"]["llms_txt"],
        "http://127.0.0.1:4320/llms.txt"
    );
    assert_eq!(
        r.body["links"]["openapi"],
        "http://127.0.0.1:4311/openapi.json"
    );
}

#[tokio::test]
async fn tokens_are_checked_against_the_name_accounts_publishes() {
    let key = SigningKey::from_bytes(&[4; 32]);
    let dir = tempfile::tempdir().unwrap();
    let (backend, _) = accounts(&key).await;
    let app = router(split(dir.path(), backend.clone()));
    let good = send(
        &app,
        "GET",
        "/v1/me",
        Some(&token(&key, ISSUER)),
        None,
        None,
        &[],
    )
    .await;
    assert_eq!(good.status, 200, "{}", good.body);
    // Its backend address is not its name.
    let other = send(
        &app,
        "GET",
        "/v1/me",
        Some(&token(&key, &backend)),
        None,
        None,
        &[],
    )
    .await;
    assert_eq!(other.status, 401, "{}", other.body);
}

#[tokio::test]
async fn a_saved_sign_in_from_another_accounts_is_over_and_never_sent() {
    let key = SigningKey::from_bytes(&[5; 32]);
    let dir = tempfile::tempdir().unwrap();
    let (backend, sent) = accounts(&key).await;
    let state = split(dir.path(), backend);
    for (id, issuer) in [("mine", ISSUER), ("theirs", "https://accounts.other.test")] {
        state
            .store
            .lock()
            .unwrap()
            .connection
            .execute(
                "INSERT INTO sessions(id,access_token,refresh_token,expires_at) VALUES(?1,?2,?1,0)",
                [id, &token(&key, issuer)],
            )
            .unwrap();
    }
    let app = router(state);
    let session = async |id: &str| {
        send(
            &app,
            "GET",
            "/v1/session",
            None,
            None,
            None,
            &[("Cookie", &format!("apps_session={id}"))],
        )
        .await
    };
    let theirs = session("theirs").await;
    assert_eq!(
        (theirs.status.as_u16(), &theirs.body["authenticated"]),
        (200, &Value::Bool(false))
    );
    assert!(sent.lock().unwrap().is_empty());
    session("mine").await;
    assert_eq!(
        sent.lock().unwrap().first().map(String::as_str),
        Some("mine")
    );
}

#[test]
fn only_the_websites_own_server_may_name_a_visitor() {
    let peer = Some("203.0.113.9:4000".parse().unwrap());
    let key = "0123456789abcdef0123456789abcdef"; // gitleaks:allow (made up)
    let client = |sent: Option<&str>, visitor: Option<&str>, configured: Option<&str>| {
        let mut headers = HeaderMap::new();
        if let Some(sent) = sent {
            headers.insert(PAGES_KEY_HEADER, sent.parse().unwrap());
        }
        if let Some(visitor) = visitor {
            headers.insert(VISITOR_HEADER, visitor.parse().unwrap());
        }
        ClientKey::from_request(&headers, peer, configured).0
    };
    let address = Some("ip:203.0.113.9".to_owned());
    assert_eq!(
        client(Some(key), Some("198.51.100.7"), Some(key)),
        Some("ip:198.51.100.7".into())
    );
    // The website's own reads, for nobody in particular, are not limited.
    assert_eq!(client(Some(key), None, Some(key)), None);
    assert_eq!(
        client(Some("wrong"), Some("198.51.100.7"), Some(key)),
        address
    );
    assert_eq!(client(None, Some("198.51.100.7"), Some(key)), address);
    assert_eq!(client(Some(key), Some("198.51.100.7"), None), address);
    assert_eq!(client(Some(""), None, None), address);
}

#[tokio::test]
async fn the_backend_hands_out_the_installers() {
    let (_dir, _state, app) = fresh();
    for (path, file) in [
        ("/install.sh", include_str!("../../../scripts/install.sh")),
        ("/install.ps1", include_str!("../../../scripts/install.ps1")),
    ] {
        let request = axum::http::Request::get(path)
            .body(axum::body::Body::empty())
            .unwrap();
        let response = tower::ServiceExt::oneshot(app.clone(), request)
            .await
            .unwrap();
        assert_eq!(response.status(), 200);
        assert_eq!(
            response.headers()["Content-Type"],
            "text/plain; charset=utf-8"
        );
        assert_eq!(response.headers()["Cache-Control"], "no-cache");
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        assert_eq!(body, file.as_bytes(), "{path}");
    }
}

#[test]
fn saved_links_follow_the_backends_to_their_own_addresses() {
    let (dir, state, _) = fresh();
    seed_app(&state, "alice", "ring", &[], "macos-aarch64", true);
    seed_app(&state, "alice", "plain", &[], "macos-aarch64", true);
    let media = "/v1/apps/ring/media/0123abcd";
    let old = "https://apps.teamofsilicons.com";
    let photo = "accounts.teamofsilicons.com/v1/photos/a?v=2";
    let outbox = |state: &Shared| -> u32 {
        let store = state.store.lock().unwrap();
        store
            .connection
            .query_row(
                "SELECT COUNT(*) FROM outbox WHERE kind='accounts.sync' AND json_extract(body,'$.app_id')='ring'",
                [],
                |row| row.get(0),
            )
            .unwrap()
    };
    {
        let store = state.store.lock().unwrap();
        let mut catalog = store.catalog().unwrap();
        let app = catalog.apps.get_mut("ring").unwrap();
        app.logo = format!("{old}{media}");
        app.banner = format!("{old}/app-logos/ring.png");
        app.carousel = vec![
            json!({"kind":"image","url":format!("{old}{media}")}),
            json!({"kind":"image","url":media}),
        ];
        app.links =
            json!({"website":old,"custom":[{"label":"API","url":format!("{old}/openapi.json")}]});
        app.interface_api_documentation_url = Some(format!("{old}/openapi.json"));
        app.authors[0].pfp_url = Some(format!("https://{photo}"));
        store
            .connection
            .execute(
                "UPDATE catalog SET document=?1 WHERE id=1",
                [serde_json::to_string(&catalog).unwrap()],
            )
            .unwrap();
    }
    let synced = outbox(&state);
    drop(state);

    let new = "https://backend.apps.teamofsilicons.com";
    let mut document = None;
    // The first start changes them, the next one finds nothing to do.
    for _ in 0..2 {
        let state = AppState::new(config(dir.path())).unwrap();
        assert_eq!(outbox(&state), synced + 1);
        let store = state.store.lock().unwrap();
        let app = store.app("ring").unwrap();
        assert_eq!(app.logo, format!("{new}{media}"));
        // Pages and their files stay where they are.
        assert_eq!(app.banner, format!("{old}/app-logos/ring.png"));
        assert_eq!(app.links["website"], old);
        assert_eq!(app.links["custom"][0]["url"], format!("{new}/openapi.json"));
        assert_eq!(app.carousel[0]["url"], format!("{new}{media}"));
        assert_eq!(app.carousel[1]["url"], media);
        assert_eq!(
            app.interface_api_documentation_url,
            Some(format!("{new}/openapi.json"))
        );
        assert_eq!(
            app.authors[0].pfp_url,
            Some(format!("https://backend.{photo}"))
        );
        let now = serde_json::to_value(store.catalog().unwrap()).unwrap();
        assert_eq!(document.get_or_insert(now.clone()), &now);
    }
}
