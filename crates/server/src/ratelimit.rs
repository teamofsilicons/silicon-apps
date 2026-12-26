//! Per-client rate limits: token buckets for reads and writes, and a cap on
//! open event streams. Clients are identified by a hash of their bearer token
//! or session cookie, otherwise by their address. Requests that arrive from a
//! loopback peer without `X-Forwarded-For` come from a trusted local caller,
//! such as the store's own server, and are not limited. A website server on
//! another host proves itself with the key it shares with this service, and
//! then names the visitor it is asking for, or none for its own reads. Behind
//! a load balancer the visitor is the one that `X-Forwarded-For` names, but only
//! when the request comes from one of the `TRUSTED_PROXY_NETWORKS`.

use crate::{
    error::{ApiError, Result},
    store::hash,
};
use axum::http::{HeaderMap, StatusCode};
use ipnet::IpNet;
use serde_json::json;
use sha2::{Digest, Sha256};
use sqlx::PgPool;
use std::{
    collections::BTreeSet,
    net::{IpAddr, SocketAddr},
    sync::{Arc, Mutex},
};
use uuid::Uuid;

pub const WINDOW_SECONDS: u64 = 60;
/// Sent only by the store website's own server.
pub const PAGES_KEY_HEADER: &str = "X-Apps-Pages-Key";
pub const VISITOR_HEADER: &str = "X-Apps-Visitor";

/// The networks of our own load balancers. Only they may say who they ask for.
#[derive(Clone, Debug, Default)]
pub struct ProxyNetworks(Vec<IpNet>);
impl ProxyNetworks {
    /// `TRUSTED_PROXY_NETWORKS`: networks such as `10.0.0.0/16`, separated by commas.
    pub fn parse(raw: &str) -> Result<Self> {
        raw.split(',')
            .map(str::trim)
            .filter(|network| !network.is_empty())
            .map(|network| match network.parse::<IpNet>() {
                Ok(IpNet::V6(v6)) if v6.addr().to_ipv4_mapped().is_some() => {
                    Err(ApiError::bad(format!(
                        "TRUSTED_PROXY_NETWORKS: write `{network}` as an IPv4 network."
                    )))
                }
                Ok(network) => Ok(network),
                Err(_) => Err(ApiError::bad(format!(
                    "TRUSTED_PROXY_NETWORKS: `{network}` is not a network such as 10.0.0.0/16 or fd00::/8."
                ))),
            })
            .collect::<Result<_>>()
            .map(Self)
    }
    fn contain(&self, address: IpAddr) -> bool {
        self.0.iter().any(|network| network.contains(&address))
    }
    /// Who really asks. Every proxy adds the address it was called from at the
    /// end, so the header is read backwards, up to the first address that is
    /// not one of ours. What stands before it can be made up and is not read.
    fn visitor(&self, headers: &HeaderMap, peer: IpAddr) -> IpAddr {
        let peer = peer.to_canonical();
        if !self.contain(peer) {
            return peer;
        }
        let lines: Vec<_> = headers.get_all("X-Forwarded-For").iter().collect();
        let addresses = lines
            .iter()
            .rev()
            .flat_map(|line| line.as_bytes().rsplit(|byte| *byte == b','));
        for address in addresses {
            let address = std::str::from_utf8(address)
                .ok()
                .and_then(|text| text.trim().parse::<IpAddr>().ok());
            match address.map(|address| address.to_canonical()) {
                Some(address) if self.contain(address) => {}
                Some(address) => return address,
                None => return peer,
            }
        }
        peer
    }
}

#[derive(Clone, Debug)]
pub struct ClientKey(pub Option<String>);
impl ClientKey {
    pub fn from_request(
        headers: &HeaderMap,
        peer: Option<SocketAddr>,
        pages_key: Option<&str>,
        proxies: &ProxyNetworks,
    ) -> Self {
        let digest = |kind: &str, value: &str| {
            Some(format!(
                "{kind}:{}",
                &hex::encode(Sha256::digest(value.as_bytes()))[..24]
            ))
        };
        if let Some(token) = headers
            .get("Authorization")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.strip_prefix("Bearer "))
            .filter(|v| !v.is_empty())
        {
            return Self(digest("token", token));
        }
        if let Some(session) = headers
            .get("Cookie")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| {
                v.split(';').find_map(|part| {
                    let (k, v) = part.trim().split_once('=')?;
                    (k == "apps_session" && !v.is_empty()).then(|| v.to_owned())
                })
            })
        {
            return Self(digest("session", &session));
        }
        // Compared as digests, so the time taken says nothing about the key.
        if let Some(key) = pages_key
            && let Some(sent) = headers.get(PAGES_KEY_HEADER)
            && Sha256::digest(sent.as_bytes()) == Sha256::digest(key.as_bytes())
        {
            return Self(
                headers
                    .get(VISITOR_HEADER)
                    .and_then(|v| v.to_str().ok())
                    .map(str::trim)
                    .filter(|ip| !ip.is_empty())
                    .map(|ip| format!("ip:{ip}")),
            );
        }
        let forwarded = headers
            .get("X-Forwarded-For")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.rsplit(',').map(str::trim).find(|v| !v.is_empty()))
            .map(str::to_owned);
        match peer {
            Some(peer) if peer.ip().is_loopback() => forwarded.map(|ip| format!("ip:{ip}")).into(),
            Some(peer) => Self(Some(format!("ip:{}", proxies.visitor(headers, peer.ip())))),
            None => Self(Some(format!(
                "ip:{}",
                forwarded.unwrap_or_else(|| "unknown".into())
            ))),
        }
    }
}
impl From<Option<String>> for ClientKey {
    fn from(value: Option<String>) -> Self {
        Self(value)
    }
}

