//! The signatures of releases must stay valid, so they are checked on both sides.

use crate::{files::Measured, value::Value};
use anyhow::{Result, anyhow};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use ed25519_dalek::{Signature, VerifyingKey};
use silicon_apps_storage::files::package_key;
use std::collections::{BTreeMap, BTreeSet};

/// The exact text that the server signs for one package of one release, the
/// same as `release_message` in `crates/server/src/signing.rs`.
fn release_message(
    app: &str,
    release: &Fields,
    package: &Fields,
    script: Option<&str>,
) -> Option<String> {
    Some(format!(
        "silicon-apps-release-v1\napp_id={app}\ntarget={}\nversion={}\nchannel={}\nsha256={}\nsize={}\nrelease_id={}\ninstall_script_sha256={}\n",
        package.get("target")?.as_str()?,
        release.get("version")?.as_str()?,
        release.get("channel")?.as_str()?,
        package.get("sha256")?.as_str()?,
        package.get("size")?.as_u64()?,
        release.get("id")?.as_str()?,
        script.unwrap_or("none"),
    ))
}
type Fields = serde_json::Map<String, serde_json::Value>;

fn verify(public_key: &str, message: &str, signature: &str) -> bool {
    let key = || {
        let raw = <[u8; 32]>::try_from(STANDARD.decode(public_key.trim()).ok()?).ok()?;
        VerifyingKey::from_bytes(&raw).ok()
    };
    let signature = || Signature::from_slice(&STANDARD.decode(signature.trim()).ok()?).ok();
    match (key(), signature()) {
        (Some(key), Some(signature)) => {
            ed25519_dalek::Verifier::verify(&key, message.as_bytes(), &signature).is_ok()
        }
        _ => false,
    }
}

/// What the catalog says about packages and signatures.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Checked {
    /// One entry per signature, and whether it is valid for the package that is there.
    pub signatures: BTreeMap<String, bool>,
    /// Packages the catalog names, but whose file is not there.
    pub missing: BTreeSet<String>,
}
impl Checked {
    pub fn valid(&self) -> usize {
        self.signatures.values().filter(|valid| **valid).count()
    }
}

/// `catalog` and `keys` are the rows of the tables `catalog` and `signing_keys`,
/// `files` what was measured from the bytes on the same side.
pub fn check(catalog: &[Vec<Value>], keys: &[Vec<Value>], files: &Measured) -> Result<Checked> {
    let odd = || anyhow!("table catalog, row id=1: the document is not a catalog");
    let Some([_, Value::Text(document)]) = catalog.first().map(Vec::as_slice) else {
        return Err(odd());
    };
    let document: serde_json::Value = serde_json::from_str(document).map_err(|_| odd())?;
    let public_key = |id: &str| {
        keys.iter().find_map(|row| match row.as_slice() {
            [Value::Text(key), Value::Text(public), ..] if key == id => Some(public.as_str()),
            _ => None,
        })
    };
    let mut checked = Checked::default();
    let list = |value: &serde_json::Value, name: &str| -> Vec<Fields> {
        let items = value.get(name).and_then(|v| v.as_array());
        let items = items.into_iter().flatten().filter_map(|v| v.as_object());
        items.cloned().collect()
    };
    for (app_id, app) in document["apps"].as_object().ok_or_else(odd)? {
        let packages = list(app, "packages");
        let is_there = |package: &Fields| {
            let sha256 = package.get("sha256").and_then(|v| v.as_str()).unwrap_or("");
            files.get(&package_key(sha256)).is_some_and(|file| {
                file.sha256 == sha256
                    && package.get("size").and_then(|v| v.as_u64()) == Some(file.size)
            })
        };
        for package in &packages {
            if !is_there(package) {
                checked.missing.insert(format!(
                    "app {app_id}, package {} ({})",
                    package.get("id").and_then(|v| v.as_str()).unwrap_or("?"),
                    package
                        .get("sha256")
                        .and_then(|v| v.as_str())
                        .unwrap_or("?"),
                ));
            }
        }
        for release in list(app, "releases") {
            let Some(signatures) = release.get("signatures").and_then(|v| v.as_object()) else {
                continue;
            };
            for (package_id, signature) in signatures {
                let text = |name: &str| signature.get(name).and_then(|v| v.as_str());
                let package = packages
                    .iter()
                    .find(|p| p.get("id").and_then(|v| v.as_str()) == Some(package_id));
                let valid = || {
                    let package = package.filter(|p| is_there(p))?;
                    let message = release_message(
                        release.get("app_id")?.as_str()?,
                        &release,
                        package,
                        text("install_script_sha256"),
                    )?;
                    Some(
                        text("algorithm")? == "ed25519"
                            && verify(public_key(text("key_id")?)?, &message, text("signature")?),
                    )
                };
                let release_id = release.get("id").and_then(|v| v.as_str()).unwrap_or("?");
                checked.signatures.insert(
                    format!("app {app_id}, release {release_id}, package {package_id}"),
                    valid().unwrap_or(false),
                );
            }
        }
    }
    Ok(checked)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The text is written out here, so a change in the function shows.
    #[test]
    fn the_signed_text_is_the_one_the_server_signs() {
        let release =
            serde_json::json!({"id":"r1","app_id":"demo","version":"1.2.3","channel":"stable"});
        let package =
            serde_json::json!({"target":"linux-x86_64","sha256":"ab".repeat(32),"size":42});
        let (release, package) = (release.as_object().unwrap(), package.as_object().unwrap());
        let fixed = format!(
            "silicon-apps-release-v1\napp_id=demo\ntarget=linux-x86_64\nversion=1.2.3\nchannel=stable\nsha256={}\nsize=42\nrelease_id=r1\ninstall_script_sha256=none\n",
            "ab".repeat(32)
        );
        let message = release_message("demo", release, package, None).unwrap();
        assert_eq!(message, fixed);
        assert!(
            release_message("demo", release, package, Some("cd"))
                .unwrap()
                .ends_with("\ninstall_script_sha256=cd\n")
        );
        // Made with another program (Python), from the private key 07 07 ... 07.
        let public = "6kpsY+KcUgq+9VB7Ey7F+ZVHdq6+vnuSQh7qaRRG0iw=";
        let signature = "WOgvbqqaTdw9t68+769I1Jkqi3vmGeTNLnr/AxF73Ug8kI3IWHK3aLOm5/wezoXLNDG1whUHKSwweil1mqs+BA==";
        assert!(verify(public, &message, signature));
        assert!(!verify(
            &public,
            &message.replace("1.2.3", "1.2.4"),
            signature
        ));
        assert!(!verify(public, &message, "bm90IGEgc2lnbmF0dXJl"));
        assert!(!verify("", &message, signature));
    }
}
