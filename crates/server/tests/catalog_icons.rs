mod common;
use common::*;

use serde_json::{Value, json};
use silicon_apps_server::catalog_presentation;

#[tokio::test]
async fn icon_correction_preserves_user_edits_and_retries_atomically() {
    let (_dir, state, _router) = fresh().await;
    seed_app(&state, "alice", "template", &[], "linux-x86_64", true).await;
    let store = &state.store;
    let mut catalog = (*store.catalog().await.unwrap()).clone();
    let template = catalog.apps["template"].clone();
    let manifest: Value =
        serde_json::from_str(include_str!("../data/catalog-presentation-2026-11.json")).unwrap();
    let ids = [
        "briefcase",
        "dm",
        "ring",
        "silicon-writings",
        "ting",
        "write",
    ];
    for id in ids {
        let mut app = template.clone();
        app.app_id = id.into();
        app.tagline = "An author edited this after the first rollout".into();
        let logo = &manifest[id]["logo"];
        // Ring already has its corrected artwork in this partially updated fixture.
        app.logo = logo["previous_rollout_url"]
            .as_str()
            .unwrap_or_else(|| logo["url"].as_str().unwrap())
            .into();
        catalog.apps.insert(id.into(), app);
    }
    let old_write = std::mem::replace(
        &mut catalog.apps.get_mut("write").unwrap().logo,
        "an-author-changed-this".into(),
    );
    let saved = serde_json::to_string(&catalog).unwrap();
    put_catalog(&store, &saved).await;
    run(
        store,
        "INSERT INTO catalog_presentation_updates VALUES ('2026-11-taglines-and-logos','original')",
    )
    .await;
    let pending = async || -> i64 {
        one(
            store,
            "SELECT count(*) FROM outbox WHERE kind='accounts.sync'",
        )
        .await
    };
    let queued = pending().await;

    assert!(catalog_presentation::apply(store).await.is_err());
    assert_eq!(
        serde_json::to_string(&store.catalog().await.unwrap()).unwrap(),
        saved
    );
    assert_eq!(pending().await, queued);

    catalog.apps.get_mut("write").unwrap().logo = old_write;
    put_catalog(&store, serde_json::to_string(&catalog).unwrap()).await;
    let result = catalog_presentation::apply(store).await.unwrap();
    assert_eq!(result["taglines"], 0);
    assert_eq!(result["logos"], 5);
    let updated = store.catalog().await.unwrap();
    assert_eq!(updated.apps["ting"].logo, "");
    assert!(updated.apps["ring"].logo.contains("/app-logos/ring-"));
    for id in ids {
        assert_eq!(
            updated.apps[id].logo,
            manifest[id]["logo"]["url"].as_str().unwrap()
        );
        assert_eq!(updated.apps[id].tagline, catalog.apps[id].tagline);
    }
    assert_eq!(
        catalog_presentation::apply(store).await.unwrap(),
        json!({"already_applied":true})
    );
    assert_eq!(pending().await, queued + 5);
}
