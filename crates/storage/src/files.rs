//! Packages and pictures. A file is never replaced: its name holds the SHA-256
//! of its bytes, and saving the same bytes again changes nothing.

use aws_sdk_s3::{
    Client,
    error::{ProvideErrorMetadata, SdkError},
    primitives::ByteStream,
    types::ChecksumMode,
};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use bytes::Bytes;
use sha2::{Digest as _, Sha256};
use std::{
    io,
    path::{Path, PathBuf},
    time::Duration,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

pub const PACKAGE_TYPE: &str = "application/gzip";

/// Where one package archive is, by the SHA-256 of its bytes.
pub fn package_key(sha256: &str) -> String {
    format!("packages/{sha256}")
}
/// Where one picture or video of an app is, by the SHA-256 of its bytes.
pub fn media_key(app_id: &str, sha256: &str) -> String {
    format!("media/{app_id}/{sha256}")
}

#[derive(Debug, thiserror::Error)]
pub enum FileError {
    /// Something else is already saved under this name. Nothing was changed.
    #[error("another file is already saved as {0}")]
    Different(String),
    #[error("file storage: {0}")]
    Storage(String),
}
pub type Result<T> = std::result::Result<T, FileError>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileInfo {
    pub size: u64,
    /// Lowercase hex, as in the catalog.
    pub sha256: String,
    pub content_type: String,
}
pub struct OpenFile {
    pub info: FileInfo,
    /// The bytes in order, read as they are needed and never all in memory.
    pub body: ByteStream,
}

#[derive(Clone)]
pub enum Files {
    S3 {
        client: Client,
        bucket: String,
    },
    /// A folder on this computer, for local development and tests only. The
    /// content type of `NAME` is in `NAME.mime`.
    Folder(PathBuf),
}

/// The bytes to save. They can be read again when the storage asks for a second try.
enum Source<'a> {
    Bytes(Bytes),
    File(&'a Path),
}
impl Source<'_> {
    async fn stream(&self) -> Result<ByteStream> {
        match self {
            Self::Bytes(bytes) => Ok(ByteStream::from(bytes.clone())),
            Self::File(path) => ByteStream::from_path(path)
                .await
                .map_err(|e| FileError::Storage(e.to_string())),
        }
    }
}

