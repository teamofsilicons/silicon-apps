//! Two copies of the server on one database and one file storage, as they run
//! side by side. A request may reach either of them at any time.
mod common;
use axum::{
    Form, Json, Router,
    body::Bytes,
    http::{HeaderMap, StatusCode},
    routing::{get, post},
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use common::*;
use ed25519_dalek::{Signer, SigningKey};
use serde_json::{Value, json};
use silicon_apps_server::{
    AppState, Shared,
    config::Config,
    events::{self, NewEvent},
    router,
    signing::{self, ReleaseFields},
    store,
};
use std::{
    collections::{BTreeMap, HashMap},
    sync::{Arc, Mutex},
    time::Duration,
};

/// One deployment: `migrate` once, then two copies with the same settings.
async fn copies(dir: &std::path::Path, change: impl Fn(&mut Config)) -> (Shared, Shared) {
    let mut cfg = config(dir);
    change(&mut cfg);
    let first = open_state(cfg.clone()).await;
    (first, AppState::new(cfg).await.unwrap())
}
async fn read(app: &Router, path: &str, token: Option<&str>) -> Response {
    send(app, "GET", path, token, None, None, &[]).await
}
async fn listen(app: Router) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    base
}

fn access_token(key: &SigningKey, issuer: &str) -> String {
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
/// An Accounts that takes every refresh token once, as the real one does.
/// Returns its address and every request for tokens.
async fn accounts(key: SigningKey) -> (String, Arc<Mutex<Vec<HashMap<String, String>>>>) {
    let x = URL_SAFE_NO_PAD.encode(key.verifying_key().to_bytes());
    let asked = Arc::new(Mutex::new(Vec::<HashMap<String, String>>::new()));
    let seen = asked.clone();
    let app = Router::new()
        .route("/.well-known/openid-configuration", get(openid))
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
                move |headers: HeaderMap, Form(form): Form<HashMap<String, String>>| {
                    let (seen, key) = (seen.clone(), key.clone());
                    async move {
                        let issuer = format!("http://{}", headers["host"].to_str().unwrap());
                        let number = {
                            let mut seen = seen.lock().unwrap();
                            let used = seen.iter().any(|old| {
                                form.contains_key("refresh_token")
                                    && old.get("refresh_token") == form.get("refresh_token")
                            });
                            seen.push(form);
                            if used {
                                return (
                                    StatusCode::BAD_REQUEST,
                                    Json(json!({"error":"invalid_grant"})),
                                );
                            }
                            seen.len()
                        };
                        // Long enough for the other copy to ask as well.
                        tokio::time::sleep(Duration::from_millis(300)).await;
                        (
                            StatusCode::OK,
                            Json(json!({
                                "access_token":access_token(&key, &issuer),
                                "refresh_token":format!("next-{number}"),
                                "token_type":"Bearer",
                                "expires_in":1800
                            })),
                        )
                    }
                },
            ),
        );
    (listen(app).await, asked)
}
async fn with_accounts(dir: &std::path::Path, address: &str) -> (Shared, Shared) {
    copies(dir, |cfg| {
        cfg.dev_auth = false;
        cfg.accounts_url = address.into();
        cfg.accounts_app_secret = Some("test-secret".into());
    })
    .await
}
async fn session(app: &Router, cookie: &str) -> Response {
    send(
        app,
        "GET",
        "/v1/session",
        None,
        None,
        None,
        &[("Cookie", cookie)],
    )
    .await
}

