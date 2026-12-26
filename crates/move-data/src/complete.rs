//! Is everything in the old folder? A copy or a download that is not complete
//! must stop the move, or the missing files would be lost without a word.

use crate::{
    files::{Found, is_sha256},
    value::Value,
};
use anyhow::{Context as _, Result, bail};
use sha2::{Digest as _, Sha256};
use silicon_apps_storage::files::{media_key, package_key};
use std::{collections::BTreeSet, path::Path};

fn is_app(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_'))
}

/// The files that the old catalog names, but that are not in the old folder.
/// `catalog` holds the rows of the table `catalog`.
pub fn missing(catalog: &[Vec<Value>], found: &Found) -> BTreeSet<String> {
    let Some([_, Value::Text(document)]) = catalog.first().map(Vec::as_slice) else {
        return BTreeSet::new();
    };
    let mut missing = BTreeSet::new();
    let parsed: serde_json::Value = serde_json::from_str(document).unwrap_or_default();
    let apps = parsed["apps"].as_object().into_iter().flatten();
    for package in apps.flat_map(|(_, app)| app["packages"].as_array().into_iter().flatten()) {
        let key = package_key(package["sha256"].as_str().unwrap_or("?"));
        if !found.files.contains_key(&key) {
            missing.insert(key);
        }
    }
    // Pictures are named by links such as /v1/apps/APP/media/SHA256. Written
    // again, the text has no escaped slashes.
    for link in parsed.to_string().split("/v1/apps/").skip(1) {
        let Some((app, rest)) = link.split_once("/media/") else {
            continue;
        };
        let Some(sha256) = rest.get(..64).filter(|name| is_sha256(name)) else {
            continue;
        };
        // Silicon Apps had the app ID `apps` before. Its old pictures stayed there.
        let there = found.files.contains_key(&media_key(app, sha256))
            || app == "silicon-apps" && found.files.contains_key(&media_key("apps", sha256));
        if is_app(app) && !there {
            missing.insert(media_key(app, sha256));
        }
    }
    missing
}

/// A backup has a list of all its files, `manifest.json`, next to its database.
/// Everything on it must be here. Returns whether there was a list.
pub fn check_backup(folder: &Path, database: &Path, sha256: Option<&str>) -> Result<bool> {
    let list = database.with_file_name("manifest.json");
    let text = match std::fs::read(&list) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e).with_context(|| format!("cannot read {}", list.display())),
    };
    let odd = || format!("{} is not the list of a backup", list.display());
    let parsed: serde_json::Value = serde_json::from_slice(&text).with_context(odd)?;
    let (Some(1), Some(objects)) = (parsed["version"].as_u64(), parsed["objects"].as_object())
    else {
        bail!(odd());
    };
    if parsed["database_sha256"].as_str() != sha256 {
        bail!(
            "{} is not the database that {} belongs to",
            database.display(),
            list.display()
        );
    }
    let mut wrong = vec![];
    for (name, about) in objects {
        let file = name.strip_suffix(".mime").unwrap_or(name);
        let good = match file.split('/').collect::<Vec<_>>().as_slice() {
            ["packages", sha256] => is_sha256(sha256) && file == name,
            ["media", app, sha256] => is_app(app) && is_sha256(sha256),
            _ => false,
        };
        if !good {
            bail!(
                "{} names {name:?}, and this program does not know what it is",
                list.display()
            );
        }
        let path = folder.join(name);
        // The bytes of packages and pictures are compared with their name later.
        let same = std::fs::metadata(&path)
            .is_ok_and(|found| found.is_file() && Some(found.len()) == about["size"].as_u64())
            && (file == name
                || std::fs::read(&path).is_ok_and(|bytes| {
                    Some(hex::encode(Sha256::digest(bytes)).as_str()) == about["sha256"].as_str()
                }));
        if !same {
            wrong.push(name);
        }
    }
    if let Some(first) = wrong.first() {
        bail!(
            "{} of {} files of this backup are missing in {} or are not the same, the first is {first}",
            wrong.len(),
            objects.len(),
            folder.display()
        );
    }
    Ok(true)
}
