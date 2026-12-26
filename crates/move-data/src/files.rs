//! Packages and pictures: find them in the old folder, copy them, compare them.

use crate::{
    new::Same,
    value::{Checksum, Value},
};
use anyhow::{Context as _, Result, anyhow, bail};
use sha2::{Digest as _, Sha256};
use silicon_apps_storage::files::{FileInfo, Files, PACKAGE_TYPE, media_key, package_key};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};
use tokio::{io::AsyncReadExt as _, task::JoinSet};

/// Files that are copied or compared at the same time.
const AT_ONCE: usize = 8;

/// One file of the old folder that goes over.
#[derive(Clone, Debug)]
pub struct OldFile {
    pub path: PathBuf,
    /// Its name, which is also the SHA-256 it must have.
    pub sha256: String,
    pub content_type: String,
}
/// What is in the old folder. The names are those in the new storage.
#[derive(Default, Debug)]
pub struct Found {
    pub files: BTreeMap<String, OldFile>,
    /// Not copied, with the reason.
    pub left: Vec<String>,
}
/// What was measured from the bytes, by name.
pub type Measured = BTreeMap<String, FileInfo>;

pub fn is_sha256(name: &str) -> bool {
    name.len() == 64 && name.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}
fn is_leftover(name: &str) -> bool {
    name.starts_with('.') && name.ends_with(".tmp")
}
/// A SQLite database or one of the files that SQLite puts next to it. An old
/// copy such as `apps.sqlite.before` is something else.
fn is_database(name: &str, database: &str) -> bool {
    !database.is_empty()
        && name
            .strip_prefix(database)
            .is_some_and(|ending| matches!(ending, "" | "-wal" | "-shm" | "-journal"))
}
/// The entries of a folder by name. `None` when there is no such folder.
fn entries(folder: &Path) -> Result<Option<BTreeMap<String, std::fs::FileType>>> {
    let kind = match std::fs::symlink_metadata(folder) {
        Ok(found) => found,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e).with_context(|| format!("cannot read {}", folder.display())),
    };
    if !kind.is_dir() {
        bail!("{} is not a folder", folder.display());
    }
    let mut found = BTreeMap::new();
    for entry in
        std::fs::read_dir(folder).with_context(|| format!("cannot read {}", folder.display()))?
    {
        let entry = entry.with_context(|| format!("cannot read {}", folder.display()))?;
        let name = entry
            .file_name()
            .into_string()
            .map_err(|name| anyhow!("{} has the odd name {name:?}", folder.display()))?;
        found.insert(name, entry.file_type()?);
    }
    Ok(Some(found))
}

pub fn find(folder: &Path, database: &Path) -> Result<Found> {
    let mut found = Found::default();
    let database = database.file_name().and_then(|n| n.to_str()).unwrap_or("");
    let top = entries(folder)?.ok_or_else(|| anyhow!("there is no folder {}", folder.display()))?;
    for name in top.keys() {
        found.left.push(match name.as_str() {
            "packages" | "media" => continue,
            "signing-keys" => format!("{name}: private keys come from the server's settings"),
            name if is_database(name, "apps.sqlite") || is_database(name, database) => {
                format!("{name}: its rows are copied, not the file")
            }
            name if name == "backup-objects.json"
                || name == "manifest.json"
                || name.starts_with("backup-") =>
            {
                format!("{name}: belongs to the old backup")
            }
            "telemetry" => format!("{name}: from a very old version, nothing reads it any more"),
            name => format!("{name}: UNKNOWN, look at it before the old folder goes away"),
        });
    }
    let packages = folder.join("packages");
    for (name, kind) in entries(&packages)?.unwrap_or_default() {
        let path = packages.join(&name);
        if is_leftover(&name) {
            found
                .left
                .push(format!("packages/{name}: an upload that never finished"));
        } else if !kind.is_file() || !is_sha256(&name) {
            bail!(
                "{} is not a package, and this program does not know what it is",
                path.display()
            );
        } else {
            found.files.insert(
                package_key(&name),
                OldFile {
                    path,
                    sha256: name,
                    content_type: PACKAGE_TYPE.into(),
                },
            );
        }
    }
    let media = folder.join("media");
    for (app, kind) in entries(&media)?.unwrap_or_default() {
        let folder = media.join(&app);
        let good = app
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_'));
        if !kind.is_dir() || !good {
            bail!(
                "{} is not the folder of an app, and this program does not know what it is",
                folder.display()
            );
        }
        let all = entries(&folder)?.unwrap_or_default();
        for (name, kind) in &all {
            let path = folder.join(name);
            if is_leftover(name) {
                found
                    .left
                    .push(format!("media/{app}/{name}: an upload that never finished"));
                continue;
            }
            let sha256 = name.strip_suffix(".mime").unwrap_or(name);
            if !kind.is_file() || !is_sha256(sha256) {
                bail!(
                    "{} is not a picture, and this program does not know what it is",
                    path.display()
                );
            }
            if name.ends_with(".mime") {
                if !all.contains_key(sha256) {
                    found.left.push(format!(
                        "media/{app}/{name}: a type without its picture, which the old server cannot show either"
                    ));
                }
                continue;
            }
            let type_file = format!("{name}.mime");
            if !all.contains_key(&type_file) {
                found.left.push(format!(
                    "media/{app}/{name}: a picture without its type, which the old server cannot show either"
                ));
                continue;
            }
            let content_type = std::fs::read(folder.join(&type_file))
                .with_context(|| format!("cannot read {}", folder.join(&type_file).display()))?;
            let content_type = String::from_utf8(content_type)
                .ok()
                .filter(|t| {
                    !t.is_empty() && t.trim() == t && t.bytes().all(|b| (b' '..=b'~').contains(&b))
                })
                .ok_or_else(|| {
                    anyhow!("{} does not hold a type", folder.join(&type_file).display())
                })?;
            found.files.insert(
                media_key(&app, name),
                OldFile {
                    path,
                    sha256: name.clone(),
                    content_type,
                },
            );
        }
    }
    Ok(found)
}

