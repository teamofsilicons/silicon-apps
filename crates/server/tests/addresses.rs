//! The store website and the backend live at different addresses, and Accounts
//! says who it is in its own configuration document.
mod common;
use axum::{Form, Json, Router, http::HeaderMap, routing::get, routing::post};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use common::*;
use ed25519_dalek::{Signer, SigningKey};
use serde_json::{Value, json};
use silicon_apps_server::{
    Shared,
    ratelimit::{ClientKey, PAGES_KEY_HEADER, ProxyNetworks, VISITOR_HEADER},
    router,
};
use std::sync::{Arc, Mutex};

/// What the official Accounts calls itself, wherever its backend answers.
const ISSUER: &str = "https://accounts.example.test";

fn token(key: &SigningKey, issuer: &str) -> String {
    let header = URL_SAFE_NO_PAD.encode(br#"{"alg":"EdDSA","kid":"test-key","typ":"JWT"}"#);
    let expiry = chrono::Utc::now().timestamp() + 600;
    let claims = URL_SAFE_NO_PAD.encode(
        json!({"iss":issuer,"sub":"alice","aud":"silicon-apps","exp":expiry,"id":"c:alice","kind":"carbon","fid":"test-family","mid":"silicon-apps:alice"})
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

async fn split(dir: &std::path::Path, accounts_url: String) -> Shared {
    let mut cfg = config(dir);
    cfg.dev_auth = false;
    cfg.accounts_url = accounts_url;
    cfg.accounts_app_secret = Some("test-secret".into());
    cfg.public_url = "http://127.0.0.1:4311".into();
    cfg.pages_url = "http://127.0.0.1:4320".into();
    cfg.allowed_origins = vec!["http://127.0.0.1:4320".into()];
    open_state(cfg).await
}

#[tokio::test]
async fn sign_in_uses_the_accounts_page_and_returns_to_the_store_website() {
    let key = SigningKey::from_bytes(&[3; 32]);
    let dir = tempfile::tempdir().unwrap();
    let (backend, _) = accounts(&key).await;
    let app = router(split(dir.path(), backend).await);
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
    let app = router(split(dir.path(), backend.clone()).await);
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
    let state = split(dir.path(), backend).await;
    for (id, issuer) in [("mine", ISSUER), ("theirs", "https://accounts.other.test")] {
        sqlx::query(
            "INSERT INTO sessions(id,access_token,refresh_token,expires_at) VALUES($1,$2,$1,0)",
        )
        .bind(id)
        .bind(token(&key, issuer))
        .execute(&state.store.pool)
        .await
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
            &[("Cookie", &format!("silicon_apps_session={id}"))],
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
        let proxies = ProxyNetworks::parse("203.0.113.0/24").unwrap();
        let with_proxies = ClientKey::from_request(&headers, peer, configured, &proxies).0;
        let plain = ClientKey::from_request(&headers, peer, configured, &Default::default()).0;
        assert_eq!(plain, with_proxies);
        plain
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

#[test]
fn only_our_own_load_balancers_may_name_the_client_of_a_request() {
    let proxies = ProxyNetworks::parse("10.1.0.0/16, 10.2.0.0/16,fd00::/8").unwrap();
    let client = |peer: &str, forwarded: &[&[u8]]| {
        let mut headers = HeaderMap::new();
        for line in forwarded {
            headers.append(
                "X-Forwarded-For",
                axum::http::HeaderValue::from_bytes(line).unwrap(),
            );
        }
        let peer = Some(std::net::SocketAddr::new(peer.parse().unwrap(), 4000));
        ClientKey::from_request(&headers, peer, None, &proxies)
            .0
            .unwrap()
            .trim_start_matches("ip:")
            .to_owned()
    };
    let balancer = "10.1.2.3";
    assert_eq!(client(balancer, &[b"198.51.100.7"]), "198.51.100.7");
    // An address the client made up stands in front of its real one.
    assert_eq!(
        client(balancer, &[b"192.0.2.1, 198.51.100.7"]),
        "198.51.100.7"
    );
    assert_eq!(
        client(balancer, &[b"192.0.2.1", b"10.1.9.9 , 198.51.100.7"]),
        "198.51.100.7"
    );
    // So does anything else it sent, and that does not hide the real one.
    assert_eq!(
        client(balancer, &[b"\xff\xfe,,198.51.100.7"]),
        "198.51.100.7"
    );
    // Two proxies of ours in a row, in one header or in two.
    assert_eq!(
        client(balancer, &[b"192.0.2.1, 198.51.100.7, 10.2.0.8"]),
        "198.51.100.7"
    );
    assert_eq!(
        client(balancer, &[b"192.0.2.1, 198.51.100.7", b"10.2.0.8"]),
        "198.51.100.7"
    );
    // Nobody else can name somebody.
    assert_eq!(client("203.0.113.9", &[b"198.51.100.7"]), "203.0.113.9");
    assert_eq!(client("10.3.0.1", &[b"198.51.100.7"]), "10.3.0.1");
    // Without a usable address it is the peer.
    let unusable: [&[&[u8]]; 5] = [
        &[],
        &[b""],
        &[b"198.51.100.7, unknown"],
        &[b"198.51.100.7,"],
        &[b"10.2.0.8, 10.1.0.1"],
    ];
    for forwarded in unusable {
        assert_eq!(client(balancer, forwarded), balancer, "{forwarded:?}");
    }
    // The same address in its two forms is one client.
    assert_eq!(
        client("::ffff:10.1.2.3", &[b"::ffff:198.51.100.7"]),
        "198.51.100.7"
    );
    assert_eq!(client("::ffff:203.0.113.9", &[]), "203.0.113.9");
    assert_eq!(client("fd00::1", &[b"2001:db8::7, fd12::2"]), "2001:db8::7");
    // A local caller is believed as before.
    assert_eq!(client("127.0.0.1", &[b"198.51.100.7"]), "198.51.100.7");

    for wrong in ["10.0.0.0", "10.0.0.0/33", "ten", "::ffff:10.0.0.0/104"] {
        let error = ProxyNetworks::parse(&format!("10.1.0.0/16,{wrong}")).unwrap_err();
        assert!(error.message.contains(wrong), "{}", error.message);
    }
}

#[tokio::test]
async fn the_backend_hands_out_the_installers() {
    let (_dir, _state, app) = fresh().await;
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

/// The backends moved to addresses of their own. What is saved stays byte for
/// byte as it was, and every answer shows the address that works today.
#[tokio::test]
async fn saved_links_follow_the_backends_to_their_own_addresses() {
    let (dir, state, app) = fresh().await;
    seed_app(&state, "alice", "ring", &[], "macos-aarch64", true).await;
    seed_app(&state, "alice", "plain", &[], "macos-aarch64", true).await;
    let media =
        "/v1/apps/ring/media/0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
    let old = "https://apps.teamofsilicons.com";
    let new = "https://backend.apps.teamofsilicons.com";
    let photo = "accounts.teamofsilicons.com/v1/photos/a?v=2";
    let mut catalog = (*state.store.catalog().await.unwrap()).clone();
    for app in catalog.apps.values_mut() {
        // The name that the sign-in gives too, so that signing in has nothing to correct.
        app.authors[0].display_name = "c:alice".into();
        app.authors[0].pfp_url = Some(format!("https://{photo}"));
    }
    let ring = catalog.apps.get_mut("ring").unwrap();
    ring.logo = format!("{old}{media}");
    ring.banner = format!("{old}/app-logos/ring.png");
    ring.carousel = vec![
        json!({"kind":"image","url":format!("{old}{media}")}),
        json!({"kind":"image","url":media}),
    ];
    ring.links =
        json!({"website":old,"custom":[{"label":"API","url":format!("{old}/openapi.json")}]});
    ring.interface_api_documentation_url = Some(format!("{old}/openapi.json"));
    put_catalog(&state.store, serde_json::to_string(&catalog).unwrap()).await;
    let saved = document(&state.store).await;
    let saved_ring =
        |document: &str| serde_json::from_str::<Value>(document).unwrap()["apps"]["ring"].clone();

    let shows_new_links = |ring: &Value| {
        assert_eq!(ring["logo"], format!("{new}{media}"));
        // Pages and their files stay where they are.
        assert_eq!(ring["banner"], format!("{old}/app-logos/ring.png"));
        assert_eq!(ring["links"]["website"], old);
        assert_eq!(
            ring["links"]["custom"][0]["url"],
            format!("{new}/openapi.json")
        );
        assert_eq!(ring["carousel"][0]["url"], format!("{new}{media}"));
        assert_eq!(ring["carousel"][1]["url"], media);
        assert_eq!(
            ring["interface_api_documentation_url"],
            format!("{new}/openapi.json")
        );
        assert_eq!(
            ring["authors"][0]["pfp_url"],
            format!("https://backend.{photo}")
        );
    };
    let get = async |path: &str, token| send(&app, "GET", path, token, None, None, &[]).await.body;
    for token in [None, Some(ALICE)] {
        shows_new_links(&get("/v1/apps/ring", token).await);
        let list = get("/v1/apps", token).await;
        let items = list["items"].as_array().unwrap();
        shows_new_links(items.iter().find(|a| a["app_id"] == "ring").unwrap());
    }
    let author = get("/v1/authors/alice", None).await;
    assert_eq!(author["pfp_url"], format!("https://backend.{photo}"));
    assert_eq!(
        document(&state.store).await,
        saved,
        "reading changes nothing"
    );

    // Neither does another start, with `migrate` before it.
    drop(open_state(config(dir.path())).await);
    assert_eq!(document(&state.store).await, saved);

    // A change to one app leaves the others as they are.
    let change = async |id: &str, body: Value, key: &str| {
        let path = format!("/v1/apps/{id}");
        let r = send(
            &app,
            "PATCH",
            &path,
            Some(ALICE),
            Some(body),
            Some(key),
            &[],
        )
        .await;
        assert_eq!(r.status, 200, "{}", r.body);
        r
    };
    change("plain", json!({"tagline":"Another one"}), "change-plain").await;
    assert_eq!(
        saved_ring(&document(&state.store).await),
        saved_ring(&saved)
    );

    // Sending back what an answer showed, or the saved form, changes no link.
    let shown = get("/v1/apps/ring", Some(ALICE)).await;
    let links = |from: &Value| {
        let fields = [
            "logo",
            "banner",
            "carousel",
            "links",
            "interface_api_documentation_url",
        ];
        Value::Object(
            fields
                .map(|f| (f.to_owned(), from[f].clone()))
                .into_iter()
                .collect(),
        )
    };
    for (key, sent) in [("send-shown", &shown), ("send-saved", &saved_ring(&saved))] {
        let first = change("ring", links(sent), key).await;
        shows_new_links(&first.body);
        let again = change("ring", links(sent), key).await;
        assert_eq!(again.headers["Idempotent-Replayed"], "true");
        shows_new_links(&again.body);
        let now = saved_ring(&document(&state.store).await);
        assert_eq!(links(&now), links(&saved_ring(&saved)), "{key}");
        assert_eq!(now["authors"], saved_ring(&saved)["authors"]);
    }
    // A really new link is saved as it was sent.
    let fresh_logo =
        "/v1/apps/ring/media/4567cdef4567cdef4567cdef4567cdef4567cdef4567cdef4567cdef4567cdef";
    change("ring", json!({"logo":fresh_logo}), "new-logo").await;
    let now = saved_ring(&document(&state.store).await);
    assert_eq!(now["logo"], fresh_logo);
    assert_eq!(now["carousel"], saved_ring(&saved)["carousel"]);
}