#[tokio::test]
async fn a_sign_in_started_on_one_copy_is_finished_on_the_other() {
    let dir = tempfile::tempdir().unwrap();
    let (address, _) = accounts(SigningKey::from_bytes(&[7; 32])).await;
    let (a, b) = with_accounts(dir.path(), &address).await;
    let (a, b) = (router(a), router(b));
    let started = read(&a, "/v1/auth/login?return_to=%2Fapps", None).await;
    assert_eq!(started.status, 303, "{}", started.body);
    let set = started.headers["Set-Cookie"].to_str().unwrap();
    let cookie = set.split(';').next().unwrap();
    let state = url::Url::parse(started.headers["Location"].to_str().unwrap())
        .unwrap()
        .query_pairs()
        .find(|(k, _)| k == "state")
        .unwrap()
        .1
        .into_owned();
    assert!(!cookie.contains(&state));
    let back = format!("/v1/auth/callback?state={state}&code=from-accounts");
    let finished = send(&b, "GET", &back, None, None, None, &[("Cookie", cookie)]).await;
    assert_eq!(finished.status, 303, "{}", finished.body);
    assert_eq!(finished.headers["Location"], "http://127.0.0.1:4311/apps");
    let signed_in = finished
        .headers
        .get_all("Set-Cookie")
        .iter()
        .find_map(|v| {
            let pair = v.to_str().unwrap().split(';').next().unwrap();
            pair.starts_with("silicon_apps_session=")
                .then(|| pair.to_owned())
        })
        .unwrap();
    for app in [&a, &b] {
        let r = session(app, &signed_in).await;
        assert_eq!(r.body["authenticated"], true, "{}", r.body);
    }
    // A finished sign-in hands out no second session cookie, whichever copy it comes back to.
    let again = send(&a, "GET", &back, None, None, None, &[("Cookie", cookie)]).await;
    assert_eq!(again.status, 303, "{}", again.body);
    assert_eq!(again.headers["Location"], "http://127.0.0.1:4311/apps");
    assert!(again.headers.get_all("Set-Cookie").iter().next().is_none());
    let other = send(&a, "GET", &back, None, None, None, &[]).await;
    assert_eq!(other.status, 403, "{}", other.body);
}

#[tokio::test]
async fn a_session_is_renewed_once_and_its_end_counts_on_both_copies() {
    let dir = tempfile::tempdir().unwrap();
    let key = SigningKey::from_bytes(&[8; 32]);
    let (address, asked) = accounts(key.clone()).await;
    let (first, second) = with_accounts(dir.path(), &address).await;
    sqlx::query(
        "INSERT INTO sessions(id,access_token,refresh_token,expires_at) VALUES('browser',$1,'first',0)",
    )
    .bind(access_token(&key, &address))
    .execute(&first.store.pool)
    .await
    .unwrap();
    let (a, b) = (router(first.clone()), router(second));
    let cookie = "silicon_apps_session=browser";
    let (x, y, z) = tokio::join!(
        session(&a, cookie),
        session(&b, cookie),
        session(&b, cookie)
    );
    for r in [x, y, z] {
        assert_eq!(r.body["authenticated"], true, "{}", r.body);
    }
    let sent: Vec<_> = asked
        .lock()
        .unwrap()
        .iter()
        .map(|form| form["refresh_token"].clone())
        .collect();
    assert_eq!(sent, ["first"]);
    let saved: String = one(&first.store, "SELECT refresh_token FROM sessions").await;
    assert!(saved.starts_with("sealed:v1:") && !saved.contains("next-1"));
    run(&first.store, "UPDATE sessions SET expires_at=0").await;
    assert_eq!(session(&a, cookie).await.body["authenticated"], true);
    let sent: Vec<_> = asked
        .lock()
        .unwrap()
        .iter()
        .map(|form| form["refresh_token"].clone())
        .collect();
    assert_eq!(sent, ["first", "next-1"]);

    // Nothing in memory keeps a session alive after its row is gone.
    run(&first.store, "DELETE FROM sessions").await;
    for app in [&a, &b] {
        let r = session(app, cookie).await;
        assert_eq!(r.body["authenticated"], false, "{}", r.body);
    }
}