impl Files {
    /// The storage the settings ask for: `APPS_FILES_BUCKET` with an optional
    /// `APPS_FILES_ENDPOINT`, or `APPS_FILES_DIR` for a folder. `setting` reads
    /// one of them, such as `|name| std::env::var(name).ok()`.
    pub async fn from_settings(setting: impl Fn(&str) -> Option<String>) -> Result<Self> {
        let setting = |name: &str| setting(name).filter(|value| !value.trim().is_empty());
        match (setting("APPS_FILES_BUCKET"), setting("APPS_FILES_DIR")) {
            (Some(bucket), None) => {
                Ok(Self::s3(&bucket, setting("APPS_FILES_ENDPOINT").as_deref()).await)
            }
            (None, Some(folder)) => Ok(Self::Folder(folder.into())),
            _ => Err(FileError::Storage(
                "set either APPS_FILES_BUCKET or APPS_FILES_DIR".into(),
            )),
        }
    }
    /// Sign-in comes from the SDK's normal chain. `endpoint` is only for S3
    /// services other than Amazon's, such as the one in tests.
    pub async fn s3(bucket: &str, endpoint: Option<&str>) -> Self {
        let shared = aws_config::load_from_env().await;
        let mut config = aws_sdk_s3::config::Builder::from(&shared);
        if let Some(endpoint) = endpoint {
            config = config.endpoint_url(endpoint).force_path_style(true);
        }
        Self::S3 {
            client: Client::from_conf(config.build()),
            bucket: bucket.into(),
        }
    }
    /// Save new bytes. The same bytes and type again are fine; anything else
    /// under this name is [`FileError::Different`].
    pub async fn save(&self, key: &str, bytes: Bytes, content_type: &str) -> Result<()> {
        let info = FileInfo {
            size: bytes.len() as u64,
            sha256: hex::encode(Sha256::digest(&bytes)),
            content_type: content_type.into(),
        };
        self.save_source(key, Source::Bytes(bytes), info).await
    }
    /// Save a file from the disk without reading it into memory. `info` must
    /// be measured from the same file; the storage checks the SHA-256 again.
    pub async fn save_file(&self, key: &str, path: &Path, info: FileInfo) -> Result<()> {
        self.save_source(key, Source::File(path), info).await
    }
    async fn save_source(&self, key: &str, source: Source<'_>, info: FileInfo) -> Result<()> {
        if !safe_key(key) {
            return Err(FileError::Storage(format!("{key:?} is not a safe name")));
        }
        if !safe_type(&info.content_type) {
            return Err(FileError::Storage(format!("{key} has no usable type")));
        }
        match self {
            Self::S3 { client, bucket } => {
                let checksum = STANDARD.encode(
                    hex::decode(&info.sha256).map_err(|e| FileError::Storage(e.to_string()))?,
                );
                let mut tries = 0;
                loop {
                    let sent = client
                        .put_object()
                        .bucket(bucket)
                        .key(key)
                        .if_none_match("*")
                        .content_type(&info.content_type)
                        .content_length(info.size as i64)
                        .checksum_sha256(&checksum)
                        .body(source.stream().await?)
                        .send()
                        .await;
                    let error = match sent {
                        Ok(_) => return Ok(()),
                        Err(error) => error,
                    };
                    // Somebody saved it before (412), or is saving it at this moment (409).
                    if !matches!(status(&error), Some(409 | 412)) {
                        return Err(storage(&error));
                    }
                    match self.info(key).await? {
                        Some(found) if found == info => return Ok(()),
                        Some(_) => return Err(FileError::Different(key.into())),
                        // The other one did not finish, so this copy has to.
                        None if tries < 5 => {
                            tries += 1;
                            tokio::time::sleep(Duration::from_millis(100 << tries)).await;
                        }
                        None => return Err(storage(&error)),
                    }
                }
            }
            Self::Folder(folder) => save_in_folder(folder, key, source, info).await,
        }
    }
    /// Size, SHA-256 and type, or `None` when there is no such file.
    pub async fn info(&self, key: &str) -> Result<Option<FileInfo>> {
        match self {
            Self::S3 { client, bucket } => {
                let found = client
                    .head_object()
                    .bucket(bucket)
                    .key(key)
                    .checksum_mode(ChecksumMode::Enabled)
                    .send()
                    .await;
                match found {
                    Ok(o) => Ok(Some(describe(
                        key,
                        o.content_length(),
                        o.checksum_sha256(),
                        o.content_type(),
                    )?)),
                    Err(e) if status(&e) == Some(404) => Ok(None),
                    Err(e) => Err(storage(&e)),
                }
            }
            Self::Folder(folder) => Ok(read_from_folder(folder, key).await?.map(|(info, _)| info)),
        }
    }
    /// Open a file for reading, or `None` when there is no such file.
    pub async fn open(&self, key: &str) -> Result<Option<OpenFile>> {
        match self {
            Self::S3 { client, bucket } => {
                let found = client
                    .get_object()
                    .bucket(bucket)
                    .key(key)
                    .checksum_mode(ChecksumMode::Enabled)
                    .send()
                    .await;
                match found {
                    Ok(o) => Ok(Some(OpenFile {
                        info: describe(
                            key,
                            o.content_length(),
                            o.checksum_sha256(),
                            o.content_type(),
                        )?,
                        body: o.body,
                    })),
                    Err(e) if matches!(status(&e), Some(404)) => Ok(None),
                    Err(e) => Err(storage(&e)),
                }
            }
            Self::Folder(folder) => {
                let Some((info, path)) = read_from_folder(folder, key).await? else {
                    return Ok(None);
                };
                let body = Source::File(&path).stream().await?;
                Ok(Some(OpenFile { info, body }))
            }
        }
    }
}

/// Letters, digits, `-`, `_` and `.` between single slashes. No part starts
/// with a dot, so no name leads out of the folder or hits a file still being
/// written, and `.mime` is only for the types.
fn safe_key(key: &str) -> bool {
    key.len() <= 1024
        && !key.ends_with(".mime")
        && key.split('/').all(|part| {
            !part.is_empty()
                && !part.starts_with('.')
                && part
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
        })
}
/// What an HTTP header can carry unchanged.
fn safe_type(content_type: &str) -> bool {
    !content_type.is_empty()
        && content_type.trim() == content_type
        && content_type.bytes().all(|b| (b' '..=b'~').contains(&b))
}
fn type_path(file: &Path) -> PathBuf {
    let mut name = file.as_os_str().to_owned();
    name.push(".mime");
    name.into()
}
fn disk(error: io::Error) -> FileError {
    FileError::Storage(error.to_string())
}

