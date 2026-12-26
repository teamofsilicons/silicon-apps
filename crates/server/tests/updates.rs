//! `POST /v1/updates` answers for many installed apps exactly like one `resolve` for each.
mod common;
use axum::Router;
use common::*;
use serde_json::{Value, json};

const LINUX: &str = "linux-x86_64";

fn item(app_id: &str, channel: &str, target: &str, release_id: &str) -> Value {
    json!({"app_id":app_id,"channel":channel,"target":target,"release_id":release_id})
}
/// Without an `Idempotency-Key`: nothing is changed.
async fn ask(app: &Router, token: Option<&str>, items: Vec<Value>) -> Response {
    let body = Some(json!({"items":items}));
    send(app, "POST", "/v1/updates", token, body, None, &[]).await
}

#[tokio::test]
async fn one_question_answers_like_a_resolve_for_every_app() {
    let (_dir, state, app) = fresh().await;
    let (_, development) = seed_app(&state, "alice", "atlas", &["writing"], LINUX, true).await;
    let (_, hidden) = seed_app(&state, "alice", "hidden-app", &["writing"], LINUX, false).await;
    let (status, production) = call(
        &app,
        "POST",
        &format!("/v1/apps/atlas/releases/{development}/promote"),
        Some(ALICE),
        json!({"version":"1.0.0"}),
        Some("promote-atlas"),
    )
    .await;
    assert_eq!(status, 200, "{production}");
    let production = production["id"].as_str().unwrap();

    let mut items = vec![];
    for (app_id, installed) in [
        ("atlas", [production, development.as_str(), "older"]),
        ("hidden-app", [hidden.as_str(), "older", ""]),
        ("nobody", ["older", "", "x"]),
    ] {
        for channel in ["production", "development", "nightly"] {
            for target in [LINUX, "macos-x86_64", "toaster"] {
                items.extend(installed.map(|release| item(app_id, channel, target, release)));
            }
        }
    }
    for token in [None, Some(ALICE), Some(BOB)] {
        let (mut changed, mut unavailable) = (vec![], vec![]);
        for one in &items {
            let text = |name: &str| one[name].as_str().unwrap();
            let path = format!(
                "/v1/apps/{}/resolve?channel={}&target={}",
                text("app_id"),
                text("channel"),
                text("target")
            );
            let resolved = send(&app, "GET", &path, token, None, None, &[]).await;
            let mut about = one.clone();
            if resolved.status == 200 {
                let release = &resolved.body["release"];
                if release["id"] != one["release_id"] {
                    about["release_id"] = release["id"].clone();
                    about["version"] = release["version"].clone();
                    changed.push(about);
                }
            } else if resolved.body["error"]["code"] == "target_unavailable"
                && one["release_id"]
                    .as_str()
                    .is_some_and(|id| id == production || id == development)
                && one["release_id"] == current(&app, token, one).await
            {
                // The installed release is still the latest one, so there is nothing to do.
            } else {
                about.as_object_mut().unwrap().remove("release_id");
                about["error"] = resolved.body["error"].clone();
                about["error"]["status"] = json!(resolved.status.as_u16());
                unavailable.push(about);
            }
        }
        let answer = ask(&app, token, items.clone()).await;
        assert_eq!(answer.status, 200, "{}", answer.body);
        assert_eq!(answer.body["changed"], json!(changed), "{token:?}");
        assert_eq!(answer.body["unavailable"], json!(unavailable), "{token:?}");
    }

    // Who may not see an app learns nothing about it.
    let mut both = ask(
        &app,
        Some(BOB),
        vec![
            item("hidden-app", "development", LINUX, &hidden),
            item("nobody", "development", LINUX, &hidden),
        ],
    )
    .await
    .body["unavailable"]
        .clone();
    assert_eq!(both[0]["error"], both[1]["error"]);
    assert_eq!(both[0]["error"]["status"], 404);
    // Nothing new is an empty answer.
    both = ask(
        &app,
        None,
        vec![item("atlas", "production", LINUX, production)],
    )
    .await
    .body;
    assert_eq!(both, json!({"changed":[],"unavailable":[]}));
}
/// The latest release on the item's channel, asked with a target that every release has.
async fn current(app: &Router, token: Option<&str>, one: &Value) -> Value {
    let path = format!(
        "/v1/apps/{}/resolve?channel={}&target={LINUX}",
        one["app_id"].as_str().unwrap(),
        one["channel"].as_str().unwrap()
    );
    send(app, "GET", &path, token, None, None, &[]).await.body["release"]["id"].clone()
}

#[tokio::test]
async fn every_app_counts_and_a_question_has_a_size() {
    let dir = tempfile::tempdir().unwrap();
    let mut settings = config(dir.path());
    settings.rate_limit_reads_per_minute = 10;
    let app = silicon_apps_server::router(open_state(settings).await);
    let five = || vec![item("nobody", "production", LINUX, "r"); 5];
    for _ in 0..2 {
        assert_eq!(ask(&app, Some(ALICE), five()).await.status, 200);
    }
    let refused = ask(&app, Some(ALICE), five()).await;
    assert_eq!(refused.status, 429);
    assert_eq!(refused.body["error"]["code"], "rate_limited");
    // The changes of the same person are counted apart, and so is everybody else.
    assert_eq!(ask(&app, Some(BOB), five()).await.status, 200);

    let (_dir, _state, app) = fresh().await;
    let many = |n| vec![item("nobody", "production", LINUX, "r"); n];
    assert_eq!(ask(&app, None, many(0)).await.status, 200);
    assert_eq!(ask(&app, None, many(100)).await.status, 200);
    assert_eq!(ask(&app, None, many(101)).await.status, 400);
    let wrong = vec![json!({"app_id":"nobody"})];
    assert_eq!(ask(&app, None, wrong).await.status, 400);
}