/// Read the whole old file. Its SHA-256 must be its name.
async fn measure(file: &OldFile) -> Result<FileInfo> {
    let wrong = || format!("cannot read {}", file.path.display());
    let mut open = tokio::fs::File::open(&file.path)
        .await
        .with_context(wrong)?;
    let mut hash = Sha256::new();
    let mut size = 0;
    let mut buffer = vec![0; 1024 * 1024];
    loop {
        let n = open.read(&mut buffer).await.with_context(wrong)?;
        if n == 0 {
            break;
        }
        hash.update(&buffer[..n]);
        size += n as u64;
    }
    let sha256 = hex::encode(hash.finalize());
    if sha256 != file.sha256 {
        bail!(
            "{} is damaged: its bytes do not match its name",
            file.path.display()
        );
    }
    Ok(FileInfo {
        size,
        sha256,
        content_type: file.content_type.clone(),
    })
}
/// Copy one file, unless it is there already.
async fn copy(files: &Files, name: &str, file: &OldFile) -> Result<FileInfo> {
    let info = measure(file).await?;
    match files
        .info(name)
        .await
        .with_context(|| format!("cannot look for {name}"))?
    {
        Some(there) if there == info => {}
        Some(_) => bail!("{name} is already in the new storage, but it is not the same file"),
        None => files
            .save_file(name, &file.path, info.clone())
            .await
            .with_context(|| format!("cannot save {name}"))?,
    }
    Ok(info)
}
/// Download the whole new file and measure it. What the storage says about it must match too.
async fn download(files: &Files, name: &str) -> Result<FileInfo> {
    let open = files
        .open(name)
        .await
        .with_context(|| format!("cannot open {name} in the new storage"))?
        .ok_or_else(|| anyhow!("{name} is missing in the new storage"))?;
    let mut hash = Sha256::new();
    let mut size = 0;
    let mut body = open.body;
    while let Some(part) = body.next().await {
        let part = part.map_err(|_| anyhow!("{name} cannot be read whole from the new storage"))?;
        hash.update(&part);
        size += part.len() as u64;
    }
    let read = FileInfo {
        size,
        sha256: hex::encode(hash.finalize()),
        content_type: open.info.content_type.clone(),
    };
    if read != open.info {
        bail!("{name}: the new storage describes other bytes than it sends");
    }
    Ok(read)
}
async fn compare(files: &Files, name: &str, file: &OldFile) -> Result<FileInfo> {
    let old = measure(file).await?;
    let new = download(files, name).await?;
    let wrong = [
        (old.sha256 != new.sha256, "bytes are"),
        (old.size != new.size, "size is"),
        (old.content_type != new.content_type, "type is"),
    ];
    if let Some((_, what)) = wrong.iter().find(|(wrong, _)| *wrong) {
        bail!("{name}: its {what} not the same in the new storage");
    }
    Ok(new)
}

#[derive(Clone, Copy, PartialEq)]
enum Work {
    Measure,
    Copy,
    Compare,
}
async fn each(files: &Files, found: &Found, work: Work) -> Result<Measured> {
    let mut waiting = found.files.iter();
    let mut running = JoinSet::new();
    let mut done = Measured::new();
    let mut said = 0;
    loop {
        while running.len() < AT_ONCE {
            let Some((name, file)) = waiting.next() else {
                break;
            };
            let (files, name, file) = (files.clone(), name.clone(), file.clone());
            running.spawn(async move {
                let info = match work {
                    Work::Measure => measure(&file).await,
                    Work::Copy => copy(&files, &name, &file).await,
                    Work::Compare => compare(&files, &name, &file).await,
                }?;
                anyhow::Ok((name, info))
            });
        }
        let Some(result) = running.join_next().await else {
            return Ok(done);
        };
        let (name, info) = result.context("a file task stopped")??;
        done.insert(name, info);
        if work != Work::Measure && (done.len() == found.files.len() || done.len() >= said + 100) {
            said = done.len();
            let word = if work == Work::Copy {
                "Copied"
            } else {
                "Compared"
            };
            println!("{word} {said} of {} files", found.files.len());
        }
    }
}
/// Read every old file once and check it against its name.
pub async fn measure_all(files: &Files, found: &Found) -> Result<Measured> {
    each(files, found, Work::Measure).await
}
pub async fn copy_all(files: &Files, found: &Found) -> Result<Measured> {
    each(files, found, Work::Copy).await
}
/// Read every file on both sides again, the new ones by downloading them.
pub async fn compare_all(files: &Files, found: &Found) -> Result<Measured> {
    each(files, found, Work::Compare).await
}
/// Two lines for the table at the end.
pub fn same(found: &Found, new: &Measured) -> Vec<Same> {
    ["packages", "media"]
        .map(|folder| {
            let start = format!("{folder}/");
            let mut sum = Checksum::new(folder);
            let mut count = 0;
            for (name, info) in new.iter().filter(|(name, _)| name.starts_with(&start)) {
                sum.row(&[
                    Value::Text(name.clone()),
                    Value::Integer(info.size as i64),
                    Value::Text(info.sha256.clone()),
                    Value::Text(info.content_type.clone()),
                ]);
                count += 1;
            }
            Same {
                name: format!("folder {folder}"),
                old: found
                    .files
                    .keys()
                    .filter(|name| name.starts_with(&start))
                    .count() as u64,
                new: count,
                checksum: sum.finish(),
            }
        })
        .into()
}
