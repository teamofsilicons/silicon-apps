//! CLI and MCP are independent distribution choices. Review requests are
//! private, coalesced and independent of the public user rating.
mod common;
use axum::{Router, http::StatusCode};
use common::*;
use serde_json::{Value, json};
use silicon_apps_server::Shared;

async fn get(app: &Router, path: &str, token: Option<&str>) -> Value {
    let response = send(app, "GET", path, token, None, None, &[]).await;
    assert_eq!(response.status, 200, "{path} {}", response.body);
    response.body
}

async fn write(
    app: &Router,
    method: &str,
    path: &str,
    token: &str,
    body: Value,
    key: &str,
) -> Value {
    let (status, value) = call(
        app,
        method,
        path,
        Some(token),
        body,
        Some(&format!("test-{key}")),
    )
    .await;
    assert!(status.is_success(), "{path}: {status} {value}");
    value
}

fn mails(state: &Shared) -> u32 {
    state
        .store
        .lock()
        .unwrap()
        .connection
        .query_row(
            "SELECT count(*) FROM outbox WHERE kind='mail.friendliness'",
            [],
            |row| row.get(0),
        )
        .unwrap()
}

#[tokio::test]
async fn publication_delivers_one_private_request_through_the_accounts_bridge() {
    use axum::{Json, http::HeaderMap, routing::post};
    use silicon_apps_server::{AppState, start_background};
    use std::time::Duration;
    let (tx, mut rx) = tokio::sync::mpsc::channel(2);
    let bridge = Router::new().route(
        "/v1/internal/apps/mail",
        post(move |headers: HeaderMap, Json(body): Json<Value>| {
            let tx = tx.clone();
            async move {
                tx.send((headers, body)).await.unwrap();
                Json(json!({"status":"queued"}))
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = config(dir.path());
    cfg.accounts_url = format!("http://{}", listener.local_addr().unwrap());
    cfg.accounts_service_token = Some("test-only-service-token".into());
    let state = AppState::new(cfg).unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, bridge).await.unwrap() });
    seed_app(
        &state,
        "alice",
        "paperdesk",
        &["jobs"],
        "linux-x86_64",
        true,
    );
    let app = silicon_apps_server::router(state.clone());
    let pending = write(
        &app,
        "POST",
        "/v1/apps/paperdesk/friendliness",
        ALICE,
        json!({}),
        "again",
    )
    .await;
    assert_eq!(mails(&state), 1);
    start_background(state.clone()).await.unwrap();
    let (headers, body) = tokio::time::timeout(Duration::from_secs(5), rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(headers.contains_key("idempotency-key"));
    assert_eq!(
        body,
        json!({"kind":"mail.friendliness","body":{"request_id":pending["id"],"app_id":"paperdesk","reason":"published"}})
    );
    server.abort();
}

#[tokio::test]
async fn mcp_only_publishing_and_safe_resolution() {
    let (_dir, state, app) = fresh();
    write(&app,"POST","/v1/apps",ALICE,json!({"app_id":"paperdesk","name":"Paper Desk","description":"d".repeat(205),"tagline":"A helpful desk"}),"create").await;
    write(
        &app,
        "PATCH",
        "/v1/apps/paperdesk",
        ALICE,
        json!({"interface_api_documentation_url":"https://example.org/docs"}),
        "details",
    )
    .await;
    let endpoint = "/v1/apps/paperdesk/mcp";
    let publish = "/v1/apps/paperdesk/publish";
    let body = json!({"endpoint":{"url":"https://example.org/mcp","oauth":true}});
    for (n, invalid) in [
        json!({"url":"http://example.com/mcp"}),
        json!({"url":"https://127.0.0.1/mcp"}),
        json!({"url":"https://example.org?key=no"}),
        json!({"url":"https://user@example.org/mcp"}),
        json!({"command":"echo"}),
        json!({"url":"https://example.org/mcp","headers":{"x":"secret"}}),
    ]
    .into_iter()
    .enumerate()
    {
        let result = call(
            &app,
            "PUT",
            endpoint,
            Some(ALICE),
            json!({"endpoint":invalid}),
            Some(&format!("invalid-{n}")),
        )
        .await;
        assert_eq!(result.0, StatusCode::BAD_REQUEST, "{result:?}");
    }
    assert!(
        !call(
            &app,
            "POST",
            publish,
            Some(ALICE),
            json!({}),
            Some("test-mcp-empty")
        )
        .await
        .0
        .is_success()
    );
    assert!(
        !call(
            &app,
            "PUT",
            endpoint,
            Some(BOB),
            body.clone(),
            Some("test-mcp-other")
        )
        .await
        .0
        .is_success()
    );
    let saved = write(&app, "PUT", endpoint, ALICE, body.clone(), "connect").await;
    assert!(
        !call(
            &app,
            "POST",
            "/v1/apps/paperdesk/friendliness",
            Some(ALICE),
            json!({}),
            Some("test-mcp-early")
        )
        .await
        .0
        .is_success()
    );
    assert_eq!(mails(&state), 0);
    assert_eq!(
        get(&app, "/v1/apps/paperdesk/readiness", Some(ALICE)).await["required_commands"],
        json!([])
    );
    let published = write(&app, "POST", publish, ALICE, json!({}), "publish").await;
    let request = &published["friendliness_request"];
    assert_eq!(request["reason"], "published");
    let public = get(&app, "/v1/apps/paperdesk", None).await;
    assert!(public.get("friendliness_request").is_none());
    assert!(public["silicon_friendly_level"].is_null());
    let resolve = "/v1/apps/paperdesk/resolve?target=macos-aarch64";
    assert_eq!(
        send(&app, "GET", resolve, None, None, None, &[])
            .await
            .status,
        404
    );
    for variant in ["auto", "mcp"] {
        let result = get(&app, &format!("{resolve}&variant={variant}"), None).await;
        assert_eq!(result["variant"], "mcp");
        assert_eq!(result["mcp"], saved["mcp"]);
    }
    for suffix in [
        "&variant=mcp&version=1.0.0",
        "&variant=mcp&channel=development",
        "&variant=unknown",
    ] {
        assert_eq!(
            send(
                &app,
                "GET",
                &format!("{resolve}{suffix}"),
                None,
                None,
                None,
                &[]
            )
            .await
            .status,
            400
        );
    }
    assert_eq!(
        call(
            &app,
            "PUT",
            endpoint,
            Some(ALICE),
            json!({"endpoint":null}),
            Some("test-mcp-remove")
        )
        .await
        .0,
        409
    );
    let unchanged = write(&app, "PUT", endpoint, ALICE, body, "same").await;
    assert_eq!(unchanged["mcp"], saved["mcp"]);
    let changed = write(
        &app,
        "PUT",
        endpoint,
        ALICE,
        json!({"endpoint":{"url":"https://new.example.org/mcp"}}),
        "different",
    )
    .await;
    assert_ne!(changed["friendliness_request"]["id"], request["id"]);
    assert_eq!(mails(&state), 1);
}

#[tokio::test]
async fn independent_reviews_rank_before_pagination_and_coalesce_requests() {
    let (_dir, state, app) = fresh();
    state
        .store
        .lock()
        .unwrap()
        .reviewers
        .extend(["alice".into(), "bob".into()]);
    for id in ["atlas", "beta-app", "zebra"] {
        seed_app(&state, "alice", id, &["writing"], "linux-x86_64", true);
    }
    let route = "/v1/apps/atlas/friendliness";
    let decide = "/v1/friendliness/atlas";
    let queue = "/v1/friendliness";
    assert_eq!(mails(&state), 3);
    for token in [None, Some(CAROL)] {
        assert!(
            !send(&app, "GET", queue, token, None, None, &[])
                .await
                .status
                .is_success()
        );
    }
    assert_eq!(
        get(&app, queue, Some(BOB)).await["items"]
            .as_array()
            .unwrap()
            .len(),
        3
    );
    let first = write(&app, "POST", route, ALICE, json!({}), "request1").await;
    assert_eq!(first["reason"], "published");
    assert_eq!(
        first,
        write(&app, "POST", route, ALICE, json!({}), "request2").await
    );
    assert_eq!(mails(&state), 3);
    assert_eq!(
        call(
            &app,
            "POST",
            route,
            Some(ALICE),
            json!({"level":3}),
            Some("test-mcp-set")
        )
        .await
        .0,
        400
    );
    let decision = json!({"level":2,"request_id":first["id"]});
    for token in [ALICE, CAROL] {
        assert_eq!(
            call(
                &app,
                "PUT",
                decide,
                Some(token),
                decision.clone(),
                Some("test-mcp-self")
            )
            .await
            .0,
            403
        );
    }
    for n in [0, 4, 257] {
        let bad = json!({"level":n,"request_id":first["id"]});
        assert_eq!(
            call(
                &app,
                "PUT",
                decide,
                Some(BOB),
                bad,
                Some(&format!("test-bad{n}"))
            )
            .await
            .0,
            400
        );
    }
    write(&app, "PUT", decide, BOB, decision.clone(), "approve").await;
    let repeat = write(&app, "POST", route, ALICE, json!({}), "again").await;
    assert_eq!(repeat["reason"], "manual");
    assert_eq!(mails(&state), 4);
    assert_eq!(
        call(
            &app,
            "PUT",
            decide,
            Some(BOB),
            decision,
            Some("test-mcp-stale")
        )
        .await
        .0,
        409
    );
    let zebra = write(
        &app,
        "POST",
        "/v1/apps/zebra/friendliness",
        ALICE,
        json!({}),
        "request3",
    )
    .await;
    write(
        &app,
        "PUT",
        "/v1/friendliness/zebra",
        BOB,
        json!({"request_id":zebra["id"],"level":3}),
        "award",
    )
    .await;
    let page = get(&app, "/v1/apps?q=writing&min_level=2&limit=1", None).await;
    assert_eq!(page["items"][0]["app_id"], "zebra");
    assert_eq!(page["total"], 2);
    assert_eq!(
        get(&app, "/v1/apps?q=writing&min_level=2&offset=1", None).await["items"][0]["app_id"],
        "atlas"
    );
    assert_eq!(
        get(&app, "/v1/apps?q=writing&min_level=3", None).await["total"],
        1
    );
    // An app still in the queue remains discoverable, even with no award.
    let all = get(&app, "/v1/apps?q=writing", None).await;
    assert_eq!(all["total"], 3);
    assert_eq!(all["items"][2]["app_id"], "beta-app");
    assert!(all["items"][2]["silicon_friendly_level"].is_null());
    assert_eq!(
        get(&app, "/v1/apps?q=writing&min_level=1", None).await["total"],
        2
    );
    assert_eq!(
        send(&app, "GET", "/v1/apps?min_level=4", None, None, None, &[])
            .await
            .status,
        400
    );
    write(
        &app,
        "PUT",
        decide,
        BOB,
        json!({"request_id":repeat["id"],"level":null}),
        "decline",
    )
    .await;
    // Declining a badge must not remove the published listing.
    let declined = get(&app, "/v1/apps?q=atlas", None).await;
    assert_eq!(declined["items"][0]["app_id"], "atlas");
    assert!(declined["items"][0]["silicon_friendly_level"].is_null());
    assert_eq!(
        get(&app, "/v1/apps?q=atlas&min_level=1", None).await["total"],
        0
    );
    write(
        &app,
        "PUT",
        "/v1/apps/zebra/mcp",
        ALICE,
        json!({"endpoint":{"url":"https://zebra.example.org/mcp"}}),
        "change",
    )
    .await;
    assert!(get(&app, "/v1/apps/zebra", None).await["silicon_friendly_level"].is_null());
    assert_eq!(mails(&state), 5);
}
