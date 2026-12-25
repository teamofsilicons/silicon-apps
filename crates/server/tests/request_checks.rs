//! Requests are refused before their body is read: uploads by who sends them,
//! everything else at the route's own size limit.
mod common;
use axum::{
    Router,
    body::{Body, Bytes},
    http::{Request, StatusCode},
};
use common::*;
use futures_util::StreamExt;
use http_body_util::BodyExt;
use serde_json::{Value, json};
use silicon_apps_server::{AppState, Shared, router};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use tower::ServiceExt;

const CHUNK: usize = 64 * 1024;
const MIB: usize = 1024 * 1024;

/// A body of `size` bytes that records how much of it the server has read.
fn counted_body(size: usize) -> (Body, Arc<AtomicUsize>) {
    let read = Arc::new(AtomicUsize::new(0));
    let counter = read.clone();
    let chunks = futures_util::stream::iter((0..size / CHUNK).map(move |_| {
        counter.fetch_add(CHUNK, Ordering::SeqCst);
        Ok::<_, std::io::Error>(Bytes::from_static(&[b' '; CHUNK]))
    }));
    (Body::from_stream(chunks), read)
}
/// Sends `size` bytes and returns the status, the error code and the bytes read.
async fn post(
    app: &Router,
    path: &str,
    token: Option<&str>,
    key: Option<&str>,
    size: usize,
) -> (StatusCode, Value, usize) {
    let (body, read) = counted_body(size);
    let mut request = Request::builder()
        .method("POST")
        .uri(path)
        .header("Content-Type", "image/png");
    if let Some(token) = token {
        request = request.header("Authorization", format!("Bearer {token}"));
    }
    if let Some(key) = key {
        request = request.header("Idempotency-Key", key);
    }
    let response = app
        .clone()
        .oneshot(request.body(body).unwrap())
        .await
        .unwrap();
    // What was read by the time of the answer; the rest is discarded afterwards.
    let read = read.load(Ordering::SeqCst);
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    let body: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, body["error"]["code"].clone(), read)
}
async fn alices_app(dir: &std::path::Path) -> (Shared, Router) {
    let state = AppState::new(config(dir)).unwrap();
    let app = router(state.clone());
    let (status, body) = call(
        &app,
        "POST",
        "/v1/apps",
        Some(ALICE),
        json!({"app_id":"test-app","name":"Test"}),
        Some("create-test-app"),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    (state, app)
}

#[tokio::test]
async fn uploads_are_refused_before_the_body_is_read() {
    let dir = tempfile::tempdir().unwrap();
    let (_, app) = alices_app(dir.path()).await;
    let mut wrong = vec![];
    for (app_id, token, key, expected) in [
        ("test-app", None, Some("upload-refused"), 401),
        ("test-app", Some(BOB), Some("upload-refused"), 403),
        ("missing-app", Some(ALICE), Some("upload-refused"), 404),
        ("test-app", Some(ALICE), None, 400),
    ] {
        for route in ["packages/linux-x86_64", "packages/macos-aarch64", "media"] {
            let path = format!("/v1/apps/{app_id}/{route}");
            let (status, code, read) = post(&app, &path, token, key, 4 * MIB).await;
            if status != expected || read != 0 {
                wrong.push(format!(
                    "{path} as {token:?}: {status} {code}, read {read} bytes"
                ));
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[tokio::test]
async fn authors_can_still_upload_and_lose_access_during_an_upload() {
    let dir = tempfile::tempdir().unwrap();
    let (state, app) = alices_app(dir.path()).await;
    let upload = |body: Body, key: &str| {
        Request::builder()
            .method("POST")
            .uri("/v1/apps/test-app/media")
            .header("Authorization", format!("Bearer {ALICE}"))
            .header("Content-Type", "image/png")
            .header("Idempotency-Key", key)
            .body(body)
            .unwrap()
    };
    let png = Bytes::from_static(b"\x89PNG\r\n\x1a\n0123456789");
    let response = app
        .clone()
        .oneshot(upload(Body::from(png.clone()), "media-by-author"))
        .await
        .unwrap();
    assert_eq!(response.status(), 200);

    // The app leaves Alice's hands after her upload was let in and before it ends.
    let store = state.clone();
    let body = Body::from_stream(futures_util::stream::iter([()]).map(move |()| {
        let store = store.store.lock().unwrap();
        let mut catalog = store.catalog().unwrap();
        catalog.apps.get_mut("test-app").unwrap().authors[0].uuid = "carol".into();
        store
            .connection
            .execute(
                "UPDATE catalog SET document=?1 WHERE id=1",
                [serde_json::to_string(&catalog).unwrap()],
            )
            .unwrap();
        Ok::<_, std::io::Error>(png.clone())
    }));
    let response = app.oneshot(upload(body, "media-too-late")).await.unwrap();
    assert_eq!(response.status(), 403);
}

#[tokio::test]
async fn other_requests_are_read_only_up_to_their_own_limit() {
    let dir = tempfile::tempdir().unwrap();
    let (_, app) = alices_app(dir.path()).await;
    let mut wrong = vec![];
    for (path, limit) in [
        ("/v1/auth/logout", 64 * 1024),
        ("/v1/apps", 2 * MIB),
        ("/v1/apps/test-app/releases", 2 * MIB),
        ("/v1/reports", 8 * MIB),
    ] {
        let (status, code, read) = post(&app, path, None, Some("too-large-body"), 16 * MIB).await;
        if status != 400 || read > limit + CHUNK {
            wrong.push(format!("{path}: {status} {code}, read {read} bytes"));
        }
    }
    let (status, code, read) = post(&app, "/v1/no-such-route", None, None, 16 * MIB).await;
    if status != 404 || read != 0 {
        wrong.push(format!("unknown route: {status} {code}, read {read} bytes"));
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// Over a real connection, someone who may not upload still gets the reason.
#[tokio::test]
async fn a_refused_upload_answers_over_a_real_connection() {
    let dir = tempfile::tempdir().unwrap();
    let (_, app) = alices_app(dir.path()).await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    for attempt in 0..10 {
        let response = reqwest::Client::new()
            .post(format!(
                "http://{address}/v1/apps/test-app/packages/linux-x86_64"
            ))
            .bearer_auth(BOB)
            .header("Idempotency-Key", "refused-over-tcp")
            .body(vec![0u8; 32 * MIB])
            .send()
            .await
            .unwrap_or_else(|error| panic!("attempt {attempt}: {error:?}"));
        assert_eq!(response.status(), 403);
        let body: Value = response.json().await.unwrap();
        assert_eq!(body["error"]["code"], "author_required");
    }
}
