//! What all copies of the server share through Postgres: one change at a time,
//! and the news that events were added.
use crate::error::{ApiError, Result};
use silicon_apps_storage::database::{CHANGES_LOCK, EVENTS_CHANNEL};
use sqlx::{PgConnection, PgPool, Postgres, pool::PoolConnection, postgres::PgListener};
use std::{
    ops::{Deref, DerefMut},
    sync::Arc,
    time::Duration,
};
use tokio::sync::{Mutex, OwnedMutexGuard, oneshot, watch};

/// Postgres notices a copy that vanished without a goodbye after about 30
/// seconds instead of two hours, and gives up the locks it held.
const NOTICE_LOST_COPY: &str = "SELECT set_config('tcp_keepalives_idle','15',false),set_config('tcp_keepalives_interval','5',false),set_config('tcp_keepalives_count','3',false)";

/// The right to change things, held by one request over all copies. Everything
/// it writes goes through its own connection: when that is lost, the lock is
/// lost with it, and the writes fail instead of mixing with another copy's.
pub struct Gate(Option<(PoolConnection<Postgres>, OwnedMutexGuard<()>)>);

impl Gate {
    /// Wait for the other changes: first for the ones on this copy, so that a
    /// copy never waits with more than one connection, then for other copies.
    pub async fn enter(pool: &PgPool, local: &Arc<Mutex<()>>) -> Result<Self> {
        let (pool, local) = (pool.clone(), local.clone());
        let (done, entered) = oneshot::channel();
        // In a task of its own. A request that goes away while it waits would
        // otherwise leave a connection behind that still waits for the lock.
        tokio::spawn(async move {
            let local = local.lock_owned().await;
            if !done.is_closed() {
                // Nobody left to take the gate: it is dropped here and opens again.
                let _ = done.send(Self::lock(&pool, local).await);
            }
        });
        entered
            .await
            .map_err(|_| ApiError::unavailable("The server is stopping."))?
    }
    async fn lock(pool: &PgPool, local: OwnedMutexGuard<()>) -> Result<Self> {
        let mut connection = pool.acquire().await?;
        let locked = async {
            sqlx::query(NOTICE_LOST_COPY)
                .execute(&mut *connection)
                .await?;
            sqlx::query("SELECT pg_advisory_lock($1)")
                .bind(CHANGES_LOCK)
                .execute(&mut *connection)
                .await
        }
        .await;
        if let Err(error) = locked {
            connection.close_on_drop();
            return Err(error.into());
        }
        Ok(Self(Some((connection, local))))
    }
}
impl Deref for Gate {
    type Target = PgConnection;
    fn deref(&self) -> &PgConnection {
        &self.0.as_ref().expect("the gate is held until it drops").0
    }
}
impl DerefMut for Gate {
    fn deref_mut(&mut self) -> &mut PgConnection {
        &mut self.0.as_mut().expect("the gate is held until it drops").0
    }
}
impl Drop for Gate {
    fn drop(&mut self) {
        let Some((mut connection, local)) = self.0.take() else {
            return;
        };
        let leave = async move {
            // An open transaction was rolled back before this runs.
            let unlock = sqlx::query_scalar::<_, bool>("SELECT pg_advisory_unlock($1)")
                .bind(CHANGES_LOCK)
                .fetch_one(&mut *connection);
            if !matches!(
                tokio::time::timeout(Duration::from_secs(5), unlock).await,
                Ok(Ok(true))
            ) {
                // Closing the connection gives the lock back as well.
                connection.close_on_drop();
            }
            drop(connection);
            drop(local);
        };
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            runtime.spawn(leave);
        }
    }
}

/// Wake everybody on this copy who waits for events, whichever copy adds them.
/// Whoever waits also looks by itself every few seconds, so a lost message
/// only costs time.
pub async fn listen(pool: PgPool, events: watch::Sender<u64>) {
    let mut pause = Duration::from_secs(1);
    loop {
        match listen_once(&pool, &events, &mut pause).await {
            Err(sqlx::Error::PoolClosed) => return,
            Err(error) => crate::log::error(
                "not listening for events, trying again",
                serde_json::json!({"error":crate::log::database(&error)}),
            ),
            Ok(()) => {}
        }
        tokio::time::sleep(pause.mul_f64(rand::random_range(0.75..1.25))).await;
        pause = (pause * 2).min(Duration::from_secs(30));
    }
}
async fn listen_once(
    pool: &PgPool,
    events: &watch::Sender<u64>,
    pause: &mut Duration,
) -> sqlx::Result<()> {
    let wake = || events.send_modify(|n| *n = n.wrapping_add(1));
    let mut listener = PgListener::connect_with(pool).await?;
    sqlx::query(NOTICE_LOST_COPY).execute(&mut listener).await?;
    listener.listen(EVENTS_CHANNEL).await?;
    *pause = Duration::from_secs(1);
    // Events may have been added while nobody listened.
    wake();
    loop {
        match tokio::time::timeout(Duration::from_secs(30), listener.try_recv()).await {
            // A message, or a new connection after the old one was lost.
            Ok(received) => {
                received?;
                wake();
            }
            // Quiet for a while: make sure the connection still works.
            Err(_) => {
                let check = sqlx::query("SELECT 1").execute(&mut listener);
                tokio::time::timeout(Duration::from_secs(5), check)
                    .await
                    .map_err(|_| sqlx::Error::PoolTimedOut)??;
            }
        }
    }
}