pub struct Decision {
    pub allowed: bool,
    pub limit: u32,
    pub remaining: u32,
    pub reset_seconds: u64,
    pub retry_after: u64,
    pub scope: &'static str,
}
impl Decision {
    pub fn error(&self) -> ApiError {
        let mut error = ApiError::new(
            StatusCode::TOO_MANY_REQUESTS,
            "rate_limited",
            format!(
                "Too many {} requests: the limit is {} per {WINDOW_SECONDS} seconds for each client.",
                self.scope, self.limit
            ),
            format!(
                "Wait {} seconds (Retry-After), then retry. Mutations are safe to retry with the same Idempotency-Key.",
                self.retry_after
            ),
        );
        error.details = json!({"scope":self.scope,"limit":self.limit,"window_seconds":WINDOW_SECONDS,"retry_after_seconds":self.retry_after});
        error
    }
}

/// Everything is counted in the database, so all copies count together. Clients
/// are saved only as a SHA-256.
pub struct Limiter {
    pub reads_per_minute: u32,
    pub writes_per_minute: u32,
    pub max_streams: u32,
    pool: PgPool,
    /// The streams this copy has open, as their rows in `open_streams`.
    open: OpenStreams,
}
/// A stream that was not renewed for this long belonged to a copy that is gone.
const STREAM_FORGOTTEN_SECONDS: i32 = 60;

