//! Where uploads wait. Packages and media go to disk as they arrive, so many or
//! slow uploads do not fill the server's memory. Whoever holds the gate of the
//! store then reads one of them back into memory to check and store it.
use crate::error::{ApiError, Result};
use axum::{
    body::{Body, Bytes, HttpBody},
    http::StatusCode,
};
use http_body_util::BodyExt;
use serde_json::json;
use std::{
    collections::HashMap,
    io::{Read, Seek},
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::io::AsyncWriteExt;

const GIB: u64 = 1024 * 1024 * 1024;
/// The most disk that waiting uploads may take, together and for one account.
/// `tmp` in `deploy/pod.yaml` has to be larger than this.
const MAX_WAITING_BYTES: u64 = 2 * GIB;
const MAX_ACCOUNT_BYTES: u64 = GIB;
/// A sender this slow gives its place to others.
const DEADLINE: Duration = Duration::from_secs(30 * 60);

type Held = Arc<Mutex<HashMap<String, u64>>>;
pub struct Uploads {
    /// The disk space promised to each account's waiting uploads.
    held: Held,
    deadline: Duration,
}
struct Reservation {
    held: Held,
    account: String,
    bytes: u64,
}
/// A complete upload on disk. The file has no name, so it disappears with this
/// value, or with the process.
pub struct Waiting {
    file: std::fs::File,
    size: u64,
    _reservation: Reservation,
}
impl Default for Uploads {
    fn default() -> Self {
        Self {
            held: Held::default(),
            deadline: DEADLINE,
        }
    }
}
impl Uploads {
    fn reserve(&self, account: &str, bytes: u64) -> Result<Reservation> {
        let mut held = self.held.lock().unwrap();
        let mine = held.get(account).copied().unwrap_or(0);
        let message = if mine + bytes > MAX_ACCOUNT_BYTES {
            "This account already has as many uploads in progress as Silicon Apps accepts at once."
        } else if held.values().sum::<u64>() + bytes > MAX_WAITING_BYTES {
            "Silicon Apps is receiving as many uploads as it can hold at once."
        } else {
            held.insert(account.to_owned(), mine + bytes);
            return Ok(Reservation {
                held: self.held.clone(),
                account: account.to_owned(),
                bytes,
            });
        };
        let mut error = ApiError::new(
            StatusCode::TOO_MANY_REQUESTS,
            "too_many_uploads",
            message,
            "Wait for an upload to finish (Retry-After), then retry with the same Idempotency-Key.",
        );
        error.details = json!({"retry_after_seconds":30});
        Err(error)
    }
    /// Write an upload of at most `limit` bytes to disk as it arrives.
    pub async fn receive(
        &self,
        account: &str,
        body: &mut Body,
        limit: u64,
        too_large: ApiError,
    ) -> Result<Waiting> {
        if body.size_hint().lower() > limit {
            return Err(too_large);
        }
        let announced = body.size_hint().upper().unwrap_or(limit).min(limit);
        let reservation = self.reserve(account, announced)?;
        let failed = |_| ApiError::unavailable("The upload could not be saved to disk.");
        let mut file = tokio::fs::File::from_std(tempfile::tempfile().map_err(failed)?);
        let mut size = 0;
        let arrive = async {
            while let Some(frame) = body.frame().await {
                let frame = frame
                    .map_err(|_| ApiError::bad("The upload ended before all of it arrived."))?;
                let Ok(data) = frame.into_data() else {
                    continue;
                };
                size += data.len() as u64;
                if size > limit {
                    return Err(too_large);
                }
                file.write_all(&data).await.map_err(failed)?;
            }
            file.flush().await.map_err(failed)
        };
        tokio::time::timeout(self.deadline, arrive)
            .await
            .map_err(|_| ApiError::bad("The upload took longer than 30 minutes."))??;
        Ok(Waiting {
            file: file.into_std().await,
            size,
            _reservation: reservation,
        })
    }
}
impl Waiting {
    /// The whole upload, in memory. Call this only while holding the gate of the store.
    pub async fn load(mut self) -> Result<Bytes> {
        tokio::task::spawn_blocking(move || {
            let mut bytes = Vec::with_capacity(self.size as usize);
            self.file.rewind()?;
            self.file.read_to_end(&mut bytes)?;
            Ok::<_, std::io::Error>(bytes.into())
        })
        .await
        .ok()
        .and_then(|read| read.ok())
        .ok_or_else(|| ApiError::unavailable("The upload could not be read back from disk."))
    }
}
impl Drop for Reservation {
    fn drop(&mut self) {
        let mut held = self.held.lock().unwrap();
        if let Some(bytes) = held.get_mut(&self.account) {
            *bytes -= self.bytes;
            if *bytes == 0 {
                held.remove(&self.account);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn waiting_uploads_are_limited_together_and_for_each_account() {
        let uploads = Uploads::default();
        let refused = |account: &str, bytes| match uploads.reserve(account, bytes) {
            Ok(_) => false,
            Err(error) => {
                assert_eq!(error.status, StatusCode::TOO_MANY_REQUESTS);
                true
            }
        };
        let alice = uploads.reserve("alice", GIB).unwrap();
        assert!(refused("alice", 1), "one account has a limit of its own");
        let bob = uploads.reserve("bob", GIB).unwrap();
        assert!(refused("carol", 1), "everyone together has a limit");
        drop(alice);
        assert!(!refused("carol", GIB), "finished uploads make room");
        assert!(refused("bob", 1));
        drop(bob);
        assert!(uploads.held.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn an_upload_that_is_too_slow_or_breaks_off_gives_up_its_space() {
        let uploads = Uploads {
            deadline: Duration::from_millis(50),
            ..Default::default()
        };
        let slow = futures_util::stream::pending::<std::io::Result<Bytes>>();
        let broken = futures_util::stream::iter([
            Ok(Bytes::from_static(b"some of it")),
            Err(std::io::Error::other("connection lost")),
        ]);
        for (mut body, reason) in [
            (Body::from_stream(slow), "longer than"),
            (Body::from_stream(broken), "ended before"),
        ] {
            let too_large = ApiError::bad("too large");
            let error = match uploads.receive("alice", &mut body, GIB, too_large).await {
                Ok(_) => panic!("an incomplete upload was accepted"),
                Err(error) => error,
            };
            assert!(error.message.contains(reason), "{}", error.message);
            assert!(uploads.held.lock().unwrap().is_empty());
        }
    }
}
