//! Full links the catalog saved before the backends had addresses of their own.
//! The old addresses are websites now and no longer answer these paths. What is
//! saved stays as it is, because an earlier version of the server may still
//! read it: old links are pointed at the backend only in answers.
use serde_json::Value;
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
/// Where answers show a link: in these fields, and anywhere in these groups.
const LINKS: &[&str] = &[
    "logo",
    "banner",
    "pfp_url",
    "logo_url",
    "organization_logo_url",
    "interface_api_documentation_url",
];
const GROUPS: &[&str] = &["carousel", "links"];
/// Never touched: events, uploaded documents, and values that belong to apps.
const LEFT_ALONE: &[&str] = &[
    "data",
    "interface_use_cases",
    "interface_license",
    "user_storage",
    "schema",
];

/// The address that answers this link today.
pub fn current(link: &str) -> String {
    for (old, path, new) in MOVED {
        if let Some(rest) = link.strip_prefix(old)
            && rest.starts_with(path)
        {
            return format!("{new}{rest}");
        }
    }
    link.to_owned()
}
/// Whether two links lead to the same place, whatever address they were saved with.
pub fn same(a: &str, b: &str) -> bool {
    a == b || current(a) == current(b)
}

fn each_text(value: &mut Value, change: &mut impl FnMut(&mut String)) {
    match value {
        Value::String(text) => change(text),
        Value::Array(items) => items.iter_mut().for_each(|item| each_text(item, change)),
        Value::Object(fields) => fields
            .values_mut()
            .for_each(|field| each_text(field, change)),
        _ => {}
    }
}
/// Point the links in an answer at the addresses that work today.
pub fn show(value: &mut Value) {
    match value {
        Value::Array(items) => items.iter_mut().for_each(show),
        Value::Object(fields) => {
            for (name, field) in fields {
                let name = name.as_str();
                if LEFT_ALONE.contains(&name) {
                    continue;
                }
                if GROUPS.contains(&name) || LINKS.contains(&name) && field.is_string() {
                    each_text(field, &mut |link| *link = current(link));
                } else {
                    show(field);
                }
            }
        }
        _ => {}
    }
}
pub fn shown(mut value: Value) -> Value {
    show(&mut value);
    value
}
/// The link to save when somebody sends `sent` while `saved` is there: sending
/// back what an answer showed changes nothing.
pub fn keep(saved: &str, sent: &str) -> String {
    if same(saved, sent) { saved } else { sent }.to_owned()
}
/// The same for a group of links, wherever in the group each one was.
pub fn keep_all(saved: &Value, mut sent: Value) -> Value {
    let mut known = vec![];
    each_text(&mut saved.clone(), &mut |link| known.push(link.clone()));
    each_text(&mut sent, &mut |link| {
        if !known.contains(link)
            && let Some(kept) = known.iter().find(|kept| same(kept, link))
        {
            *link = kept.clone();
        }
    });
    sent
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn answers_show_the_new_address_and_sending_it_back_keeps_the_saved_one() {
        let (old, new) = (endpoints::APPS_PAGES, endpoints::APPS_BACKEND);
        let saved = json!({"logo":format!("{old}/v1/a"),"banner":format!("{old}/logo.png"),
            "links":{"website":old,"custom":[{"label":"API","url":format!("{old}/openapi.json")}]},
            "items":[{"data":{"logo":format!("{old}/v1/a")}}]});
        let answer = shown(saved.clone());
        assert_eq!(answer["logo"], format!("{new}/v1/a"));
        assert_eq!(answer["banner"], saved["banner"]);
        assert_eq!(answer["links"]["website"], old);
        assert_eq!(
            answer["links"]["custom"][0]["url"],
            format!("{new}/openapi.json")
        );
        assert_eq!(answer["items"], saved["items"], "events stay as they were");
        assert_eq!(
            keep_all(&saved["links"], answer["links"].clone()),
            saved["links"]
        );
        for sent in [&saved["logo"], &answer["logo"]] {
            assert_eq!(
                keep(saved["logo"].as_str().unwrap(), sent.as_str().unwrap()),
                format!("{old}/v1/a")
            );
        }
        assert_eq!(keep(&format!("{old}/v1/a"), "/v1/b"), "/v1/b");
    }
}