impl Limiter {
    pub fn new(
        pool: PgPool,
        reads_per_minute: u32,
        writes_per_minute: u32,
        max_streams: u32,
    ) -> Self {
        Self {
            reads_per_minute,
            writes_per_minute,
            max_streams,
            pool,
            open: Default::default(),
        }
    }
    /// Take a request from the client's bucket. A request that answers for many
    /// things at once costs as many. `None` means not limited.
    pub async fn check(&self, key: &ClientKey, write: bool, cost: u32) -> Option<Decision> {
        let key = key.0.as_ref()?;
        let (scope, limit) = if write {
            ("write", self.writes_per_minute)
        } else {
            ("read", self.reads_per_minute)
        };
        if limit == 0 {
            return None;
        }
        match self.take(&hash(key.as_bytes()), scope, limit, cost).await {
            Ok(decision) => Some(decision),
            // Without its database the server can do nothing worth limiting,
            // and what needs no database, such as the installer, still answers.
            Err(error) => {
                crate::log::error(
                    "request limits are not counted",
                    json!({"error":crate::log::database(&error)}),
                );
                None
            }
        }
    }
    async fn take(
        &self,
        client: &str,
        scope: &'static str,
        limit: u32,
        cost: u32,
    ) -> sqlx::Result<Decision> {
        let size = f64::from(limit);
        // Never more than a full bucket, or it could not be paid at all.
        let cost = f64::from(cost).min(size);
        let rate = size / WINDOW_SECONDS as f64;
        // The bucket fills up while time passes; a full one needs no row. The
        // row changes only when a whole request is left in it, so an answer
        // without a row means: too many.
        let left: Option<f64> = sqlx::query_scalar(
            "INSERT INTO rate_limits AS b (client,scope,tokens,updated_at) VALUES ($1,$2,$3-$5,clock_timestamp())
             ON CONFLICT (client,scope) DO UPDATE SET
               tokens=LEAST($3,b.tokens+GREATEST(0,EXTRACT(EPOCH FROM clock_timestamp()-b.updated_at)::float8)*$4)-$5,
               updated_at=GREATEST(b.updated_at,clock_timestamp())
             WHERE LEAST($3,b.tokens+GREATEST(0,EXTRACT(EPOCH FROM clock_timestamp()-b.updated_at)::float8)*$4)>=$5
             RETURNING tokens",
        )
        .bind(client)
        .bind(scope)
        .bind(size)
        .bind(rate)
        .bind(cost)
        .fetch_optional(&self.pool)
        .await?;
        let (allowed, tokens) = match left {
            Some(tokens) => (true, tokens),
            None => {
                let tokens: Option<f64> = sqlx::query_scalar(
                    "SELECT LEAST($3,tokens+GREATEST(0,EXTRACT(EPOCH FROM clock_timestamp()-updated_at)::float8)*$4) FROM rate_limits WHERE client=$1 AND scope=$2",
                )
                .bind(client)
                .bind(scope)
                .bind(size)
                .bind(rate)
                .fetch_optional(&self.pool)
                .await?;
                (false, tokens.unwrap_or(0.0).min(cost))
            }
        };
        Ok(Decision {
            allowed,
            limit,
            remaining: if allowed {
                tokens.floor().max(0.0) as u32
            } else {
                0
            },
            reset_seconds: ((size - tokens) / rate).ceil().max(0.0) as u64,
            retry_after: if allowed {
                0
            } else {
                ((cost - tokens) / rate).ceil().max(1.0) as u64
            },
            scope,
        })
    }
    /// Count an open event stream for the client until the guard drops.
    pub async fn open_stream(&self, key: &ClientKey) -> Result<StreamGuard> {
        let Some(key) = &key.0 else {
            return Ok(StreamGuard(None));
        };
        if self.max_streams == 0 {
            return Ok(StreamGuard(None));
        }
        let client = hash(key.as_bytes());
        let id = Uuid::new_v4();
        let mut tx = self.pool.begin().await?;
        // One client opens one stream at a time, or two could take the last place.
        sqlx::query("SELECT pg_advisory_xact_lock($1,hashtext($2))")
            .bind(OPEN_STREAM_LOCKS)
            .bind(&client)
            .execute(&mut *tx)
            .await?;
        let opened = sqlx::query(
            "INSERT INTO open_streams(id,client,renewed_at) SELECT $1,$2,now()
             WHERE (SELECT COUNT(*) FROM open_streams WHERE client=$2 AND renewed_at>now()-make_interval(secs=>$3))<$4",
        )
        .bind(id)
        .bind(&client)
        .bind(f64::from(STREAM_FORGOTTEN_SECONDS))
        .bind(i64::from(self.max_streams))
        .execute(&mut *tx)
        .await?
        .rows_affected();
        tx.commit().await?;
        if opened == 0 {
            let mut error = ApiError::new(
                StatusCode::TOO_MANY_REQUESTS,
                "too_many_streams",
                format!(
                    "This client already has {} open event streams.",
                    self.max_streams
                ),
                "Close a stream you no longer read, or read several feeds through one stream with ?types=.",
            );
            error.details = json!({"limit":self.max_streams,"retry_after_seconds":5});
            return Err(error);
        }
        self.open.lock().unwrap().insert(id);
        Ok(StreamGuard(Some((
            self.open.clone(),
            self.pool.clone(),
            id,
        ))))
    }
    /// Keep the rows of this copy's open streams alive, and remove rows that
    /// no longer mean anything. Runs as long as the server does.
    pub fn upkeep(&self) -> impl Future<Output = ()> + Send + 'static {
        let (pool, open) = (self.pool.clone(), self.open.clone());
        async move {
            let mut turn = 0u32;
            loop {
                tokio::time::sleep(std::time::Duration::from_secs(20)).await;
                let ids: Vec<Uuid> = open.lock().unwrap().iter().copied().collect();
                if !ids.is_empty() {
                    let _ =
                        sqlx::query("UPDATE open_streams SET renewed_at=now() WHERE id=ANY($1)")
                            .bind(ids)
                            .execute(&pool)
                            .await;
                }
                turn = turn.wrapping_add(1);
                if turn % 6 == 0 {
                    // A bucket nobody used for two minutes is full again.
                    for old in [
                        "DELETE FROM open_streams WHERE renewed_at<now()-interval '2 minutes'",
                        "DELETE FROM rate_limits WHERE updated_at<now()-interval '2 minutes'",
                    ] {
                        let _ = sqlx::query(old).execute(&pool).await;
                    }
                }
            }
        }
    }
}
/// First half of the advisory locks taken while a stream opens.
const OPEN_STREAM_LOCKS: i32 = 0x5349_4150;

type OpenStreams = Arc<Mutex<BTreeSet<Uuid>>>;
pub struct StreamGuard(Option<(OpenStreams, PgPool, Uuid)>);
impl Drop for StreamGuard {
    fn drop(&mut self) {
        let Some((open, pool, id)) = self.0.take() else {
            return;
        };
        open.lock().unwrap().remove(&id);
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            runtime.spawn(async move {
                let _ = sqlx::query("DELETE FROM open_streams WHERE id=$1")
                    .bind(id)
                    .execute(&pool)
                    .await;
            });
        }
    }
}
