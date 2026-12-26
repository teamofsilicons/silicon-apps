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
use std::path::{Path, PathBuf};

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

impl Files {
    /// Sign-in comes from the SDK's normal chain. `endpoint` is only for S3
    /// services other than Amazon's, such as MinIO in tests.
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
        self.save_body(key, ByteStream::from(bytes), info).await
    }
    /// Save a file from the disk without reading it into memory. `info` must
    /// be measured from the same file; the storage checks the SHA-256 again.
    pub async fn save_file(&self, key: &str, path: &Path, info: FileInfo) -> Result<()> {
        let body = ByteStream::from_path(path)
            .await
            .map_err(|e| FileError::Storage(e.to_string()))?;
        self.save_body(key, body, info).await
    }
    async fn save_body(&self, key: &str, body: ByteStream, info: FileInfo) -> Result<()> {
        match self {
            Self::S3 { client, bucket } => {
                let checksum = STANDARD.encode(
                    hex::decode(&info.sha256).map_err(|e| FileError::Storage(e.to_string()))?,
                );
                let sent = client
                    .put_object()
                    .bucket(bucket)
                    .key(key)
                    .if_none_match("*")
                    .content_type(&info.content_type)
                    .content_length(info.size as i64)
                    .checksum_sha256(checksum)
                    .body(body)
                    .send()
                    .await;
                match sent {
                    Ok(_) => Ok(()),
                    // Somebody saved it before, or at the same moment.
                    Err(e) if matches!(status(&e), Some(409 | 412)) => {
                        match self.info(key).await? {
                            Some(found) if found == info => Ok(()),
                            Some(_) => Err(FileError::Different(key.into())),
                            None => Err(storage(&e)),
                        }
                    }
                    Err(e) => Err(storage(&e)),
                }
            }
            Self::Folder(_folder) => todo!("same rules as S3, with a hard link"),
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
            Self::Folder(_folder) => todo!(),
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
            Self::Folder(_folder) => todo!(),
        }
    }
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