#[tokio::test]
async fn parallel_changes_on_both_copies_lose_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let (first, second) = copies(dir.path(), |_| {}).await;
    let apps = [router(first.clone()), router(second.clone())];
    // Fill the cache of both, so a change has to replace it.
    for app in &apps {
        assert_eq!(read(app, "/v1/apps", None).await.body["total"], 0);
    }
    let create = |n: usize, id: String, key: String| {
        let app = apps[n % 2].clone();
        async move {
            let body = json!({"app_id":id,"name":format!("App {id}")});
            send(
                &app,
                "POST",
                "/v1/apps",
                Some(ALICE),
                Some(body),
                Some(&key),
                &[],
            )
            .await
        }
    };
    let made = futures_util::future::join_all(
        (0..20).map(|n| create(n, format!("app-{n:02}"), format!("create-app-{n:02}"))),
    )
    .await;
    for r in &made {
        assert_eq!(r.status, 200, "{}", r.body);
    }
    for state in [&first, &second] {
        let catalog = state.store.catalog().await.unwrap();
        assert_eq!(catalog.apps.len(), 20);
        assert!(catalog.apps.values().all(|app| app.history.len() == 1));
    }
    let events: i64 = one(&first.store, "SELECT COUNT(DISTINCT app_id) FROM events").await;
    assert_eq!(events, 20);

    // The same request to both copies at once is one change with one answer.
    let same = futures_util::future::join_all(
        (0..4).map(|n| create(n, "only-one".into(), "create-only-one".into())),
    )
    .await;
    for r in &same {
        assert_eq!(r.status, 200, "{}", r.body);
        assert_eq!(r.body, same[0].body);
    }
    assert_eq!(second.store.app("only-one").await.unwrap().history.len(), 1);

    // A change on one copy is read on the other at once.
    for n in 0..6 {
        let name = format!("Name {n}");
        let r = send(
            &apps[n % 2],
            "PATCH",
            "/v1/apps/only-one",
            Some(ALICE),
            Some(json!({"name":name})),
            Some(&format!("rename-{n:03}")),
            &[],
        )
        .await;
        assert_eq!(r.status, 200, "{}", r.body);
        let seen = read(&apps[(n + 1) % 2], "/v1/apps/only-one", Some(ALICE)).await;
        assert_eq!(seen.body["name"], name);
    }
}

#[tokio::test]
async fn a_live_stream_receives_what_happens_on_the_other_copy() {
    let dir = tempfile::tempdir().unwrap();
    let (first, second) = copies(dir.path(), |_| {}).await;
    let (_, release) = seed_app(&first, "alice", "live-app", &[], "linux-x86_64", true).await;
    let (base, _task) = serve(first).await;
    let path = "/v1/apps/live-app/events/stream?types=release.promoted";
    let mut stream = Sse::open(&base, path, ALICE, None).await;
    assert!(stream.next(Duration::from_millis(500)).await.is_none());
    let promoted = send(
        &router(second),
        "POST",
        &format!("/v1/apps/live-app/releases/{release}/promote"),
        Some(ALICE),
        Some(json!({"version":"1.0.0"})),
        Some("promote-live-app"),
        &[],
    )
    .await;
    assert_eq!(promoted.status, 200, "{}", promoted.body);
    // Much sooner than the slow look that is there as a safety net.
    let event = stream.next(Duration::from_secs(5)).await.unwrap();
    assert_eq!(event.data["data"]["version"], "1.0.0");
}

