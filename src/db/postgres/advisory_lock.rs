use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use sqlx::Connection;
use sqlx::{PgConnection, PgPool};

/// A pooled session returns to the pool only after its advisory lock was explicitly released.
pub struct PooledAdvisoryLock {
    conn: Option<sqlx::pool::PoolConnection<sqlx::Postgres>>,
    namespace: String,
    key: String,
}

impl PooledAdvisoryLock {
    pub async fn acquire(pool: &PgPool, namespace: &str, key: &str) -> Result<Self, sqlx::Error> {
        let mut guard = Self {
            conn: Some(pool.acquire().await?),
            namespace: namespace.to_owned(),
            key: key.to_owned(),
        };
        if let Some(conn) = guard.conn.as_mut() {
            sqlx::query("SELECT pg_advisory_lock(hashtext($1), hashtext($2))")
                .bind(&guard.namespace)
                .bind(&guard.key)
                .execute(&mut **conn)
                .await?;
        }
        Ok(guard)
    }

    pub async fn unlock(mut self) -> Result<(), sqlx::Error> {
        if let Some(conn) = self.conn.as_mut() {
            sqlx::query("SELECT pg_advisory_unlock(hashtext($1), hashtext($2))")
                .bind(&self.namespace)
                .bind(&self.key)
                .execute(&mut **conn)
                .await?;
        }
        drop(self.conn.take());
        Ok(())
    }
}

impl Drop for PooledAdvisoryLock {
    fn drop(&mut self) {
        if let Some(conn) = self.conn.take() {
            // An interrupted acquisition or unlock can still own the server lock; end that session.
            drop(conn.detach());
        }
    }
}

/// The PostgreSQL session that took the lock, read in the same statement that took it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LeaseSession {
    pub pid: i32,
    pub client_addr: Option<String>,
    pub backend_start: Option<chrono::DateTime<chrono::Utc>>,
}

/// Session-scoped advisory lock held on a dedicated connection; the server frees it
/// when it sees that session end (drop, `unlock()`, or an idle expiry it enforces).
pub struct AdvisoryLockLease {
    conn: PgConnection,
    lock_id: i64,
    label: String,
    session: LeaseSession,
    epoch: u64,
    idle_expiry: Option<Duration>,
    heartbeat: Instant,
}

impl AdvisoryLockLease {
    pub async fn try_acquire(
        pool: &PgPool,
        lock_id: i64,
        label: impl Into<String>,
    ) -> Result<Option<Self>, String> {
        Self::try_acquire_with_application_name(pool, lock_id, label, None, None, |_| {}).await
    }

    pub(crate) async fn try_acquire_expiring(
        pool: &PgPool,
        lock_id: i64,
        label: impl Into<String>,
        idle_expiry: Duration,
    ) -> Result<Option<Self>, String> {
        Self::try_acquire_with_application_name(
            pool,
            lock_id,
            label,
            None,
            Some(idle_expiry),
            |_| {},
        )
        .await
    }

    /// Acquire under PostgreSQL `application_name`; with `idle_expiry` the server ends the
    /// session after that long without a statement, so a vanished holder cannot keep the lock.
    #[cfg(any(test, feature = "test-support"))]
    pub async fn try_acquire_named_expiring(
        pool: &PgPool,
        lock_id: i64,
        label: impl Into<String>,
        application_name: impl Into<String>,
        idle_expiry: Option<Duration>,
    ) -> Result<Option<Self>, String> {
        Self::try_acquire_named_expiring_observed(
            pool,
            lock_id,
            label,
            application_name,
            idle_expiry,
            |_| {},
        )
        .await
    }

    pub async fn try_acquire_named_expiring_observed(
        pool: &PgPool,
        lock_id: i64,
        label: impl Into<String>,
        application_name: impl Into<String>,
        idle_expiry: Option<Duration>,
        observe: impl FnMut(Option<Result<bool, ()>>),
    ) -> Result<Option<Self>, String> {
        Self::try_acquire_with_application_name(
            pool,
            lock_id,
            label,
            Some(application_name.into()),
            idle_expiry.filter(|expiry| !expiry.is_zero()),
            observe,
        )
        .await
    }

