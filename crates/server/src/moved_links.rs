//! Full links the catalog saved before the backends had addresses of their own.
//! The old addresses are websites now and no longer answer these paths, so each
//! start points what is left of them at the backend that does.
use crate::{
    error::Result,
    model::{new_id, now},
    store::Store,
};
use rusqlite::{TransactionBehavior, params};
use serde_json::{Value, json};
use silicon_apps_package::endpoints;

const MOVED: &[(&str, &str, &str)] = &[
    (
        endpoints::ACCOUNTS_PAGES,
        "/v1/photos/",
        endpoints::ACCOUNTS_BACKEND,
    ),
    (endpoints::APPS_PAGES, "/v1/", endpoints::APPS_BACKEND),
    (
        endpoints::APPS_PAGES,
        "/openapi.json",
        endpoints::APPS_BACKEND,
    ),
];

fn follow(link: &mut String) -> usize {
    for (old, path, new) in MOVED {
        if let Some(rest) = link.strip_prefix(old)
            && rest.starts_with(path)
        {
            *link = format!("{new}{rest}");
            return 1;
        }
    }
    0
}
fn follow_all(value: &mut Value) -> usize {
    match value {
        Value::String(link) => follow(link),
        Value::Array(items) => items.iter_mut().map(follow_all).sum(),
        Value::Object(fields) => fields.values_mut().map(follow_all).sum(),
        _ => 0,
    }
}

/// How many links changed. Finds nothing on every start after the first.
pub fn update(store: &mut Store) -> Result<usize> {
    let mut catalog = store.catalog()?;
    let mut changed = 0;
    let mut logos = vec![];
    for (id, app) in &mut catalog.apps {
        if follow(&mut app.logo) > 0 {
            changed += 1;
            logos.push(id.clone());
        }
        changed += follow(&mut app.banner);
        changed += app.carousel.iter_mut().map(follow_all).sum::<usize>();
        changed += follow_all(&mut app.links);
        changed += [
            &mut app.organization_logo_url,
            &mut app.interface_api_documentation_url,
        ]
        .into_iter()
        .chain(app.authors.iter_mut().map(|author| &mut author.pfp_url))
        .flatten()
        .map(follow)
        .sum::<usize>();
    }
    if changed == 0 {
        return Ok(0);
    }
    let tx = store
        .connection
        .transaction_with_behavior(TransactionBehavior::Immediate)?;
    tx.execute(
        "UPDATE catalog SET document=?1 WHERE id=1",
        [serde_json::to_string(&catalog).unwrap()],
    )?;
    for id in logos {
        // Accounts shows the same logo when somebody signs in to the app.
        tx.execute(
            "INSERT INTO outbox(id,kind,body,created_at) VALUES(?1,'accounts.sync',?2,?3)",
            params![new_id(), json!({"app_id":id}).to_string(), now()],
        )?;
    }
    tx.commit()?;
    Ok(changed)
}