/// A sequence number is given when a row is written, but others see the row
/// when its transaction ends. A reader that has seen a number must have seen
/// every smaller one.
#[tokio::test]
async fn a_reader_never_skips_events_that_are_written_in_parallel() {
    const WRITERS: u64 = 40;
    let dir = tempfile::tempdir().unwrap();
    let (first, second) = copies(dir.path(), |cfg| cfg.rate_limit_reads_per_minute = 0).await;
    seed_app(&first, "alice", "log-app", &[], "linux-x86_64", false).await;
    let catalog = first.store.catalog().await.unwrap();
    let entry = catalog.apps["log-app"].history[0].clone();
    let writers = (0..WRITERS).map(|n| {
        let store = if n % 2 == 0 {
            &first.store
        } else {
            &second.store
        };
        let (catalog, mut entry) = (catalog.clone(), entry.clone());
        async move {
            entry.id = format!("parallel-{n}");
            let mut tx = store.pool.begin().await.unwrap();
            let event = NewEvent::from_history("log-app", &entry);
            events::append(&mut tx, &catalog, &[event]).await.unwrap();
            tokio::time::sleep(Duration::from_millis(n * 7 % 23)).await;
            tx.commit().await.unwrap();
        }
    });
    let app = router(second.clone());
    let reader = async {
        let (mut after, mut seen) = (0, vec![]);
        for _ in 0..2000 {
            // Asked before the page, so the last page has everything.
            let all: i64 = one(
                &first.store,
                "SELECT COUNT(*) FROM events WHERE id LIKE 'parallel-%'",
            )
            .await;
            let path = format!("/v1/apps/log-app/events?after={after}&limit=7");
            let page = read(&app, &path, Some(ALICE)).await.body;
            for event in page["items"].as_array().unwrap() {
                seen.push(event["seq"].as_i64().unwrap());
            }
            after = page["next_after"].as_i64().unwrap();
            if all == WRITERS as i64 && page["has_more"] == false {
                return seen;
            }
        }
        panic!("the reader never reached the end");
    };
    let (seen, _) = tokio::join!(reader, futures_util::future::join_all(writers));
    let all: Vec<i64> =
        sqlx::query_scalar("SELECT seq FROM events WHERE app_id='log-app' ORDER BY seq")
            .fetch_all(&first.store.pool)
            .await
            .unwrap();
    assert_eq!(seen, all);
}