/// A file still being written. It goes away when it did not get its final name.
struct Temporary(PathBuf);
impl Drop for Temporary {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

async fn save_in_folder(
    folder: &Path,
    key: &str,
    source: Source<'_>,
    info: FileInfo,
) -> Result<()> {
    let file = folder.join(key);
    let parent = file.parent().unwrap_or(folder).to_owned();
    tokio::fs::create_dir_all(&parent).await.map_err(disk)?;
    let temporary = Temporary(parent.join(format!(".{}.tmp", uuid::Uuid::new_v4())));
    let mut options = tokio::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    options.mode(0o600);
    let mut out = options.open(&temporary.0).await.map_err(disk)?;
    let mut body = source.stream().await?;
    let (mut hash, mut size) = (Sha256::new(), 0);
    while let Some(part) = body.next().await {
        let part = part.map_err(|e| FileError::Storage(e.to_string()))?;
        hash.update(&part);
        size += part.len() as u64;
        out.write_all(&part).await.map_err(disk)?;
    }
    out.sync_all().await.map_err(disk)?;
    drop(out);
    if size != info.size || hex::encode(hash.finalize()) != info.sha256 {
        return Err(FileError::Storage(format!(
            "the bytes for {key} do not match their SHA-256"
        )));
    }
    let (folder, key) = (folder.to_owned(), key.to_owned());
    tokio::task::spawn_blocking(move || publish(&folder, &key, &file, &parent, temporary, &info))
        .await
        .map_err(|e| FileError::Storage(e.to_string()))?
}
/// Give a complete file its final name. One program at a time, also over
/// several programs: the system frees the lock when a program stops.
fn publish(
    folder: &Path,
    key: &str,
    file: &Path,
    parent: &Path,
    temporary: Temporary,
    info: &FileInfo,
) -> Result<()> {
    let lock = std::fs::File::create(folder.join(".lock")).map_err(disk)?;
    lock.lock().map_err(disk)?;
    let types = type_path(file);
    if file.try_exists().map_err(disk)? {
        let same = std::fs::read(&types).is_ok_and(|t| t == info.content_type.as_bytes())
            && same_bytes(file, &temporary.0).map_err(disk)?;
        return if same {
            Ok(())
        } else {
            Err(FileError::Different(key.into()))
        };
    }
    // The type first: whoever sees the file also finds its type. A type
    // without a file is left from a crash and may be written again.
    let new_types = Temporary(parent.join(format!(".{}.tmp", uuid::Uuid::new_v4())));
    let mut out = std::fs::File::create_new(&new_types.0).map_err(disk)?;
    io::Write::write_all(&mut out, info.content_type.as_bytes()).map_err(disk)?;
    out.sync_all().map_err(disk)?;
    std::fs::rename(&new_types.0, &types).map_err(disk)?;
    // A hard link never replaces a file.
    std::fs::hard_link(&temporary.0, file).map_err(disk)?;
    #[cfg(unix)]
    std::fs::File::open(parent)
        .and_then(|d| d.sync_all())
        .map_err(disk)?;
    Ok(())
}
fn same_bytes(one: &Path, two: &Path) -> io::Result<bool> {
    let hash = |path: &Path| -> io::Result<_> {
        let mut hash = Sha256::new();
        io::copy(&mut std::fs::File::open(path)?, &mut hash)?;
        Ok(hash.finalize())
    };
    Ok(hash(one)? == hash(two)?)
}
/// Measure a file from its bytes. `None` when there is no such file.
async fn read_from_folder(folder: &Path, key: &str) -> Result<Option<(FileInfo, PathBuf)>> {
    if !safe_key(key) {
        return Ok(None);
    }
    let path = folder.join(key);
    let mut file = match tokio::fs::File::open(&path).await {
        Ok(file) => file,
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
            ) =>
        {
            return Ok(None);
        }
        Err(e) => return Err(disk(e)),
    };
    if !file.metadata().await.map_err(disk)?.is_file() {
        return Ok(None);
    }
    let content_type = tokio::fs::read_to_string(type_path(&path))
        .await
        .map_err(|_| FileError::Storage(format!("{key} was saved without its type")))?;
    let (mut hash, mut size) = (Sha256::new(), 0);
    let mut buffer = vec![0; 256 * 1024];
    loop {
        let n = file.read(&mut buffer).await.map_err(disk)?;
        if n == 0 {
            break;
        }
        hash.update(&buffer[..n]);
        size += n as u64;
    }
    let info = FileInfo {
        size,
        sha256: hex::encode(hash.finalize()),
        content_type,
    };
    Ok(Some((info, path)))
}

fn describe(
    key: &str,
    size: Option<i64>,
    sha256: Option<&str>,
    content_type: Option<&str>,
) -> Result<FileInfo> {
    let missing = |what: &str| FileError::Storage(format!("{key} was saved without its {what}"));
    Ok(FileInfo {
        size: size
            .and_then(|n| u64::try_from(n).ok())
            .ok_or_else(|| missing("size"))?,
        sha256: hex::encode(
            STANDARD
                .decode(sha256.ok_or_else(|| missing("SHA-256"))?)
                .map_err(|_| missing("SHA-256"))?,
        ),
        content_type: content_type.ok_or_else(|| missing("type"))?.into(),
    })
}
fn status<E>(error: &SdkError<E>) -> Option<u16> {
    error.raw_response().map(|r| r.status().as_u16())
}
fn storage<E: ProvideErrorMetadata>(error: &SdkError<E>) -> FileError {
    FileError::Storage(match (error.code(), status(error)) {
        (Some(code), _) => code.to_owned(),
        (None, Some(status)) => format!("HTTP {status}"),
        (None, None) => "no answer".into(),
    })
}
