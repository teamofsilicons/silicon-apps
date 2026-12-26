use axum::{
    Json, Router,
    body::Body,
    http::{Request, StatusCode},
    routing::get,
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use ed25519_dalek::{Signer, SigningKey};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use silicon_apps_server::{
    AppState,
    config::Config,
    model::*,
    router,
    store::{Mutation, Prepared, hash},
};
use tower::ServiceExt;
/// The document Silicon Accounts publishes about itself, with this stand-in's
/// own address as its issuer name and sign-in page.
async fn openid(headers: axum::http::HeaderMap) -> Json<Value> {
    let base = format!("http://{}", headers["host"].to_str().unwrap());
    Json(json!({
        "issuer": base,
        "authorization_endpoint": format!("{base}/authorize"),
        "token_endpoint": format!("{base}/v1/oauth/token"),
        "jwks_uri": format!("{base}/.well-known/jwks.json"),
    }))
}
async fn openid_only() -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let app = Router::new().route("/.well-known/openid-configuration", get(openid));
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    base
}
fn config(dir: &std::path::Path) -> Config {
    Config {
        bind: "127.0.0.1:0".parse().unwrap(),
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
        signing_keys: None,
        revoked_signing_keys: vec![],
    }
}
async fn call(
    app: &Router,
    method: &str,
    path: &str,
    token: Option<&str>,
    body: Value,
    key: Option<&str>,
) -> (StatusCode, Value) {
    let mut b = Request::builder()
        .method(method)
        .uri(path)
        .header("Content-Type", "application/json");
    if let Some(t) = token {
        b = b.header("Authorization", format!("Bearer {t}"));
    }
    if let Some(k) = key {
        b = b.header("Idempotency-Key", k);
    }
    let response = app
        .clone()
        .oneshot(b.body(Body::from(body.to_string())).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap_or_default())
}
fn signed(key: &SigningKey, issuer: &str, aud: &str, expiry: i64) -> String {
    let header = URL_SAFE_NO_PAD.encode(br#"{"alg":"EdDSA","kid":"test-key","typ":"JWT"}"#);
    let body = URL_SAFE_NO_PAD.encode(
        json!({"iss":issuer,"sub":"alice","aud":aud,"exp":expiry,"id":"c:alice","kind":"carbon","fid":"test-family","mid":format!("{aud}:alice")})
            .to_string(),
    );
    let data = format!("{header}.{body}");
    let signature = key.sign(data.as_bytes());
    format!("{data}.{}", URL_SAFE_NO_PAD.encode(signature.to_bytes()))
}
#[tokio::test]
async fn built_in_account_service_ids_are_unavailable_and_cannot_be_created() {
    let dir = tempfile::tempdir().unwrap();
    let state = AppState::new(config(dir.path())).unwrap();
    let app = router(state.clone());
    for id in ["accounts", "silicon-accounts", "developer"] {
        let (status, body) = call(
            &app,
            "GET",
            &format!("/v1/apps/availability/{id}"),
            None,
            json!({}),
            None,
        )
        .await;
        assert_eq!(status, 200);
        assert_eq!(body["available"], false);
        let (status, body) = call(
            &app,
            "POST",
            "/v1/apps",
            Some("dev:alice:c:alice"),
            json!({"app_id":id,"name":"Reserved"}),
            Some(&format!("create-{id}")),
        )
        .await;
        assert_eq!(status, 409, "{body}");
    }
    let store = state.store.lock().unwrap();
    assert!(store.catalog().unwrap().apps.is_empty());
    let pending: i64 = store
        .connection
        .query_row("SELECT COUNT(*) FROM pending_secrets", [], |r| r.get(0))
        .unwrap();
    assert_eq!(pending, 0);
}
#[tokio::test]
async fn production_auth_verifies_signature_issuer_audience_expiry_and_active_account() {
    let key = SigningKey::from_bytes(&[7u8; 32]);
    let x = URL_SAFE_NO_PAD.encode(key.verifying_key().to_bytes());
    let provider=Router::new().route("/.well-known/openid-configuration",get(openid)).route("/.well-known/jwks.json",get(move||{let x=x.clone();async move{Json(json!({"keys":[{"kty":"OKP","crv":"Ed25519","alg":"EdDSA","kid":"test-key","x":x}]}))}})).route("/v1/userinfo",get(||async{Json(json!({"uuid":"alice","kind":"carbon","id":"c:renamed","display_name":"Alice","pfp_url":"https://accounts.example/v1/photos/alice","email":"alice@example.com","email_verified":true,"verified_emails":["alice@example.com","alice@secondary.example"]}))}));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let issuer = format!("http://{}", listener.local_addr().unwrap());
    let task = tokio::spawn(async move { axum::serve(listener, provider).await.unwrap() });
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = config(dir.path());
    cfg.dev_auth = false;
    cfg.accounts_url = issuer.clone();
    let app = router(AppState::new(cfg).unwrap());
    let now = chrono::Utc::now().timestamp();
    let token = signed(&key, &issuer, "silicon-apps", now + 600);
    let (status, body) = call(&app, "GET", "/v1/me", Some(&token), json!({}), None).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["id"], "c:renamed");
    assert_eq!(body["pfp_url"], "https://accounts.example/v1/photos/alice");
    let (status, session) = call(&app, "GET", "/v1/session", Some(&token), json!({}), None).await;
    assert_eq!(status, 200, "{session}");
    assert_eq!(
        session["account"]["pfp_url"],
        "https://accounts.example/v1/photos/alice"
    );
    assert_eq!(
        body["verified_emails"],
        json!(["alice@example.com", "alice@secondary.example"])
    );
    for bad in [
        signed(&key, &issuer, "silicon-accounts", now + 600),
        signed(&key, "https://forged.example", "silicon-apps", now + 600),
        signed(&key, &issuer, "silicon-apps", now - 300),
        signed(
            &SigningKey::from_bytes(&[8u8; 32]),
            &issuer,
            "silicon-apps",
            now + 600,
        ),
        "dev:alice:c:alice".into(),
    ] {
        let (status, body) = call(&app, "GET", "/v1/me", Some(&bad), json!({}), None).await;
        assert_eq!(status, 401, "{body}");
    }
    task.abort();
}
#[tokio::test]
async fn developer_portal_tokens_manage_owned_apps_but_not_store_actions_or_other_authors() {
    use axum::response::IntoResponse;
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };
    let active = Arc::new(AtomicBool::new(true));
    let current = active.clone();
    let mismatched_profile = Arc::new(AtomicBool::new(false));
    let mismatched = mismatched_profile.clone();
    let key = SigningKey::from_bytes(&[9u8; 32]);
    let x = URL_SAFE_NO_PAD.encode(key.verifying_key().to_bytes());
    let provider = Router::new()
        .route("/.well-known/openid-configuration", get(openid))
        .route("/.well-known/jwks.json", get(move || {let x=x.clone();async move {Json(json!({"keys":[{"kty":"OKP","crv":"Ed25519","alg":"EdDSA","kid":"test-key","x":x}]}))}}))
        .route("/v1/userinfo", get(move || {let active=current.clone();async move {
            if !active.load(Ordering::SeqCst) {
                return (StatusCode::UNAUTHORIZED, Json(json!({"error":{"code":"invalid_token","message":"Token family revoked"}}))).into_response();
            }
            Json(json!({"uuid":"alice","kind":"carbon","id":"c:alice","display_name":"Alice"})).into_response()
        }}))
        .route("/v1/me", get(move || {let mismatched=mismatched.clone();async move {
            Json(json!({"uuid":if mismatched.load(Ordering::SeqCst) {"bob"} else {"alice"},"kind":"carbon","id":"c:alice","emails":[{"email":"alice@secondary.example","verified_at":"2026-10-08T00:00:00Z"},{"email":"unverified@example.com"}]}))
        }}))
        .route("/v1/internal/apps", get(|| async {Json(json!({"apps":[]}))}))
        .route("/v1/internal/apps/sync", axum::routing::post(|| async {Json(json!({"status":"ok"}))}));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let issuer = format!("http://{}", listener.local_addr().unwrap());
    let task = tokio::spawn(async move { axum::serve(listener, provider).await.unwrap() });
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = config(dir.path());
    cfg.dev_auth = false;
    cfg.accounts_url = issuer.clone();
    cfg.accounts_service_token = Some("test-service-token".into());
    let state = AppState::new(cfg).unwrap();
    seed_private(&state);
    {
        let store = state.store.lock().unwrap();
        let mut catalog = store.catalog().unwrap();
        for (id, to) in [
            ("secondary-invite", "alice@secondary.example"),
            ("unverified-invite", "unverified@example.com"),
        ] {
            catalog.invites.push(Invite {
                id: id.into(),
                app_id: "secret-app".into(),
                to: to.into(),
                account_uuid: None,
                status: "pending".into(),
                created_at: now(),
            });
        }
        store
            .connection
            .execute(
                "UPDATE catalog SET document=?1 WHERE id=1",
                [serde_json::to_string(&catalog).unwrap()],
            )
            .unwrap();
    }
    let app = router(state.clone());
    let now = chrono::Utc::now().timestamp();
    let token = signed(&key, &issuer, "developer", now + 600);
    for path in [
        "/v1/me",
        "/v1/session",
        "/v1/apps?mine=true",
        "/v1/apps/secret-app",
        "/v1/apps/secret-app/history",
    ] {
        let (status, body) = call(&app, "GET", path, Some(&token), json!({}), None).await;
        assert_eq!(status, 200, "{path}: {body}");
    }
    let (status, body) = call(&app, "GET", "/v1/me", Some(&token), json!({}), None).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["verified_emails"], json!(["alice@secondary.example"]));
    let (status, body) = call(&app, "GET", "/v1/invites", Some(&token), json!({}), None).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["items"].as_array().unwrap().len(), 1);
    assert_eq!(body["items"][0]["id"], "secondary-invite");
    mismatched_profile.store(true, Ordering::SeqCst);
    let (status, body) = call(&app, "GET", "/v1/invites", Some(&token), json!({}), None).await;
    assert_eq!(status, 401, "{body}");
    mismatched_profile.store(false, Ordering::SeqCst);
    let (status, body) = call(
        &app,
        "PATCH",
        "/v1/apps/secret-app",
        Some(&token),
        json!({"name":"Managed in common portal"}),
        Some("developer-update"),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["name"], "Managed in common portal");
    let (status, body) = call(
        &app,
        "POST",
        "/v1/apps",
        Some(&token),
        json!({"app_id":"portal-app","name":"Portal App"}),
        Some("developer-create"),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["app"]["authors"][0]["uuid"], "alice");
    for (method, path) in [
        ("PUT", "/v1/apps/secret-app/review"),
        ("DELETE", "/v1/apps/secret-app/review"),
        ("POST", "/v1/apps/secret-app/installs"),
        ("POST", "/v1/reports"),
        ("POST", "/v1/platforms"),
        ("GET", "/v1/apps/secret-app/resolve"),
    ] {
        let (status, body) = call(
            &app,
            method,
            path,
            Some(&token),
            json!({}),
            Some("forbidden-developer"),
        )
        .await;
        assert_eq!(status, 401, "{method} {path}: {body}");
    }
    // A path outside the route table is refused before any credential is read.
    let (status, body) = call(
        &app,
        "POST",
        "/v1/apps/secret-app/publish/extra",
        Some(&token),
        json!({}),
        Some("forbidden-developer"),
    )
    .await;
    assert_eq!(status, 404, "{body}");
    for bad in [
        signed(&key, &issuer, "silicon-accounts", now + 600),
        signed(&key, &issuer, "other", now + 600),
        signed(&key, &issuer, "developer", now - 300),
        signed(
            &SigningKey::from_bytes(&[8; 32]),
            &issuer,
            "developer",
            now + 600,
        ),
    ] {
        let (status, body) = call(
            &app,
            "GET",
            "/v1/apps?mine=true",
            Some(&bad),
            json!({}),
            None,
        )
        .await;
        assert_eq!(status, 401, "{body}");
    }
    // A correctly signed token still needs a live, active token family.
    active.store(false, Ordering::SeqCst);
    let (status, body) = call(
        &app,
        "PATCH",
        "/v1/apps/secret-app",
        Some(&token),
        json!({"name":"Revoked"}),
        Some("developer-revoked"),
    )
    .await;
    assert_eq!(status, 401, "{body}");
    active.store(true, Ordering::SeqCst);
    // The audience bridge does not grant any author capability on another app.
    {
        let store = state.store.lock().unwrap();
        let mut catalog = store.catalog().unwrap();
        let other = catalog.apps.get_mut("secret-app").unwrap();
        other.authors[0].uuid = "bob".into();
        other.admin_uuid = "bob".into();
        store
            .connection
            .execute(
                "UPDATE catalog SET document=?1 WHERE id=1",
                [serde_json::to_string(&catalog).unwrap()],
            )
            .unwrap();
    }
    let (status, body) = call(
        &app,
        "PATCH",
        "/v1/apps/secret-app",
        Some(&token),
        json!({"name":"Not mine"}),
        Some("developer-not-owner"),
    )
    .await;
    assert_eq!(status, 403, "{body}");
    let (status, body) = call(
        &app,
        "GET",
        "/v1/apps/secret-app/history",
        Some(&token),
        json!({}),
        None,
    )
    .await;
    assert_eq!(status, 404, "{body}");
    task.abort();
}
#[tokio::test]
async fn author_refresh_recovers_photos_without_login_and_respects_profile_consent() {
    use axum::response::IntoResponse;
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    let mode = Arc::new(AtomicUsize::new(0));
    let profile_mode = mode.clone();
    let lookups = Arc::new(AtomicUsize::new(0));
    let lookup_count = lookups.clone();
    let lookup_mode = mode.clone();
    let provider = Router::new()
        .route("/v1/apps/silicon-apps/users/alice", get(move || {
            let mode = profile_mode.clone();
            async move {
                let mode = mode.load(Ordering::SeqCst);
                if matches!(mode, 1 | 7) {
                    return StatusCode::NOT_FOUND.into_response();
                }
                let mut user = json!({"uuid":"alice","id":"c:renamed","display_name":if mode == 2 { "" } else { "Alice Current" },"status":"active"});
                match mode {
                    0 => user["pfp_url"] = json!("https://accounts.example/v1/photos/first"),
                    3 => user["pfp_url"] = json!("https://accounts.example/v1/photos/second"),
                    4 => user["pfp_url"] = json!(""),
                    5 | 8 => user["pfp_url"] = json!("https://accounts.example/v1/photos/third"),
                    6 | 9 => {
                        user["status"] = json!(if mode == 6 { "access_removed" } else { "deleted" });
                        user["pfp_url"] = json!("https://accounts.example/private-withheld-photo");
                    }
                    _ => {}
                }
                Json(json!({"user":user})).into_response()
            }
        }))
        .route("/v1/accounts/alice", get(move || {
            let calls = lookup_count.clone();
            let mode = lookup_mode.clone();
            async move {
                calls.fetch_add(1, Ordering::SeqCst);
                if mode.load(Ordering::SeqCst) == 9 {
                    return StatusCode::NOT_FOUND.into_response();
                }
                // App lookups do not grant photos. Even an unexpected field must
                // not undo the app-user consent boundary.
                Json(json!({"uuid":"alice","kind":"carbon","id":"c:fallback","pfp_url":"https://accounts.example/unauthorized-lookup-photo"})).into_response()
            }
        }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let task = tokio::spawn(async move { axum::serve(listener, provider).await.unwrap() });
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = config(dir.path());
    cfg.dev_auth = false;
    cfg.accounts_url = url;
    cfg.accounts_app_secret = Some("test-app-secret".into());
    let state = AppState::new(cfg).unwrap();
    seed_private(&state);
    {
        let store = state.store.lock().unwrap();
        let mut catalog = store.catalog().unwrap();
        catalog.apps.get_mut("secret-app").unwrap().visibility = "public".into();
        catalog.invites.push(Invite {
            id: "rename-invite".into(),
            app_id: "secret-app".into(),
            to: "c:alice".into(),
            account_uuid: Some("alice".into()),
            status: "pending".into(),
            created_at: now(),
        });
        let mut legacy = serde_json::to_value(&catalog).unwrap();
        legacy["apps"]["secret-app"]["authors"][0]
            .as_object_mut()
            .unwrap()
            .remove("pfp_url");
        store
            .connection
            .execute(
                "UPDATE catalog SET document=?1 WHERE id=1",
                [legacy.to_string()],
            )
            .unwrap();
    }
    let app = router(state.clone());
    for (step, expected_id, expected_photo, expected_lookups) in [
        (
            0,
            "c:renamed",
            Some("https://accounts.example/v1/photos/first"),
            0,
        ),
        (
            1,
            "c:fallback",
            Some("https://accounts.example/v1/photos/first"),
            1,
        ),
        (
            2,
            "c:renamed",
            Some("https://accounts.example/v1/photos/first"),
            1,
        ),
        (
            3,
            "c:renamed",
            Some("https://accounts.example/v1/photos/second"),
            1,
        ),
        (4, "c:renamed", None, 1),
        (
            5,
            "c:renamed",
            Some("https://accounts.example/v1/photos/third"),
            1,
        ),
        (6, "c:fallback", None, 2),
        (7, "c:fallback", None, 3),
        (
            8,
            "c:renamed",
            Some("https://accounts.example/v1/photos/third"),
            3,
        ),
        (9, "c:renamed", None, 4),
    ] {
        mode.store(step, Ordering::SeqCst);
        // Advance the existing bounded cache without sleeping or signing in.
        for (when, _) in state.identity_cache.lock().unwrap().values_mut() {
            *when = std::time::Instant::now() - std::time::Duration::from_secs(301);
        }
        let (status, first_profile) =
            call(&app, "GET", "/v1/authors/alice", None, json!({}), None).await;
        assert_eq!(status, 200, "{first_profile}");
        assert_eq!(
            first_profile["pfp_url"],
            json!(expected_photo),
            "step {step}"
        );
        assert_eq!(
            first_profile["items"][0]["authors"][0]["pfp_url"],
            json!(expected_photo),
            "step {step}"
        );
        let (status, body) = call(&app, "GET", "/v1/apps/secret-app", None, json!({}), None).await;
        assert_eq!(status, 200, "{body}");
        let author = &body["authors"][0];
        assert_eq!(author["id"], expected_id);
        assert_eq!(author["display_name"], "Alice Current");
        assert_eq!(author["pfp_url"], json!(expected_photo), "step {step}");
        assert!(author.get("authors").is_none());
        assert!(author.get("items").is_none());
        let (status, profile) = call(&app, "GET", "/v1/authors/alice", None, json!({}), None).await;
        assert_eq!(status, 200, "{profile}");
        assert_eq!(profile["uuid"], "alice");
        assert_eq!(profile["id"], expected_id);
        assert_eq!(profile["display_name"], "Alice Current");
        assert_eq!(profile["pfp_url"], json!(expected_photo));
        assert_eq!(profile["total"], 1);
        assert_eq!(profile["items"][0]["authors"][0]["id"], expected_id);

        let stored = state.store.lock().unwrap().app("secret-app").unwrap();
        assert_eq!(stored.authors[0].display_name, "Alice Current");
        assert_eq!(stored.authors[0].pfp_url.as_deref(), expected_photo);
        assert_eq!(stored.authors[0].id, expected_id);
        assert_eq!(
            state.store.lock().unwrap().catalog().unwrap().invites[0].to,
            expected_id
        );
        assert_eq!(lookups.load(Ordering::SeqCst), expected_lookups);
    }
    task.abort();
}
#[tokio::test]
async fn malformed_routes_are_rejected_before_contacting_accounts_or_creating_history() {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    let calls = Arc::new(AtomicUsize::new(0));
    let count = calls.clone();
    let provider = Router::new().fallback(move || {
        let count = count.clone();
        async move {
            count.fetch_add(1, Ordering::SeqCst);
            Json(json!({"secret":"whsec_should-never-be-created"}))
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = config(dir.path());
    cfg.accounts_url = format!("http://{}", listener.local_addr().unwrap());
    let task = tokio::spawn(async move { axum::serve(listener, provider).await.unwrap() });
    let state = AppState::new(cfg).unwrap();
    seed_private(&state);
    let before = state
        .store
        .lock()
        .unwrap()
        .app("secret-app")
        .unwrap()
        .history
        .len();
    let app = router(state.clone());
    for (method, path) in [
        ("DELETE", "/v1/apps/secret-app/webhook/rotate"),
        ("POST", "/v1/apps/secret-app/webhook"),
        ("PUT", "/v1/apps/secret-app/webhook/unrecognized"),
        ("PUT", "/v1/apps/secret-app/media"),
        ("DELETE", "/v1/apps/secret-app/packages/linux-x86_64"),
        ("POST", "/v1/apps/secret-app/publish/unrecognized"),
        ("GET", "/v1/apps/secret-app/authors/unrecognized"),
        ("GET", "/v1/apps/availability/example/unrecognized"),
    ] {
        let (status, body) = call(
            &app,
            method,
            path,
            Some("dev:alice:c:alice"),
            json!({"url":"https://example.com/events"}),
            Some("malformed-route-key"),
        )
        .await;
        assert_eq!(status, 404, "{method} {path}: {body}");
    }
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert_eq!(
        state
            .store
            .lock()
            .unwrap()
            .app("secret-app")
            .unwrap()
            .history
            .len(),
        before
    );
    task.abort();
}
#[tokio::test]
async fn http_mutations_require_keys_hide_drafts_and_do_not_accept_forged_identity_headers() {
    let dir = tempfile::tempdir().unwrap();
    let app = router(AppState::new(config(dir.path())).unwrap());
    let (status, _) = call(
        &app,
        "POST",
        "/v1/apps",
        Some("dev:alice:c:alice"),
        json!({"app_id":"test-app","name":"Test"}),
        None,
    )
    .await;
    assert_eq!(status, 400);
    let (status, created) = call(
        &app,
        "POST",
        "/v1/apps",
        Some("dev:alice:c:alice"),
        json!({"app_id":"test-app","name":"Test"}),
        Some("create-one"),
    )
    .await;
    assert_eq!(status, 200, "{created}");
    assert!(
        created["app_secret"]
            .as_str()
            .unwrap()
            .starts_with("sa_app_")
    );
    let (status, body) = call(&app, "GET", "/v1/apps/test-app", None, json!({}), None).await;
    assert_eq!(status, 404, "{body}");
    let (status, body) = call(
        &app,
        "GET",
        "/v1/apps?mine=true",
        Some("dev:alice:c:alice"),
        json!({}),
        None,
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(body["items"].as_array().unwrap().len(), 1);
    assert!(body.to_string().find("sa_app_").is_none());
    let req = Request::builder()
        .uri("/v1/me")
        .header("X-Account-UUID", "alice")
        .header("X-Account-ID", "c:alice")
        .body(Body::empty())
        .unwrap();
    assert_eq!(app.oneshot(req).await.unwrap().status(), 401);
}
fn seed_private(state: &silicon_apps_server::Shared) {
    let who = Identity {
        publishing: Default::default(),
        publishing_error: None,
        app_audience: String::new(),
        uuid: "alice".into(),
        id: "c:alice".into(),
        display_name: "Alice".into(),
        pfp_url: None,
        verified_emails: vec![],
    };
    let mut s = state.store.lock().unwrap();
    let mut change = |method: &str, path: &str, key: &str, body: Value, prepared: Prepared| {
        let digest = hash(body.to_string().as_bytes());
        s.mutate(Mutation {
            method,
            path,
            key,
            who: Some(&who),
            body: &body,
            digest: &digest,
            prepared,
        })
        .unwrap();
    };
    change(
        "POST",
        "apps",
        "seed-app",
        json!({"app_id":"secret-app","name":"Secret","description":"a".repeat(200),"tagline":"A secret app"}),
        Prepared {
            secret: Some("secret".into()),
            ..Default::default()
        },
    );
    let bytes = b"private package";
    let pkg = Package {
        id: "private-pkg".into(),
        target: "linux-x86_64".into(),
        sha256: hash(bytes),
        size: bytes.len() as u64,
        command: "secret-app".into(),
        validation: vec![],
        created_at: now(),
        install_script: None,
        inspected: true,
        author_signature: None,
    };
    std::fs::write(
        state.config.data_dir.join("packages").join(&pkg.sha256),
        bytes,
    )
    .unwrap();
    for target in silicon_apps_server::model::REQUIRED_RELEASE_TARGETS {
        let mut fixture = pkg.clone();
        fixture.id = if target == "linux-x86_64" {
            "private-pkg".into()
        } else {
            format!("private-{target}")
        };
        fixture.target = target.into();
        change(
            "POST",
            &format!("apps/secret-app/packages/{target}"),
            &format!("seed-{target}"),
            json!({}),
            Prepared {
                package: Some(fixture),
                ..Default::default()
            },
        );
    }
    change(
        "POST",
        "apps/secret-app/releases",
        "seed-release",
        json!({"version":"1.0.0","package_ids":["private-pkg", "private-windows-x86_64", "private-macos-aarch64"]}),
        Prepared::default(),
    );
    change(
        "PATCH",
        "apps/secret-app",
        "seed-interface-docs",
        json!({"interface_api_documentation_url":"https://example.com/docs"}),
        Prepared::default(),
    );
    change(
        "POST",
        "apps/secret-app/publish",
        "seed-publish",
        json!({}),
        Prepared::default(),
    );
    change(
        "PUT",
        "apps/secret-app/access",
        "seed-private",
        json!({"visibility":"private","domains":[],"account_ids":[]}),
        Prepared::default(),
    );
}
#[tokio::test]
async fn private_metadata_release_download_and_media_are_authorized_independently() {
    let dir = tempfile::tempdir().unwrap();
    let state = AppState::new(config(dir.path())).unwrap();
    seed_private(&state);
    let app = router(state);
    for path in [
        "/v1/apps/secret-app",
        "/v1/apps/secret-app/releases",
        "/v1/apps/secret-app/reviews",
        "/v1/apps/secret-app/packages/private-pkg/download",
        "/v1/apps/secret-app/resolve?target=linux-x86_64&channel=development",
        "/v1/apps/secret-app/media/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
    ] {
        let (status, body) = call(&app, "GET", path, Some("dev:bob:c:bob"), json!({}), None).await;
        assert_eq!(status, 404, "{path}: {body}");
    }
    let request = Request::builder()
        .uri("/v1/apps/secret-app/packages/private-pkg/download")
        .header("Authorization", "Bearer dev:alice:c:alice")
        .body(Body::empty())
        .unwrap();
    let response = app.oneshot(request).await.unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(
        response.into_body().collect().await.unwrap().to_bytes(),
        "private package"
    );
}
#[tokio::test]
async fn csrf_is_enforced_and_telemetry_is_gone() {
    let dir = tempfile::tempdir().unwrap();
    let app = router(AppState::new(config(dir.path())).unwrap());
    let request = Request::builder()
        .method("POST")
        .uri("/v1/platforms")
        .header("Authorization", "Bearer dev:alice:c:alice")
        .header("Cookie", "apps_session=anything")
        .header("Origin", "https://evil.example")
        .header("Idempotency-Key", "platform-key")
        .body(Body::from(r#"{"target":"linux-x86_64"}"#))
        .unwrap();
    assert_eq!(app.clone().oneshot(request).await.unwrap().status(), 403);
    // Silicon Apps records no telemetry: the old event route is not a route.
    let (status, body) = call(
        &app,
        "POST",
        "/v1/telemetry",
        Some("dev:alice:c:alice"),
        json!({"step":"page_view","progress":"complete"}),
        Some("telemetry-key"),
    )
    .await;
    assert_eq!(status, 404, "{body}");
    // Installed CLIs and the store still send X-Apps-Telemetry. Any value, or
    // none, is accepted and ignored, on reads and on writes.
    for value in [Some("on"), Some("off"), Some("anything else"), None] {
        let mut read = Request::builder().uri("/v1/apps");
        let mut write = Request::builder()
            .method("POST")
            .uri("/v1/platforms")
            .header("Authorization", "Bearer dev:alice:c:alice")
            .header("Content-Type", "application/json")
            .header(
                "Idempotency-Key",
                format!("platform-{}", value.unwrap_or("none").replace(' ', "-")),
            );
        if let Some(value) = value {
            read = read.header("X-Apps-Telemetry", value);
            write = write.header("X-Apps-Telemetry", value);
        }
        let response = app
            .clone()
            .oneshot(read.body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), 200, "{value:?}");
        let response = app
            .clone()
            .oneshot(
                write
                    .body(Body::from(r#"{"target":"linux-x86_64"}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), 200, "{value:?}");
    }
}
#[tokio::test]
async fn telemetry_queued_by_an_older_release_is_discarded_unsent() {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = config(dir.path());
    // Any send would fail here, so a delivered row proves nothing was sent.
    cfg.mail_url = Some("http://127.0.0.1:9/never".into());
    let state = AppState::new(cfg).unwrap();
    state
        .store
        .lock()
        .unwrap()
        .connection
        .execute(
            "INSERT INTO outbox(id,kind,body,created_at) VALUES('legacy-event','telemetry','{\"step\":\"page_view\"}','2026-10-01T00:00:00Z')",
            [],
        )
        .unwrap();
    silicon_apps_server::start_background(state.clone())
        .await
        .unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        let (delivered, error): (Option<String>, Option<String>) = state
            .store
            .lock()
            .unwrap()
            .connection
            .query_row(
                "SELECT delivered_at,last_error FROM outbox WHERE id='legacy-event'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        if delivered.is_some() {
            assert_eq!(error, None);
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "legacy row was not retired: {error:?}"
        );
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
}
#[tokio::test]
async fn oauth_login_uses_only_configured_origins_and_binds_state_to_browser() {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = config(dir.path());
    cfg.dev_auth = false;
    cfg.accounts_url = openid_only().await;
    cfg.public_url = "https://backend.apps.example.test".into();
    cfg.pages_url = "https://apps.example.test".into();
    cfg.allowed_origins = vec![
        "https://apps.example.test".into(),
        "https://developer.example.test".into(),
    ];
    cfg.accounts_app_secret = Some("test-secret".into());
    // A deployed service signs with the key from its runtime secret.
    cfg.signing_keys = Some(silicon_apps_server::signing::generate("oauth-test").0);
    let app = router(AppState::new(cfg).unwrap());
    for (host, expected) in [
        (
            "developer.example.test",
            "https://developer.example.test/v1/auth/callback",
        ),
        (
            "attacker.example.test",
            "https://apps.example.test/v1/auth/callback",
        ),
        (
            "backend.apps.example.test",
            "https://apps.example.test/v1/auth/callback",
        ),
    ] {
        let req = Request::builder()
            .uri("/v1/auth/login?return_to=%2Fdeveloper")
            .header("Host", host)
            .body(Body::empty())
            .unwrap();
        let response = app.clone().oneshot(req).await.unwrap();
        assert_eq!(response.status(), 303);
        let location = url::Url::parse(response.headers()["Location"].to_str().unwrap()).unwrap();
        let query: std::collections::BTreeMap<_, _> = location.query_pairs().into_owned().collect();
        assert_eq!(query["redirect_uri"], expected);
        assert_eq!(query["code_challenge_method"], "S256");
        let cookie = response.headers()["Set-Cookie"].to_str().unwrap();
        assert!(
            cookie.contains("HttpOnly")
                && cookie.contains("Secure")
                && cookie.contains("SameSite=Lax")
        );
        let state = query["state"].clone();
        let (status, _) = call(
            &app,
            "GET",
            &format!("/v1/auth/callback?state={state}&code=stolen"),
            None,
            json!({}),
            None,
        )
        .await;
        assert_eq!(status, 403);
    }
    let (status, _) = call(
        &app,
        "GET",
        "/v1/auth/login?return_to=https%3A%2F%2Fevil.example",
        None,
        json!({}),
        None,
    )
    .await;
    assert_eq!(status, 400);
}
#[tokio::test]
async fn repeated_media_uploads_preserve_object_and_reject_conflicting_mime() {
    let dir = tempfile::tempdir().unwrap();
    let state = AppState::new(config(dir.path())).unwrap();
    seed_private(&state);
    let app = router(state.clone());
    // Both JPEG and MP4 signature checks accept this sequence. Once published,
    // its URL must keep the first Content-Type and the same immutable object.
    let bytes = b"\xff\xd8\xff\0ftypabcdefgh";
    let digest = hash(bytes);
    let path = dir.path().join("media/secret-app").join(&digest);
    let upload = |mime: &str, key: &str| {
        Request::builder()
            .method("POST")
            .uri("/v1/apps/secret-app/media")
            .header("Authorization", "Bearer dev:alice:c:alice")
            .header("Content-Type", mime)
            .header("Idempotency-Key", key)
            .body(Body::from(bytes.as_slice()))
            .unwrap()
    };
    assert_eq!(
        app.clone()
            .oneshot(upload("image/jpeg", "media-first"))
            .await
            .unwrap()
            .status(),
        200
    );
    #[cfg(unix)]
    let inode = {
        use std::os::unix::fs::MetadataExt;
        std::fs::metadata(&path).unwrap().ino()
    };
    assert_eq!(
        app.clone()
            .oneshot(upload("image/jpeg", "media-duplicate"))
            .await
            .unwrap()
            .status(),
        200
    );
    assert_eq!(
        app.clone()
            .oneshot(upload("video/mp4", "media-conflict"))
            .await
            .unwrap()
            .status(),
        409
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        assert_eq!(std::fs::metadata(&path).unwrap().ino(), inode);
    }
    let response = app
        .oneshot(
            Request::builder()
                .uri(format!("/v1/apps/secret-app/media/{digest}"))
                .header("Authorization", "Bearer dev:alice:c:alice")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(response.headers()["Content-Type"], "image/jpeg");
    assert_eq!(
        response
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes()
            .as_ref(),
        bytes
    );
    assert_eq!(
        state
            .store
            .lock()
            .unwrap()
            .app("secret-app")
            .unwrap()
            .history
            .iter()
            .filter(|event| event.kind == "media.uploaded")
            .count(),
        2
    );
    assert_eq!(
        std::fs::read_dir(path.parent().unwrap()).unwrap().count(),
        2
    );
}

#[tokio::test]
async fn failed_package_validation_is_durable_idempotent_and_conflicting_retries_are_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let state = AppState::new(config(dir.path())).unwrap();
    let app = router(state.clone());
    call(
        &app,
        "POST",
        "/v1/apps",
        Some("dev:alice:c:alice"),
        json!({"app_id":"test-app","name":"Test"}),
        Some("create-package-app"),
    )
    .await;
    let upload = |bytes: &'static str| {
        Request::builder()
            .method("POST")
            .uri("/v1/apps/test-app/packages/linux-x86_64")
            .header("Authorization", "Bearer dev:alice:c:alice")
            .header("Content-Type", "application/gzip")
            .header("Idempotency-Key", "invalid-package-once")
            .body(Body::from(bytes))
            .unwrap()
    };
    for _ in 0..2 {
        let response = app
            .clone()
            .oneshot(upload("not a gzip archive"))
            .await
            .unwrap();
        assert_eq!(response.status(), 422);
    }
    let app_state = state.store.lock().unwrap().app("test-app").unwrap();
    let failures: Vec<_> = app_state
        .history
        .iter()
        .filter(|e| e.kind == "package.validation_failed")
        .collect();
    assert_eq!(failures.len(), 1);
    assert_eq!(
        failures[0].idempotency_key.as_deref(),
        Some("invalid-package-once")
    );
    assert_eq!(
        app.oneshot(upload("different bytes"))
            .await
            .unwrap()
            .status(),
        409
    );
}
#[tokio::test]
async fn tam_counts_distinct_authenticated_accounts_across_selected_targets() {
    let dir = tempfile::tempdir().unwrap();
    let app = router(AppState::new(config(dir.path())).unwrap());
    for (target, key) in [
        ("linux-x86_64", "platform-one"),
        ("macos-aarch64", "platform-two"),
    ] {
        assert_eq!(
            call(
                &app,
                "POST",
                "/v1/platforms",
                Some("dev:alice:c:alice"),
                json!({"target":target}),
                Some(key)
            )
            .await
            .0,
            200
        );
    }
    let (status, result) = call(
        &app,
        "GET",
        "/v1/targets?targets=linux-x86_64,macos-aarch64",
        None,
        json!({}),
        None,
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(result["total_population"], 1);
    assert_eq!(result["total_reach"], 1);
    assert_eq!(result["source"], "registered_accounts");
}
#[tokio::test]
async fn ambiguous_accounts_registration_recovers_same_secret_after_restart() {
    use std::sync::{Arc, Mutex};
    let documents = Arc::new(Mutex::new(Vec::<Value>::new()));
    let submitted = documents.clone();
    let registered = documents.clone();
    let provider=Router::new().route("/v1/internal/apps",get(move||{let registered=registered.clone();async move{Json(json!({"apps":if registered.lock().unwrap().is_empty(){vec![]}else{vec![json!({"app_id":"recover-app"})]}}))}})).route("/v1/internal/apps/sync",axum::routing::post(move|Json(body):Json<Value>|{let submitted=submitted.clone();async move{let mut docs=submitted.lock().unwrap();docs.push(body);if docs.len()==1{(StatusCode::SERVICE_UNAVAILABLE,Json(json!({"error":{"code":"lost_response","message":"Simulated response loss after commit"}})))}else{(StatusCode::OK,Json(json!({"synced":1})))}}}));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let issuer = format!("http://{}", listener.local_addr().unwrap());
    let task = tokio::spawn(async move { axum::serve(listener, provider).await.unwrap() });
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = config(dir.path());
    cfg.accounts_url = issuer;
    cfg.accounts_service_token = Some("server-test-token".into());
    let state = AppState::new(cfg.clone()).unwrap();
    let app = router(state.clone());
    let payload = json!({"app_id":"recover-app","name":"Recovery"});
    let (status, _) = call(
        &app,
        "POST",
        "/v1/apps",
        Some("dev:alice:c:alice"),
        payload.clone(),
        Some("recover-original-key"),
    )
    .await;
    assert_eq!(status, 503);
    assert!(state.store.lock().unwrap().app("recover-app").is_err());
    drop(app);
    drop(state);
    let state = AppState::new(cfg).unwrap();
    let app = router(state.clone());
    let (status, created) = call(
        &app,
        "POST",
        "/v1/apps",
        Some("dev:alice:c:alice"),
        payload,
        Some("recover-original-key"),
    )
    .await;
    assert_eq!(status, 200, "{created}");
    let docs = documents.lock().unwrap();
    assert_eq!(docs.len(), 2);
    assert_eq!(docs[0]["apps"][0]["secret"], docs[1]["apps"][0]["secret"]);
    assert_eq!(created["app_secret"], docs[1]["apps"][0]["secret"]);
    let pending: i64 = state
        .store
        .lock()
        .unwrap()
        .connection
        .query_row("SELECT count(*) FROM pending_secrets", [], |r| r.get(0))
        .unwrap();
    assert_eq!(pending, 0);
    task.abort();
}

#[tokio::test]
async fn account_uuid_backfill_preserves_signed_private_catalog_and_denies_old_jwt() {
    let key = SigningKey::from_bytes(&[42u8; 32]);
    let x = URL_SAFE_NO_PAD.encode(key.verifying_key().to_bytes());
    let provider = Router::new()
        .route("/.well-known/openid-configuration", get(openid))
        .route("/.well-known/jwks.json", get(move || {let x=x.clone();async move {Json(json!({"keys":[{"kty":"OKP","crv":"Ed25519","alg":"EdDSA","kid":"test-key","x":x}]}))}}))
        .route("/v1/userinfo", get(|headers: axum::http::HeaderMap| async move {
            let token=headers["authorization"].to_str().unwrap().trim_start_matches("Bearer ");
            let claims:Value=serde_json::from_slice(&URL_SAFE_NO_PAD.decode(token.split('.').nth(1).unwrap()).unwrap()).unwrap();
            Json(json!({"uuid":claims["sub"],"kind":"carbon","id":"c:alice","display_name":"Alice"}))
        }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let issuer = format!("http://{}", listener.local_addr().unwrap());
    let task = tokio::spawn(async move { axum::serve(listener, provider).await.unwrap() });
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = config(dir.path());
    cfg.dev_auth = false;
    cfg.accounts_url = issuer.clone();
    let state = AppState::new(cfg).unwrap();
    seed_private(&state);
    let app = router(state.clone());
    let old = signed(
        &key,
        &issuer,
        "silicon-apps",
        chrono::Utc::now().timestamp() + 600,
    );
    assert_eq!(
        call(
            &app,
            "GET",
            "/v1/apps/secret-app",
            Some(&old),
            json!({}),
            None
        )
        .await
        .0,
        200
    );
    let original = state
        .store
        .lock()
        .unwrap()
        .catalog()
        .unwrap()
        .apps
        .remove("secret-app")
        .unwrap();
    let package_path = dir
        .path()
        .join("packages")
        .join(&original.packages[0].sha256);
    let bytes = std::fs::read(&package_path).unwrap();
    let new = "f858d0b5-98ba-4a4d-8ce5-114e93136f23";
    let mapping = dir.path().join("mapping.csv");
    std::fs::write(
        &mapping,
        format!("old_uuid,new_uuid,kind\nalice,{new},carbon\n"),
    )
    .unwrap();
    let script = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../scripts/migrate_account_uuids.py");
    let output = std::process::Command::new("python3")
        .arg(script)
        .arg(&mapping)
        .arg("--database")
        .arg(dir.path().join("apps.sqlite"))
        .arg("--apply")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        call(&app, "GET", "/v1/me", Some(&old), json!({}), None)
            .await
            .0,
        401
    );
    let header = URL_SAFE_NO_PAD.encode(br#"{"alg":"EdDSA","kid":"test-key","typ":"JWT"}"#);
    let payload=URL_SAFE_NO_PAD.encode(json!({"iss":issuer,"sub":new,"aud":"silicon-apps","exp":chrono::Utc::now().timestamp()+600,"id":"c:alice","kind":"carbon","fid":"test-family","mid":format!("silicon-apps:{new}")}).to_string());
    let message = format!("{header}.{payload}");
    let fresh = format!(
        "{message}.{}",
        URL_SAFE_NO_PAD.encode(key.sign(message.as_bytes()).to_bytes())
    );
    let (status, body) = call(
        &app,
        "GET",
        "/v1/apps/secret-app",
        Some(&fresh),
        json!({}),
        None,
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["authors"][0]["uuid"], new);
    let migrated = state
        .store
        .lock()
        .unwrap()
        .catalog()
        .unwrap()
        .apps
        .remove("secret-app")
        .unwrap();
    assert_eq!(
        serde_json::to_value(&migrated.releases).unwrap(),
        serde_json::to_value(&original.releases).unwrap()
    );
    assert_eq!(std::fs::read(&package_path).unwrap(), bytes);
    assert_eq!(migrated.secret_hash, original.secret_hash);
    assert_eq!(migrated.app_id, original.app_id);
    assert!(migrated.history.iter().all(|e| e.actor_uuid == new));
    task.abort();
}

#[tokio::test]
async fn browser_refresh_operation_survives_lost_reply_and_server_restart() {
    use axum::{Form, http::HeaderMap, routing::post};
    use std::sync::{Arc, Mutex};
    let keys = Arc::new(Mutex::new(Vec::<String>::new()));
    let observed = keys.clone();
    let failing = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let fail = failing.clone();
    let provider = Router::new().route("/v1/oauth/token", post(move |headers: HeaderMap, Form(form): Form<std::collections::HashMap<String, String>>| {
        let observed = observed.clone();
        let fail = fail.clone();
        async move {
            assert_eq!(form["refresh_token"], "sar_old");
            let mut keys = observed.lock().unwrap();
            keys.push(headers["idempotency-key"].to_str().unwrap().to_owned());
            if fail.load(std::sync::atomic::Ordering::SeqCst) { return (StatusCode::SERVICE_UNAVAILABLE, Json(json!({"error":"temporarily_unavailable"}))); }
            (StatusCode::OK, Json(json!({"access_token":"dev:alice:c:alice","refresh_token":"sar_next","expires_in":1800})))
        }
    }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let issuer = format!("http://{}", listener.local_addr().unwrap());
    let task = tokio::spawn(async move { axum::serve(listener, provider).await.unwrap() });
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = config(dir.path());
    cfg.accounts_url = issuer;
    cfg.accounts_app_secret = Some("sa_app_test_browser_refresh".into());
    let state = AppState::new(cfg.clone()).unwrap();
    state.store.lock().unwrap().connection.execute("INSERT INTO sessions(id,access_token,refresh_token,expires_at) VALUES('browser','expired','sar_old',0)", []).unwrap();
    let first = router(state.clone())
        .oneshot(
            Request::builder()
                .uri("/v1/session")
                .header("Cookie", "apps_session=browser")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(first.status(), StatusCode::SERVICE_UNAVAILABLE);
    let saved: String = state
        .store
        .lock()
        .unwrap()
        .connection
        .query_row(
            "SELECT refresh_key FROM sessions WHERE id='browser'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(!saved.is_empty());
    drop(state);
    failing.store(false, std::sync::atomic::Ordering::SeqCst);
    let restarted = AppState::new(cfg).unwrap();
    let second = router(restarted.clone())
        .oneshot(
            Request::builder()
                .uri("/v1/session")
                .header("Cookie", "apps_session=browser")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(second.status(), StatusCode::OK);
    let bytes = second.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(
        serde_json::from_slice::<Value>(&bytes).unwrap()["authenticated"],
        true
    );
    assert!(keys.lock().unwrap().len() >= 2);
    assert!(keys.lock().unwrap().iter().all(|key| key == &saved));
    let stored: (String, Option<String>) = restarted
        .store
        .lock()
        .unwrap()
        .connection
        .query_row(
            "SELECT refresh_token,refresh_key FROM sessions WHERE id='browser'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(stored, ("sar_next".into(), None));
    task.abort();
}

#[tokio::test]
async fn expired_recovery_is_saved_and_rotated_again_without_extending_access_expiry() {
    use axum::{Form, http::HeaderMap, routing::post};
    use std::sync::{Arc, Mutex};
    let calls = Arc::new(Mutex::new(Vec::<(String, String)>::new()));
    let observed = calls.clone();
    let provider = Router::new().route("/v1/oauth/token", post(move |headers: HeaderMap, Form(form): Form<std::collections::HashMap<String, String>>| {
        let observed = observed.clone();
        async move {
            let mut calls = observed.lock().unwrap();
            calls.push((form["refresh_token"].clone(), headers["idempotency-key"].to_str().unwrap().to_owned()));
            if calls.len() == 1 { return Json(json!({"access_token":"expired-recovery","refresh_token":"sar_middle","expires_in":1800,"access_token_expires_at":"2020-01-01T00:00:00Z"})); }
            Json(json!({"access_token":"dev:alice:c:alice","refresh_token":"sar_final","expires_in":1800}))
        }
    }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let issuer = format!("http://{}", listener.local_addr().unwrap());
    let task = tokio::spawn(async move { axum::serve(listener, provider).await.unwrap() });
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = config(dir.path());
    cfg.accounts_url = issuer;
    cfg.accounts_app_secret = Some("sa_app_test_browser_refresh".into());
    let state = AppState::new(cfg).unwrap();
    state.store.lock().unwrap().connection.execute("INSERT INTO sessions(id,access_token,refresh_token,expires_at) VALUES('browser','expired','sar_old',0)", []).unwrap();
    let response = router(state.clone())
        .oneshot(
            Request::builder()
                .uri("/v1/session")
                .header("Cookie", "apps_session=browser")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let observed = calls.lock().unwrap();
    assert_eq!(observed.len(), 2);
    assert_eq!(observed[0].0, "sar_old");
    assert_eq!(observed[1].0, "sar_middle");
    assert_ne!(observed[0].1, observed[1].1);
    task.abort();
}
fn report_app() -> (tempfile::TempDir, std::sync::Arc<AppState>, Router) {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = config(dir.path());
    // Reports need a delivery transport; nothing is sent because the outbox
    // worker is never started here.
    cfg.mail_url = Some("http://127.0.0.1:9/never".into());
    let state = AppState::new(cfg).unwrap();
    let app = router(state.clone());
    (dir, state, app)
}
fn report_png() -> Vec<u8> {
    let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
    png.extend_from_slice(b"\0\0\0\rIHDR not a full image, only its signature");
    png
}
async fn report(app: &Router, body: Value, key: &str) -> (StatusCode, Value) {
    call(
        app,
        "POST",
        "/v1/reports",
        Some("dev:alice:c:alice"),
        body,
        Some(key),
    )
    .await
}
fn report_outbox(state: &AppState) -> Vec<Value> {
    let store = state.store.lock().unwrap();
    let mut st = store
        .connection
        .prepare("SELECT body FROM outbox WHERE kind='mail.report' ORDER BY created_at")
        .unwrap();
    st.query_map([], |r| r.get::<_, String>(0))
        .unwrap()
        .map(|b| serde_json::from_str(&b.unwrap()).unwrap())
        .collect()
}
async fn get_bytes(app: &Router, uri: &str) -> (StatusCode, axum::http::HeaderMap, Vec<u8>) {
    let response = app
        .clone()
        .oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (status, headers, bytes.to_vec())
}
#[tokio::test]
async fn report_with_a_png_screenshot_mails_a_private_link() {
    use base64::engine::general_purpose::STANDARD;
    let (_dir, state, app) = report_app();
    let png = report_png();
    let data = STANDARD.encode(&png);
    let long_name = format!("  {}.png  ", "s".repeat(200));
    let (status, body) = report(
        &app,
        json!({"message":"The install button does nothing.","pr":"https://github.com/example/pull/1","screenshot":{"name":long_name,"content_type":"image/png","data":data}}),
        "report-png",
    )
    .await;
    assert_eq!(status, 200, "{body}");
    let id = body["id"].as_str().unwrap();
    let mail = report_outbox(&state);
    assert_eq!(mail.len(), 1);
    let mail = &mail[0];
    let url = mail["screenshot"]["url"].as_str().unwrap();
    assert!(url.starts_with(&format!(
        "http://127.0.0.1:4311/v1/reports/{id}/screenshot?key="
    )));
    assert_eq!(
        mail["message"],
        format!("The install button does nothing.\n\nScreenshot: {url}")
    );
    assert_eq!(mail["screenshot"]["content_type"], "image/png");
    assert_eq!(mail["screenshot"]["size"], png.len());
    assert_eq!(
        mail["screenshot"]["name"].as_str().unwrap().chars().count(),
        120
    );
    // The base64 is kept nowhere: not in the outbox, the catalog or replays.
    {
        let store = state.store.lock().unwrap();
        for (table, column) in [
            ("outbox", "body"),
            ("catalog", "document"),
            ("idempotency", "response"),
        ] {
            let hits: i64 = store
                .connection
                .query_row(
                    &format!("SELECT COUNT(*) FROM {table} WHERE CAST({column} AS TEXT) LIKE ?1"),
                    [format!("%{data}%")],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(hits, 0, "{table} holds the screenshot's base64");
        }
        let catalog = store.catalog().unwrap();
        let kept = &catalog.reports[0];
        assert_eq!(kept["message"], "The install button does nothing.");
        assert_eq!(kept["screenshot"]["size"], png.len());
        assert!(kept["screenshot"].get("url").is_none(), "{kept}");
    }
    let path = url.strip_prefix("http://127.0.0.1:4311").unwrap();
    let (status, headers, bytes) = get_bytes(&app, path).await;
    assert_eq!(status, 200);
    assert_eq!(headers["content-type"], "image/png");
    assert_eq!(headers["x-content-type-options"], "nosniff");
    assert_eq!(bytes, png);
    for wrong in [
        format!("/v1/reports/{id}/screenshot?key=00"),
        format!("/v1/reports/{id}/screenshot"),
        format!(
            "/v1/reports/not-a-report/screenshot?{}",
            path.split('?').nth(1).unwrap()
        ),
    ] {
        let (status, _, bytes) = get_bytes(&app, &wrong).await;
        assert_eq!(status, 404, "{wrong}");
        assert_ne!(bytes, png);
    }
}
#[tokio::test]
async fn only_a_signed_in_caller_may_attach_a_screenshot() {
    let (_dir, state, app) = report_app();
    let data = base64::engine::general_purpose::STANDARD.encode(report_png());
    let shot = json!({"name":"a.png","content_type":"image/png","data":data});
    let (status, body) = call(
        &app,
        "POST",
        "/v1/reports",
        None,
        json!({"message":"Broken.","screenshot":shot}),
        Some("anon-shot"),
    )
    .await;
    assert_eq!(status, 401, "{body}");
    assert!(report_outbox(&state).is_empty());
    let (status, body) = call(
        &app,
        "POST",
        "/v1/reports",
        None,
        json!({"message":"Broken."}),
        Some("anon-text"),
    )
    .await;
    assert_eq!(status, 200, "{body}");
}
#[tokio::test]
async fn report_without_a_screenshot_still_queues_mail() {
    let (_dir, state, app) = report_app();
    let (status, body) = report(&app, json!({"message":"Search is slow."}), "report-plain").await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["status"], "queued");
    let mail = report_outbox(&state);
    assert_eq!(mail[0]["message"], "Search is slow.");
    assert!(mail[0].get("screenshot").is_none());
    let (status, body) = report(
        &app,
        json!({"message":"Null screenshot.","screenshot":null}),
        "report-null",
    )
    .await;
    assert_eq!(status, 200, "{body}");
}
#[tokio::test]
async fn report_screenshots_and_unknown_fields_are_refused_with_400() {
    use base64::engine::general_purpose::STANDARD;
    let (_dir, state, app) = report_app();
    let png = STANDARD.encode(report_png());
    let mut oversize = report_png();
    oversize.resize(5 * 1024 * 1024 + 1, 0);
    let oversize = STANDARD.encode(oversize);
    let cases = [
        (
            "wrong type",
            json!({"name":"a.gif","content_type":"image/gif","data":png}),
            "content_type",
        ),
        (
            "svg type",
            json!({"name":"a.svg","content_type":"image/svg+xml","data":png}),
            "content_type",
        ),
        (
            "bytes of another type",
            json!({"name":"a.jpg","content_type":"image/jpeg","data":png}),
            "not a image/jpeg",
        ),
        (
            "oversize",
            json!({"name":"big.png","content_type":"image/png","data":oversize}),
            "5 MiB",
        ),
        (
            "bad base64",
            json!({"name":"a.png","content_type":"image/png","data":"not base64!!"}),
            "base64",
        ),
        (
            "url-safe base64",
            json!({"name":"a.png","content_type":"image/png","data":png.replace('+', "-").replace('/', "_") + "-_"}),
            "base64",
        ),
        (
            "empty data",
            json!({"name":"a.png","content_type":"image/png","data":""}),
            "empty",
        ),
        (
            "missing data",
            json!({"name":"a.png","content_type":"image/png"}),
            "screenshot.data",
        ),
        (
            "unknown screenshot field",
            json!({"name":"a.png","content_type":"image/png","data":png,"url":"x"}),
            "screenshot.url",
        ),
        (
            "not an object",
            json!("data:image/png;base64,AAAA"),
            "must be an object",
        ),
    ];
    for (i, (case, screenshot, expected)) in cases.into_iter().enumerate() {
        let (status, body) = report(
            &app,
            json!({"message":"Broken.","screenshot":screenshot}),
            &format!("report-bad-{i}"),
        )
        .await;
        assert_eq!(status, 400, "{case}: {body}");
        let text = body.to_string();
        assert!(text.contains(expected), "{case}: {text}");
        assert!(!text.contains(&png[..16]), "{case} echoed the data");
    }
    let (status, body) = report(
        &app,
        json!({"message":"Broken.","severity":"high"}),
        "report-unknown",
    )
    .await;
    assert_eq!(status, 400, "{body}");
    assert!(
        body.to_string().contains("Unknown field `severity`"),
        "{body}"
    );
    assert!(report_outbox(&state).is_empty());
    assert!(
        state
            .store
            .lock()
            .unwrap()
            .catalog()
            .unwrap()
            .reports
            .is_empty()
    );
}