#[tokio::test]
async fn webhooks_and_mails_are_sent_once_by_one_of_the_copies() {
    let got = Arc::new(Mutex::new(Vec::<String>::new()));
    let sent = got.clone();
    let receiver = Router::new().route(
        "/{kind}",
        post(move |headers: HeaderMap, _body: Bytes| {
            let sent = sent.clone();
            async move {
                let id = headers
                    .get("X-Apps-Delivery-Id")
                    .unwrap_or_else(|| &headers["Idempotency-Key"]);
                sent.lock().unwrap().push(id.to_str().unwrap().to_owned());
                // Long enough for the other copy to look for work as well.
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
        }),
    );
    let address = listen(receiver).await;
    let dir = tempfile::tempdir().unwrap();
    let (first, second) = copies(dir.path(), |cfg| {
        cfg.mail_url = Some(format!("{address}/mail"));
    })
    .await;
    seed_app(&first, "alice", "notes", &[], "linux-x86_64", true).await;
    let body =
        json!({"app_id":"notes","delivery":{"mode":"webhook","url":format!("{address}/hook")}});
    let subscribed = send(
        &router(second.clone()),
        "POST",
        "/v1/subscriptions",
        Some(ALICE),
        Some(body),
        Some("subscribe-to-notes"),
        &[],
    )
    .await;
    assert_eq!(subscribed.status, 201, "{}", subscribed.body);
    for state in [&first, &second] {
        silicon_apps_server::start_background(state.clone());
    }
    // Both workers wait now; news wakes both.
    tokio::time::sleep(Duration::from_millis(500)).await;
    let mut db = first.store.db().await.unwrap();
    for n in 0..8 {
        store::queue(&mut db, "mail.report", &json!({"number":n}))
            .await
            .unwrap();
    }
    drop(db);
    for n in 0..5 {
        mutate(
            &second,
            "alice",
            "PATCH",
            "apps/notes",
            &format!("change-notes-{n}"),
            json!({"name":format!("Notes {n}")}),
            Default::default(),
        )
        .await;
    }
    let done = wait_for(
        async || {
            let waiting: i64 = one(&first.store, "SELECT (SELECT COUNT(*) FROM outbox WHERE delivered_at IS NULL AND kind LIKE 'mail.%')+(SELECT COUNT(*) FROM subscription_deliveries WHERE status<>'delivered')").await;
            waiting == 0
        },
        25,
    )
    .await;
    assert!(done, "something was not sent");
    // Nothing may follow after both had time to look again.
    tokio::time::sleep(Duration::from_secs(1)).await;
    let mut times = BTreeMap::<String, u32>::new();
    for id in got.lock().unwrap().iter() {
        *times.entry(id.clone()).or_default() += 1;
    }
    assert!(times.values().all(|n| *n == 1), "{times:?}");
    let mut expected: Vec<String> = sqlx::query_scalar(
        "SELECT id FROM outbox WHERE kind LIKE 'mail.%' UNION ALL SELECT id FROM subscription_deliveries",
    )
    .fetch_all(&first.store.pool)
    .await
    .unwrap();
    expected.sort();
    assert!(expected.len() >= 13, "{}", expected.len());
    assert_eq!(times.into_keys().collect::<Vec<_>>(), expected);
}

#[tokio::test]
async fn both_copies_count_the_same_limits() {
    let dir = tempfile::tempdir().unwrap();
    let (first, second) = copies(dir.path(), |cfg| {
        cfg.rate_limit_reads_per_minute = 6;
        cfg.rate_limit_streams = 1;
    })
    .await;
    let apps = [router(first.clone()), router(second.clone())];
    for n in 0..6 {
        let r = read(&apps[n % 2], "/v1/apps", Some(BOB)).await;
        assert_eq!(r.status, 200, "{n} {}", r.body);
    }
    for app in &apps {
        let r = read(app, "/v1/apps", Some(BOB)).await;
        assert_eq!(r.status, 429, "{}", r.body);
        assert_eq!(r.body["error"]["code"], "rate_limited");
    }
    // Somebody else is not affected, and nobody is saved by name.
    assert_eq!(read(&apps[0], "/v1/apps", Some(CAROL)).await.status, 200);
    let clients: Vec<String> = sqlx::query_scalar("SELECT client FROM rate_limits")
        .fetch_all(&first.store.pool)
        .await
        .unwrap();
    assert!(
        clients
            .iter()
            .all(|c| c.len() == 64 && c.chars().all(|c| c.is_ascii_hexdigit())),
        "{clients:?}"
    );

    seed_app(&first, "alice", "live-app", &[], "linux-x86_64", true).await;
    let ((a, _), (b, _)) = (serve(first.clone()).await, serve(second).await);
    let path = "/v1/apps/live-app/events/stream";
    let open = Sse::open(&a, path, ALICE, None).await;
    let refused = reqwest::Client::new()
        .get(format!("{b}{path}"))
        .bearer_auth(ALICE)
        .send()
        .await
        .unwrap();
    assert_eq!(refused.status(), 429);
    drop(open);
    let closed = wait_for(
        async || one::<i64>(&first.store, "SELECT COUNT(*) FROM open_streams").await == 0,
        5,
    )
    .await;
    assert!(closed, "a closed stream still counts");
    Sse::open(&b, path, ALICE, None).await;
}

/// The bytes and the signature are saved, not made again: what one copy signed
/// is what every other copy serves, also one that starts later.
#[tokio::test]
async fn a_package_signed_before_is_served_unchanged_by_another_copy() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = config(dir.path());
    let first = open_state(cfg.clone()).await;
    seed_app(&first, "alice", "ring", &[], "linux-x86_64", true).await;
    let resolve = "/v1/apps/ring/resolve?target=linux-x86_64&channel=development";
    let before = read(&router(first.clone()), resolve, None).await.body;
    let saved = document(&first.store).await;
    drop(first);

    let second = open_state(cfg).await;
    let app = router(second.clone());
    assert_eq!(document(&second.store).await, saved);
    let resolved = read(&app, resolve, None).await.body;
    assert_eq!(resolved, before);
    let package = &second.store.app("ring").await.unwrap().packages[0];
    let (base, _task) = serve(second.clone()).await;
    let download = reqwest::get(format!(
        "{base}/v1/apps/ring/packages/{}/download",
        package.id
    ))
    .await
    .unwrap();
    assert_eq!(download.status(), 200);
    assert_eq!(
        download.headers()["content-length"],
        package.size.to_string().as_str()
    );
    let bytes = download.bytes().await.unwrap();
    assert_eq!(&bytes[..], b"package for ring linux-x86_64");
    assert_eq!(store::hash(&bytes), package.sha256);

    let keys = read(&app, "/.well-known/silicon-apps-keys.json", None).await;
    let signature = &resolved["signature"];
    let public_key = keys.body["keys"]
        .as_array()
        .unwrap()
        .iter()
        .find(|key| key["key_id"] == signature["key_id"])
        .unwrap()["public_key"]
        .as_str()
        .unwrap()
        .to_owned();
    let m = &signature["manifest"];
    let message = signing::release_message(&ReleaseFields {
        app_id: "ring",
        target: "linux-x86_64",
        version: m["version"].as_str().unwrap(),
        channel: m["channel"].as_str().unwrap(),
        sha256: &store::hash(&bytes),
        size: bytes.len() as u64,
        release_id: m["release_id"].as_str().unwrap(),
        install_script_sha256: m["install_script_sha256"].as_str(),
    });
    assert!(signing::verify(
        &public_key,
        &message,
        signature["signature"].as_str().unwrap()
    ));
}