    async fn try_acquire_with_application_name(
        pool: &PgPool,
        lock_id: i64,
        label: impl Into<String>,
        application_name: Option<String>,
        idle_expiry: Option<Duration>,
        mut observe: impl FnMut(Option<Result<bool, ()>>),
    ) -> Result<Option<Self>, String> {
        let label = label.into();
        let fenced = idle_expiry.is_some() || application_name.is_some();
        let mut options = (*pool.connect_options()).clone();
        if let Some(application_name) = application_name {
            options = options.application_name(&application_name);
        }
        let mut conn = PgConnection::connect_with(&options)
            .await
            .map_err(|error| format!("{label} acquire advisory lock connection: {error}"))?;
        // Before the lock: a client lost right after acquiring must still leave an expiring session.
        if let Some(expiry) = idle_expiry {
            set_idle_session_timeout(&mut conn, expiry, &label).await?;
        }
        // None marks the actual SQL attempt; setup failures never invoke the observer.
        observe(None);
        let heartbeat = Instant::now();
        let acquired = sqlx::query_as::<
            _,
            (
                bool,
                i32,
                Option<String>,
                Option<chrono::DateTime<chrono::Utc>>,
                Option<String>,
            ),
        >(
            "WITH attempt AS MATERIALIZED (SELECT pg_try_advisory_lock($1) AS acquired)
             SELECT acquired, pg_backend_pid(), inet_client_addr()::text,
                    (SELECT backend_start FROM pg_stat_activity WHERE pid = pg_backend_pid()),
                    CASE WHEN acquired AND $2 THEN pg_current_xact_id()::text END
               FROM attempt",
        )
        .bind(lock_id)
        .bind(fenced)
        .fetch_one(&mut conn)
        .await;
        observe(Some(acquired.as_ref().map(|row| row.0).map_err(|_| ())));
        let (acquired, pid, client_addr, backend_start, epoch) =
            acquired.map_err(|error| format!("{label} try advisory lock: {error}"))?;
        if acquired {
            let epoch = match epoch {
                Some(epoch) => epoch
                    .parse::<u64>()
                    .map_err(|error| format!("{label} lease epoch: {error}"))?,
                None => {
                    static NEXT: AtomicU64 = AtomicU64::new(1);
                    NEXT.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |epoch| {
                        epoch.checked_add(1)
                    })
                    .map_err(|_| format!("{label} lease epoch exhausted"))?
                }
            };
            #[cfg(test)]
            test_seam::stall_after_lock(lock_id).await;
            if idle_expiry.is_some_and(|ttl| heartbeat.elapsed() >= ttl) {
                drop(conn);
                return Err(format!("{label} advisory lock grant expired before use"));
            }
            Ok(Some(Self {
                conn,
                lock_id,
                label,
                epoch,
                idle_expiry,
                heartbeat,
                session: LeaseSession {
                    pid,
                    client_addr,
                    backend_start,
                },
            }))
        } else {
            Ok(None)
        }
    }

    pub fn session(&self) -> &LeaseSession {
        &self.session
    }

    pub fn fence(&self) -> (u64, Option<Instant>, Instant) {
        (self.epoch, self.deadline(), self.heartbeat)
    }

    fn deadline(&self) -> Option<Instant> {
        self.idle_expiry.map(|ttl| self.heartbeat + ttl)
    }

    pub(crate) async fn keepalive(&mut self) -> Result<(), String> {
        self.ping()
            .await
            .map_err(|error| format!("{} advisory lock keepalive: {error}", self.label))
    }

    /// Sends the keepalive on the lease session and preserves PostgreSQL's error code.
    pub async fn ping(&mut self) -> Result<(), sqlx::Error> {
        let heartbeat = Instant::now();
        if self
            .deadline()
            .is_some_and(|deadline| heartbeat >= deadline)
        {
            return Err(sqlx::Error::Protocol(
                "advisory lease heartbeat expired".into(),
            ));
        }
        sqlx::query("SELECT 1").execute(&mut self.conn).await?;
        self.heartbeat = heartbeat;
        Ok(())
    }

    pub async fn unlock(mut self) -> Result<(), String> {
        sqlx::query("SELECT pg_advisory_unlock($1)")
            .bind(self.lock_id)
            .execute(&mut self.conn)
            .await
            .map(|_| ())
            .map_err(|error| format!("{} advisory unlock {}: {error}", self.label, self.lock_id))
    }

    /// The idle timeout this lease's own session runs under, as PostgreSQL reports it.
    #[cfg(any(test, feature = "test-support"))]
    pub async fn session_idle_timeout(&mut self) -> Result<String, sqlx::Error> {
        sqlx::query_scalar("SHOW idle_session_timeout")
            .fetch_one(&mut self.conn)
            .await
    }
}

async fn set_idle_session_timeout(
    conn: &mut PgConnection,
    expiry: Duration,
    label: &str,
) -> Result<(), String> {
    sqlx::query("SELECT set_config('idle_session_timeout', $1, false)")
        .bind(format!("{}ms", expiry.as_millis()))
        .execute(&mut *conn)
        .await
        .map(|_| ())
        .map_err(|error| format!("{label} set idle session timeout: {error}"))
}

/// Lets a test freeze an acquisition after the server granted the lock, with the session still open.
#[cfg(test)]
pub(crate) mod test_seam {
    use std::collections::HashSet;
    use std::sync::Mutex;

    static STALLED_LOCK_IDS: Mutex<Option<HashSet<i64>>> = Mutex::new(None);

    pub(crate) fn stall_after_lock_for(lock_id: i64) {
        STALLED_LOCK_IDS
            .lock()
            .unwrap()
            .get_or_insert_with(HashSet::new)
            .insert(lock_id);
    }

    /// Later acquisitions of `lock_id` proceed normally; an already stalled one stays frozen.
    pub(crate) fn release_stall_for(lock_id: i64) {
        if let Some(ids) = STALLED_LOCK_IDS.lock().unwrap().as_mut() {
            ids.remove(&lock_id);
        }
    }

    pub(super) async fn stall_after_lock(lock_id: i64) {
        let stalled = STALLED_LOCK_IDS
            .lock()
            .unwrap()
            .as_ref()
            .is_some_and(|ids| ids.contains(&lock_id));
        if stalled {
            std::future::pending::<()>().await;
        }
    }
}

#[cfg(test)]
#[path = "advisory_lock_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "pooled_advisory_lock_pg_tests.rs"]
mod pooled_advisory_lock_pg_tests;
