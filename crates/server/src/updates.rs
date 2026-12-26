//! One question for many installed apps: which of them have something new?
//!
//! The answer names only the apps that need something, so "nothing new" is an
//! empty answer. Every app follows exactly the rules of a single `resolve`.
use crate::{
    Shared, auth,
    error::{ApiError, Result},
    model::{APP_ID, CATALOG_AUDIENCE, Catalog, Identity},
    ratelimit::ClientKey,
    store::Store,
};
use axum::http::{HeaderMap, Method};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;

pub const MAX_ITEMS: usize = 100;

#[derive(Deserialize)]
struct Question {
    items: Vec<Item>,
}
#[derive(Deserialize)]
struct Item {
    app_id: String,
    channel: String,
    target: String,
    /// The release that is installed now.
    release_id: String,
}

pub async fn handle(
    s: &Shared,
    headers: &HeaderMap,
    client: &ClientKey,
    raw: &[u8],
) -> Result<Value> {
    let items = question(raw)?;
    // The limits count apps, not questions. The question itself was counted as one.
    let more = items.len().saturating_sub(1) as u32;
    if more > 0
        && let Some(decision) = s.limiter.check(client, false, more).await
        && !decision.allowed
    {
        return Err(decision.error());
    }
    let catalog = s.store.catalog().await?;
    let mut answers: Vec<_> = items.iter().map(|i| answer(&catalog, i, None)).collect();
    // Public apps need no sign-in. Accounts and Organizations are asked only
    // when an app is not public, and then once for all of them.
    if answers.iter().any(hidden) {
        match caller(s, headers).await {
            Ok(None) => {}
            Ok(Some(who)) => {
                for (item, answer) in items.iter().zip(&mut answers).filter(|(_, a)| hidden(a)) {
                    *answer = self::answer(&catalog, item, Some(&who));
                }
            }
            // A sign-in that is over concerns only the apps that need one.
            Err(e) => {
                for answer in answers.iter_mut().filter(|a| hidden(a)) {
                    *answer = Err(e.clone());
                }
            }
        }
    }
    let (mut changed, mut unavailable) = (vec![], vec![]);
    for (item, answer) in items.iter().zip(answers) {
        let about = |more: (&str, Value)| {
            let mut value =
                json!({"app_id":item.app_id,"channel":item.channel,"target":item.target});
            value[more.0] = more.1;
            value
        };
        match answer {
            Ok(None) => {}
            Ok(Some((release_id, version))) => {
                let mut value = about(("release_id", release_id));
                value["version"] = version;
                changed.push(value);
            }
            Err(e) => unavailable.push(about((
                "error",
                json!({"status":e.status.as_u16(),"code":e.code,"message":e.message,"hint":e.hint,"details":e.details}),
            ))),
        }
    }
    Ok(json!({"changed":changed,"unavailable":unavailable}))
}
/// Who asks, checked exactly like for a single `resolve`.
async fn caller(s: &Shared, headers: &HeaderMap) -> Result<Option<Identity>> {
    let Some(token) = auth::bearer(s, headers).await? else {
        return Ok(None);
    };
    let who = auth::authoring_identity(s, Some(&token), &Method::GET, "apps/any/resolve").await?;
    if let Some(who) = &who
        && who.app_audience != CATALOG_AUDIENCE
    {
        crate::integrations::refresh_identity(s, who).await?;
    }
    Ok(who)
}
fn question(raw: &[u8]) -> Result<Vec<Item>> {
    let Question { items } = serde_json::from_slice(raw).map_err(|_| {
        ApiError::bad(
            "Send {\"items\":[{\"app_id\",\"channel\",\"target\",\"release_id\"}]} with a text in every field.",
        )
    })?;
    if items.len() > MAX_ITEMS {
        return Err(ApiError::bad(format!(
            "One question names at most {MAX_ITEMS} apps. Split it."
        )));
    }
    Ok(items)
}
/// The app is not there for this caller: it may be private, deleted or never have existed.
fn hidden(answer: &Result<Option<(Value, Value)>>) -> bool {
    matches!(answer, Err(e) if e.code == "not_found")
}
/// `None` when the installed release is still the latest one, else what a
/// single `resolve` would now install.
fn answer(
    catalog: &Catalog,
    item: &Item,
    who: Option<&Identity>,
) -> Result<Option<(Value, Value)>> {
    // Silicon Apps was called `apps` up to 0.1.8.
    let id = match item.app_id.as_str() {
        "apps" => APP_ID,
        id => id,
    };
    // Most apps are current, and that needs no resolved release.
    if let Some(app) = catalog.apps.get(id)
        && app.visible(who)
        && matches!(item.channel.as_str(), "production" | "development")
        && app
            .latest(&item.channel)
            .is_some_and(|r| r.id == item.release_id)
    {
        return Ok(None);
    }
    let q = BTreeMap::from([
        ("channel".into(), item.channel.clone()),
        ("target".into(), item.target.clone()),
    ]);
    let mut found = Store::read_from(catalog, &format!("apps/{id}/resolve"), &q, who)?;
    let release = &mut found["release"];
    Ok((release["id"] != item.release_id.as_str())
        .then(|| (release["id"].take(), release["version"].take())))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(app_id: &str, release_id: &str) -> Item {
        Item {
            app_id: app_id.into(),
            channel: "production".into(),
            target: "linux-x86_64".into(),
            release_id: release_id.into(),
        }
    }
    /// The question is refused as a whole only when it cannot be read.
    #[test]
    fn a_question_has_a_size_and_a_form() {
        let one = json!({"app_id":"a","channel":"production","target":"t","release_id":"r"});
        let ask = |v: Value| question(v.to_string().as_bytes()).map(|items| items.len());
        assert_eq!(ask(json!({"items":[]})).unwrap(), 0);
        assert_eq!(ask(json!({"items":vec![&one; 100]})).unwrap(), 100);
        assert!(ask(json!({"items":vec![&one; 101]})).is_err());
        assert!(ask(json!({"items":[{"app_id":"a"}]})).is_err());
        assert!(ask(json!([one])).is_err());
    }
    #[test]
    fn a_missing_app_and_a_path_in_its_name_get_the_same_answer() {
        let catalog = Catalog::default();
        for name in [
            "nobody",
            "",
            "..",
            "apps",
            "nobody/reviews",
            "a/packages/b/download?x",
        ] {
            let error = answer(&catalog, &item(name, "r1"), None).unwrap_err();
            assert_eq!(error.code, "not_found", "{name}");
            assert!(hidden(&Err(error)));
        }
    }
}