#[tokio::test]
async fn a_copy_that_stops_says_so_first_and_ends_its_streams() {
    let dir = tempfile::tempdir().unwrap();
    let (first, second) = copies(dir.path(), |cfg| cfg.stop_delay = Duration::from_secs(2)).await;
    seed_app(&first, "alice", "live-app", &[], "linux-x86_64", true).await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let server = tokio::spawn(silicon_apps_server::serve(first, listener, async move {
        let _ = stopped.await;
    }));
    let http = reqwest::Client::new();
    let status = async |path: &str| {
        let r = http.get(format!("{base}{path}")).send().await.unwrap();
        r.status().as_u16()
    };
    assert_eq!(status("/readyz").await, 200);
    assert_eq!(status("/health").await, 200);
    assert_eq!(status("/healthz").await, 200);
    let mut stream = Sse::open(&base, "/v1/apps/live-app/events/stream", ALICE, None).await;
    assert!(stream.next(Duration::from_millis(300)).await.is_none());

    let began = std::time::Instant::now();
    stop.send(()).unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    // No new requests should come, but those that still do are answered.
    assert_eq!(status("/readyz").await, 503);
    assert_eq!(status("/healthz").await, 200);
    assert_eq!(status("/v1/apps").await, 200);
    // The stream ends, so its client connects again, to another copy.
    assert!(stream.next(Duration::from_secs(10)).await.is_none());
    server.await.unwrap().unwrap();
    let took = began.elapsed();
    assert!(
        (Duration::from_secs(2)..Duration::from_secs(10)).contains(&took),
        "{took:?}"
    );
    assert_eq!(read(&router(second), "/readyz", None).await.status, 200);
}

#[tokio::test]
async fn a_copy_refuses_a_database_that_was_not_prepared_for_it() {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = config(dir.path());
    let message = async |cfg: &Config| AppState::new(cfg.clone()).await.err().unwrap().message;
    let empty = tempfile::tempdir().unwrap();
    let mut unprepared = config(empty.path());
    create_database(&unprepared).await;
    assert!(message(&unprepared).await.contains("apps-server migrate"));
    unprepared.database_url = "postgres://nobody@127.0.0.1:1/nothing".into();
    let unreachable = message(&unprepared).await;
    assert!(!unreachable.contains("nobody"), "{unreachable}");

    let (id, seed) = {
        let (line, _) = signing::generate("before");
        let (id, seed) = line.split_once(':').unwrap();
        (id.to_owned(), seed.to_owned())
    };
    cfg.signing_keys = Some(format!("{id}:{seed}"));
    drop(open_state(cfg.clone()).await);
    // `migrate` can always run again.
    silicon_apps_server::migrate(&cfg).await.unwrap();
    AppState::new(cfg.clone()).await.unwrap();
    let (next, _) = signing::generate("next");
    cfg.signing_keys = Some(format!("{next},{id}:{seed}"));
    let refused = message(&cfg).await;
    assert!(refused.contains("`next`"), "{refused}");
    silicon_apps_server::migrate(&cfg).await.unwrap();
    AppState::new(cfg).await.unwrap();
}
