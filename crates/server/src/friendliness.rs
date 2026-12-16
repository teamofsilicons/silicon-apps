//! Pending requests are private to authors and reviewers. Only the assigned
//! level is public. A repeat request never boosts an app or duplicates mail.
use crate::{
    error::{ApiError, Result},
    model::{App, Identity, new_id, now},
    store::Store,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Friendliness {
    pub level: Option<u8>,
    pub pending: Option<Request>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Request {
    pub id: String,
    pub requested_at: String,
    pub reason: String,
}

impl Store {
    pub fn require_reviewer(&self, who: Option<&Identity>) -> Result<()> {
        let w = who.ok_or_else(ApiError::auth)?;
        if w.app_audience == crate::model::CATALOG_AUDIENCE || !self.reviewers.contains(&w.uuid) {
            return Err(ApiError::new(
                axum::http::StatusCode::FORBIDDEN,
                "reviewer_required",
                "Only a Silicon Apps reviewer may do this.",
                "An app author can request a review in Publishing.",
            ));
        }
        Ok(())
    }
}

pub fn request(
    app: &mut App,
    actor: &str,
    reason: &str,
    outbox: &mut Vec<(String, Value)>,
) -> Result<Value> {
    if !app.published {
        return Err(ApiError::bad("Publish the app to request a review."));
    }
    let already_queued = app.friendliness.pending.is_some();
    if reason != "endpoint_changed"
        && let Some(request) = &app.friendliness.pending
    {
        return Ok(json!(request));
    }
    let request = Request {
        id: new_id(),
        requested_at: now(),
        reason: reason.into(),
    };
    let data = json!({"app_id":app.app_id,"request_id":request.id,"reason":reason});
    // Invalidate a pending decision on an endpoint edit without letting a
    // publisher send a burst of notifications to the team.
    if !already_queued {
        outbox.push(("mail.friendliness".into(), data.clone()));
    }
    app.event(actor, "friendliness.requested", data);
    app.friendliness.pending = Some(request.clone());
    Ok(json!(request))
}

pub fn decide(app: &mut App, reviewer: &Identity, body: &Value) -> Result<Value> {
    if app.deleted_at.is_some() || !app.published {
        return Err(ApiError::missing());
    }
    if app.uses_organization_permissions(Some(reviewer)) && reviewer.publishing_error.is_some() {
        return Err(ApiError::unavailable(
            "Cannot verify the reviewer's author permissions.",
        ));
    }
    if app.is_author(Some(reviewer)) {
        return Err(ApiError::new(
            axum::http::StatusCode::FORBIDDEN,
            "independent_review_required",
            "Authors cannot review their own apps.",
            "Ask another team reviewer.",
        ));
    }
    let request = app
        .friendliness
        .pending
        .as_ref()
        .ok_or_else(|| ApiError::conflict("This app has no pending review."))?;
    if !body
        .as_object()
        .is_some_and(|o| o.len() == 2 && o.contains_key("level") && o.contains_key("request_id"))
    {
        return Err(ApiError::bad("Supply only request_id and level."));
    }
    if body["request_id"].as_str() != Some(&request.id) {
        return Err(ApiError::conflict(
            "This review is out of date. Refresh the queue.",
        ));
    }
    let level = match &body["level"] {
        Value::Null => None,
        v => Some(
            v.as_u64()
                .and_then(|n| u8::try_from(n).ok())
                .filter(|n| silicon_apps_package::SILICON_FRIENDLY_LEVELS.contains(n))
                .ok_or_else(|| {
                    ApiError::bad("Supply an integer level from 1 to 3, or null for no award.")
                })?,
        ),
    };
    let result =
        json!({"app_id":app.app_id,"request_id":request.id,"silicon_friendly_level":level});
    app.friendliness = Friendliness {
        level,
        pending: None,
    };
    app.event(&reviewer.uuid, "friendliness.reviewed", result.clone());
    Ok(result)
}
