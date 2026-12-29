//! Requests are refused before their body is read: uploads by who sends them,
//! everything else at the route's own size limit. Accepted uploads wait on disk.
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
use silicon_apps_server::{Shared, router};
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
    let state = open_state(config(dir)).await;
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
    let copy = state.clone();
    let body = Body::from_stream(futures_util::stream::iter([()]).then(move |()| {
        let (state, png) = (copy.clone(), png.clone());
        async move {
            let mut catalog = (*state.store.catalog().await.unwrap()).clone();
            catalog.apps.get_mut("test-app").unwrap().authors[0].uuid = "carol".into();
            put_catalog(&state.store, serde_json::to_string(&catalog).unwrap()).await;
            Ok::<_, std::io::Error>(png)
        }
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

/// Part of an upload that records how much of it the server keeps in memory.
struct Held(Vec<u8>, Arc<AtomicUsize>);
impl AsRef<[u8]> for Held {
    fn as_ref(&self) -> &[u8] {
        &self.0
    }
}
impl Drop for Held {
    fn drop(&mut self) {
        self.1.fetch_sub(self.0.len(), Ordering::SeqCst);
    }
}
fn package_upload(target: &str, key: &str, body: Body) -> Request<Body> {
    Request::builder()
        .method("POST")
        .uri(format!("/v1/apps/test-app/packages/{target}"))
        .header("Authorization", format!("Bearer {ALICE}"))
        .header("Content-Type", "application/gzip")
        .header("Idempotency-Key", key)
        .body(body)
        .unwrap()
}

#[tokio::test]
async fn an_arriving_upload_is_not_kept_in_memory() {
    let dir = tempfile::tempdir().unwrap();
    let (_, app) = alices_app(dir.path()).await;
    for path in ["packages/macos-aarch64", "media"] {
        let held = Arc::new(AtomicUsize::new(0));
        let most = Arc::new(AtomicUsize::new(0));
        let (now, peak) = (held.clone(), most.clone());
        let body = Body::from_stream(futures_util::stream::iter(0..64).map(move |_| {
            let total = now.fetch_add(CHUNK, Ordering::SeqCst) + CHUNK;
            peak.fetch_max(total, Ordering::SeqCst);
            Ok::<_, std::io::Error>(Bytes::from_owner(Held(vec![7; CHUNK], now.clone())))
        }));
        let mut request = package_upload("macos-aarch64", "kept-on-disk", body);
        *request.uri_mut() = format!("/v1/apps/test-app/{path}").parse().unwrap();
        let response = app.clone().oneshot(request).await.unwrap();
        // All of it arrived and was checked, and it is not a package or an image.
        assert!(response.status().is_client_error());
        let most = most.load(Ordering::SeqCst);
        assert!(most <= 2 * CHUNK, "{path}: {most} bytes were held at once");
        assert_eq!(held.load(Ordering::SeqCst), 0);
    }
}

#[tokio::test]
async fn an_upload_arrives_complete_after_waiting_on_disk() {
    let dir = tempfile::tempdir().unwrap();
    let (_, app) = alices_app(dir.path()).await;
    let mut image = b"\x89PNG\r\n\x1a\n".to_vec();
    image.extend((0..3 * MIB + 17).map(|i| (i * 31 % 251) as u8));
    let chunks: Vec<_> = image
        .chunks(CHUNK - 3)
        .map(Bytes::copy_from_slice)
        .collect();
    let stream = futures_util::stream::iter(chunks).map(Ok::<_, std::io::Error>);
    let mut request = package_upload("", "whole-image", Body::from_stream(stream));
    *request.uri_mut() = "/v1/apps/test-app/media".parse().unwrap();
    request
        .headers_mut()
        .insert("Content-Type", "image/png".parse().unwrap());
    let response = app.clone().oneshot(request).await.unwrap();
    assert_eq!(response.status(), 200);
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let saved: Value = serde_json::from_slice(&body).unwrap();
    let request = Request::builder()
        .uri(format!(
            "/v1/apps/test-app/media/{}",
            saved["id"].as_str().unwrap()
        ))
        .header("Authorization", format!("Bearer {ALICE}"))
        .body(Body::empty())
        .unwrap();
    let response = app.oneshot(request).await.unwrap();
    assert_eq!(response.status(), 200);
    let stored = response.into_body().collect().await.unwrap().to_bytes();
    assert!(stored == image, "the stored image differs from the upload");
}

#[tokio::test]
async fn uploads_over_a_limit_are_refused_by_their_announced_size() {
    let dir = tempfile::tempdir().unwrap();
    let (state, app) = alices_app(dir.path()).await;
    // Untouched zeros announce their size and take no real memory.
    let zeros = |size: usize| Body::from(vec![0u8; size]);
    let send = |target: &str, key: &str, body: Body| {
        tokio::spawn(app.clone().oneshot(package_upload(target, key, body)))
    };
    // The isolated runner takes 128 MiB for Linux; other packages can be 512 MiB.
    for (target, size) in [("linux-x86_64", 128 * MIB), ("macos-aarch64", 512 * MIB)] {
        let response = send(target, "over-the-limit", zeros(size + 1)).await;
        assert_eq!(response.unwrap().unwrap().status(), 413, "{target}");
    }
    // Without an announced size, an upload counts as the largest one allowed. Two
    // of those may arrive at once from one account.
    let arriving = || Body::from_stream(futures_util::stream::pending::<std::io::Result<Bytes>>());
    let waiting: Vec<_> = (0..2)
        .map(|i| send("macos-aarch64", &format!("still-arriving-{i}"), arriving()))
        .collect();
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    assert!(waiting.iter().all(|upload| !upload.is_finished()));
    let response = send("macos-aarch64", "one-too-many", zeros(MIB)).await;
    let response = response.unwrap().unwrap();
    assert_eq!(response.status(), 429);
    assert_eq!(response.headers()["Retry-After"], "30");
    // Uploads that stop make room again, and nothing else waits for them.
    for upload in waiting {
        upload.abort();
        let _ = upload.await;
    }
    let next = send("macos-aarch64", "room-again", arriving());
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    assert!(!next.is_finished());
    let gate = tokio::time::timeout(std::time::Duration::from_secs(5), state.store.gate());
    assert!(gate.await.expect("a change waits for an upload").is_ok());
    next.abort();
}
