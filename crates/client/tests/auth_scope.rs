use axum::{
    Json, Router,
    http::{HeaderMap, StatusCode},
    routing::{get, post},
};
use serde_json::{Value, json};
use silicon_apps_client::{Client, Config, LocalState, auth, state};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

fn tokens(expires: u64) -> silicon_accounts_client::TokenResponse {
    serde_json::from_value(json!({"access_token":"original-access","refresh_token":"original-refresh","expires_in":expires})).unwrap()
}
async fn recording_server() -> (String, Arc<AtomicUsize>, tokio::task::JoinHandle<()>) {
    let calls = Arc::new(AtomicUsize::new(0));
    let observed = calls.clone();
    let router = Router::new().fallback(move || {
        let calls = observed.clone();
        async move {
            calls.fetch_add(1, Ordering::SeqCst);
            Json(json!({}))
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    (
        format!("http://{address}"),
        calls,
        tokio::spawn(async move {
            axum::serve(listener, router).await.unwrap();
        }),
    )
}

#[tokio::test]
async fn saved_access_and_refresh_tokens_never_cross_apps_or_accounts_service_scopes() {
    let (other, calls, task) = recording_server().await;
    let home = tempfile::tempdir().unwrap();
    let local = LocalState::new(home.path()).unwrap();
    let original = Config {
        server: "http://127.0.0.1:4310/tenant-a".into(),
        accounts_url: "https://accounts.example.com".into(),
        ..Config::default()
    };
    for expires in [0, 3600] {
        auth::save(&local, &original, tokens(expires)).unwrap();
        for changed in [
            Config {
                server: other.clone(),
                ..original.clone()
            },
            Config {
                accounts_url: "https://unrelated.example.com".into(),
                ..original.clone()
            },
            Config {
                server: "http://127.0.0.1:4310/tenant-b".into(),
                ..original.clone()
            },
        ] {
            let error = auth::authenticated_client(&local, &changed, None)
                .await
                .err()
                .unwrap();
            assert!(
                error
                    .to_string()
                    .contains("No saved access or refresh token was sent")
            );
            assert!(
                auth::logout(
                    &local,
                    &changed,
                    &Client::new(&changed.server, None).unwrap()
                )
                .await
                .is_err()
            );
        }
    }
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert!(local.root.join("session.json").exists());
    task.abort();
}

#[tokio::test]
async fn unscoped_legacy_session_requires_login_before_any_token_reuse() {
    let (url, calls, task) = recording_server().await;
    let home = tempfile::tempdir().unwrap();
    let local = LocalState::new(home.path()).unwrap();
    local.initialize().unwrap();
    state::atomic_json(
        &local.root.join("session.json"),
        &json!({"tokens":tokens(0),"expires_at":0}),
    )
    .unwrap();
    let config = Config {
        server: url,
        ..Config::default()
    };
    let error = auth::authenticated_client(&local, &config, None)
        .await
        .err()
        .unwrap();
    assert!(error.to_string().contains("predates server scoping"));
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    task.abort();
}

#[tokio::test]
async fn same_service_refresh_rotates_and_retains_explicit_scope() {
    let app=Router::new().route("/v1/auth/refresh",post(|Json(body):Json<Value>|async move{assert_eq!(body["refresh_token"],"original-refresh");Json(json!({"access_token":"rotated-access","refresh_token":"rotated-refresh","expires_in":3600}))})).route("/v1/me",get(|headers:axum::http::HeaderMap|async move{assert_eq!(headers["Authorization"],"Bearer rotated-access");Json(json!({"uuid":"account-a"}))}));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let task = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    let config = Config {
        server: format!("http://{address}/"),
        ..Config::default()
    };
    let home = tempfile::tempdir().unwrap();
    let local = LocalState::new(home.path()).unwrap();
    auth::save(&local, &config, tokens(0)).unwrap();
    let client = auth::authenticated_client(&local, &config, None)
        .await
        .unwrap();
    assert_eq!(client.me().await.unwrap()["uuid"], "account-a");
    let saved = auth::read(&local).unwrap().unwrap();
    assert_eq!(saved.server, format!("http://{address}"));
    assert_eq!(
        saved.tokens.refresh_token.unwrap().expose(),
        "rotated-refresh"
    );
    task.abort();
}

/// An Apps server that gives these answers to renewals, one after the other, and keeps the token
/// and the name of each.
async fn renewing_server(
    answers: Vec<(StatusCode, Value)>,
) -> (Config, Arc<std::sync::Mutex<Vec<(String, String)>>>) {
    let seen = Arc::new(std::sync::Mutex::new(vec![]));
    let asked = seen.clone();
    let app = Router::new().route(
        "/v1/auth/refresh",
        post(move |headers: HeaderMap, Json(body): Json<Value>| {
            let mut asked = asked.lock().unwrap();
            let answer = answers[asked.len()].clone();
            asked.push((
                body["refresh_token"].as_str().unwrap().to_owned(),
                headers["Idempotency-Key"].to_str().unwrap().to_owned(),
            ));
            async move { (answer.0, Json(answer.1)) }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let server = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let config = Config {
        server,
        ..Config::default()
    };
    (config, seen)
}
fn refusal(status: StatusCode) -> (StatusCode, Value) {
    (
        status,
        json!({"error":{"code":"accounts_error","message":"Silicon Accounts said no.","hint":""}}),
    )
}

#[tokio::test]
async fn a_renewal_without_an_answer_is_sent_again_under_the_same_name() {
    let (config, seen) = renewing_server(vec![
        // Accounts or the Apps server's own secret, not this sign-in.
        refusal(StatusCode::BAD_GATEWAY),
        refusal(StatusCode::UNAUTHORIZED),
        // The repeated answer, already expired: its successor is renewed under a new name.
        (
            StatusCode::OK,
            json!({"access_token":"old","refresh_token":"middle","expires_in":0}),
        ),
        (
            StatusCode::OK,
            json!({"access_token":"new","refresh_token":"last","expires_in":1800}),
        ),
    ])
    .await;
    let home = tempfile::tempdir().unwrap();
    let local = LocalState::new(home.path()).unwrap();
    auth::save(&local, &config, tokens(0)).unwrap();
    for _ in 0..2 {
        let error = auth::authenticated_client(&local, &config, None)
            .await
            .err()
            .unwrap();
        assert!(!error.is::<auth::SignInEnded>());
        assert!(!auth::read(&local).unwrap().unwrap().ended);
    }
    auth::authenticated_client(&local, &config, None)
        .await
        .unwrap();
    let seen = seen.lock().unwrap().clone();
    let tokens: Vec<_> = seen.iter().map(|(token, _)| token.as_str()).collect();
    assert_eq!(
        tokens,
        [
            "original-refresh",
            "original-refresh",
            "original-refresh",
            "middle"
        ]
    );
    assert_eq!(seen[0].1, seen[1].1);
    assert_eq!(seen[0].1, seen[2].1);
    assert_ne!(seen[0].1, seen[3].1);
    let saved = auth::read(&local).unwrap().unwrap();
    assert_eq!(saved.tokens.refresh_token.unwrap().expose(), "last");
    assert!(saved.refresh_key.is_none());
}

#[tokio::test]
async fn a_refused_renewal_ends_the_sign_in_and_is_never_sent_again() {
    let (config, seen) = renewing_server(vec![refusal(StatusCode::BAD_REQUEST)]).await;
    let home = tempfile::tempdir().unwrap();
    let local = LocalState::new(home.path()).unwrap();
    auth::save(&local, &config, tokens(0)).unwrap();
    for _ in 0..3 {
        let error = auth::authenticated_client(&local, &config, None)
            .await
            .err()
            .unwrap();
        assert!(error.is::<auth::SignInEnded>());
        assert!(error.to_string().contains("silicon-apps login"));
    }
    assert_eq!(seen.lock().unwrap().len(), 1);
    let client = Client::new(&config.server, None).unwrap();
    let status = auth::status(&local, &client, false).await.unwrap();
    assert_eq!(status["authenticated"], false);
    assert!(status["sign_in"].as_str().unwrap().contains("has ended"));
    // Signing out works too, and has nothing left to ask the server.
    auth::logout(&local, &config, &client).await.unwrap();
    assert!(auth::read(&local).unwrap().is_none());
    // A new sign-in starts afresh.
    auth::save(&local, &config, tokens(3600)).unwrap();
    auth::authenticated_client(&local, &config, None)
        .await
        .unwrap();
}
