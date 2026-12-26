//! Operator-invoked, one-time update of the November 2026 public listings.
use crate::{
    error::{ApiError, Result},
    events,
    model::now,
    store::{Store, hash},
};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::Connection;
use std::collections::BTreeMap;

#[derive(Deserialize)]
struct Listing {
    tagline: String,
    logo: Option<Logo>,
}
#[derive(Deserialize)]
struct Logo {
    url: String,
    previous_sha256: String,
    previous_rollout_url: Option<String>,
}

pub async fn apply(store: &Store) -> Result<Value> {
    let entries: BTreeMap<String, Listing> =
        serde_json::from_str(include_str!("../data/catalog-presentation-2026-11.json"))
            .map_err(|_| ApiError::bad("The embedded catalog update is invalid."))?;
    let mut gate = store.gate().await?;
    let mut tx = gate.begin().await?;
    sqlx::query("CREATE TABLE IF NOT EXISTS catalog_presentation_updates (revision TEXT PRIMARY KEY, applied_at TEXT NOT NULL)")
        .execute(&mut *tx)
        .await?;
    let original = "2026-11-taglines-and-logos";
    let revision = "2026-11-18-maskable-icons";
    let (original_applied, corrected): (bool, bool) = sqlx::query_as(
        "SELECT EXISTS(SELECT 1 FROM catalog_presentation_updates WHERE revision=$1),
                EXISTS(SELECT 1 FROM catalog_presentation_updates WHERE revision=$2)",
    )
    .bind(original)
    .bind(revision)
    .fetch_one(&mut *tx)
    .await?;
    if corrected {
        return Ok(json!({"already_applied":true}));
    }
    let loaded = store.load_to_change(&mut tx).await?;
    let mut catalog = (*loaded.catalog).clone();
    let marks = events::marks(&catalog);
    let mut taglines = 0;
    let mut logos = 0;
    for (id, entry) in entries {
        // The correction only touches the six affected logos on an upgraded catalog.
        if original_applied && entry.logo.is_none() {
            continue;
        }
        let app = catalog
            .apps
            .get_mut(&id)
            .filter(|a| a.published && a.deleted_at.is_none())
            .ok_or_else(|| ApiError::conflict(format!("Expected published listing {id}.")))?;
        if !original_applied && !app.tagline.is_empty() && app.tagline != entry.tagline {
            return Err(ApiError::conflict(format!(
                "The tagline for {id} changed since preflight."
            )));
        }
        let mut changed = Vec::new();
        if !original_applied && app.tagline != entry.tagline {
            app.tagline = entry.tagline;
            changed.push("tagline");
            taglines += 1;
        }
        if let Some(logo) = entry.logo
            && app.logo != logo.url
        {
            let expected = if original_applied {
                logo.previous_rollout_url.as_deref()
            } else {
                None
            };
            let matches_previous = match expected {
                Some(url) => app.logo == url,
                None => hash(app.logo.as_bytes()) == logo.previous_sha256,
            };
            if !matches_previous {
                return Err(ApiError::conflict(format!(
                    "The logo for {id} changed since preflight."
                )));
            }
            app.logo = logo.url;
            changed.push("logo");
            logos += 1;
            crate::store::queue(&mut tx, "accounts.sync", &json!({"app_id":id})).await?;
        }
        if !changed.is_empty() {
            app.event(
                "system",
                "app.listing_updated",
                json!({"release":revision,"fields":changed}),
            );
        }
    }
    Store::save_catalog(&mut tx, &catalog, loaded.revision, &marks).await?;
    sqlx::query("INSERT INTO catalog_presentation_updates(revision,applied_at) VALUES($1,$3),($2,$3) ON CONFLICT DO NOTHING")
        .bind(original)
        .bind(revision)
        .bind(now())
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(json!({"taglines":taglines,"logos":logos,"revision":revision}))
}
