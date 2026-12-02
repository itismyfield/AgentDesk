use crate::db::postgres::AdvisoryLockLease;
use serde::Serialize;
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use tokio::time::{Duration, Instant};

const MINUTE: Duration = Duration::from_secs(60);
const SNAPSHOT_TIMEOUT: Duration = Duration::from_secs(2);

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LeaseResult {
    Acquired,
    Held,
    Err,
    AcquiredThenReleased,
    Waiting,
    RefusedWhileFree,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, sqlx::FromRow)]
pub struct Holder {
    pub pid: Option<i32>,
    pub client_addr: Option<String>,
    pub backend_start: Option<chrono::DateTime<chrono::Utc>>,
}

#[derive(Clone, Copy, Debug, Default, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SnapshotStatus {
    #[default]
    Unknown,
    Held,
    Free,
    Err,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct Projection {
    pub provider: String,
    pub advisory_key: Option<i64>,
    pub tries: u64,
    pub results: BTreeMap<LeaseResult, u64>,
    pub last_result: Option<LeaseResult>,
    pub loop_state: &'static str,
    pub waiter_refreshed_at: Option<String>,
    pub pg_target: String,
    pub holder: Option<Holder>,
    pub snapshot_at: Option<String>,
    pub snapshot_status: SnapshotStatus,
    pub snapshot_attempts: u64,
    pub snapshot_failures: u64,
}

#[derive(Default)]
struct State {
    view: Projection,
    next_snapshot: Option<Instant>,
    next_line: Option<Instant>,
    failure_result: Option<LeaseResult>,
    pending: bool,
    in_flight: bool,
    revision: u64,
    holder_revision: u64,
}

impl State {
    fn adopted(&mut self) {
        self.failure_result = None;
        self.pending = false;
    }

    fn invalidate_holder(&mut self) {
        self.holder_revision += 1;
        self.view.holder = None;
        self.view.snapshot_at = None;
        self.view.snapshot_status = SnapshotStatus::Unknown;
    }
}

#[derive(Clone, Default)]
pub struct Diagnostics(Arc<Mutex<State>>);

struct Reservation<'a> {
    diagnostics: &'a Diagnostics,
    completed: bool,
}

impl Drop for Reservation<'_> {
    fn drop(&mut self) {
        let mut state = self.diagnostics.0.lock().unwrap_or_else(|e| e.into_inner());
        state.in_flight = false;
        state.next_snapshot = Some(Instant::now() + MINUTE);
        state.pending |= !self.completed;
    }
}

impl Diagnostics {
    pub fn projection(&self) -> Projection {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .view
            .clone()
    }

    pub fn context(&self, pool: &sqlx::PgPool, loop_state: &'static str, provider: &str, key: i64) {
        let options = pool.connect_options();
        let target = format!(
            "{}:{}/{}",
            options.get_host(),
            options.get_port(),
            options.get_database().unwrap_or_default()
        );
        let mut state = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if state.view.pg_target != target || state.view.advisory_key != Some(key) {
            state.revision += 1;
            state.pending = true;
            state.invalidate_holder();
        }
        state.view.provider = provider.to_owned();
        state.view.advisory_key = Some(key);
        state.view.loop_state = loop_state;
        state.view.pg_target = target;
    }

    pub fn attempt(&self, event: Option<Result<bool, ()>>) {
        match event {
            None => self.0.lock().unwrap_or_else(|e| e.into_inner()).view.tries += 1,
            Some(result) => self.record(match result {
                Ok(true) => LeaseResult::Acquired,
                Ok(false) => LeaseResult::Held,
                Err(()) => LeaseResult::Err,
            }),
        }
    }

    pub fn record(&self, result: LeaseResult) {
        let mut state = self.0.lock().unwrap_or_else(|e| e.into_inner());
        state.revision += 1;
        let transitioned = state.view.last_result != Some(result);
        state.pending |= transitioned;
        state.view.last_result = Some(result);
        *state.view.results.entry(result).or_default() += 1;
        if result == LeaseResult::Acquired {
            tracing::info!(
                provider = state.view.provider,
                advisory_key = state.view.advisory_key,
                last_result = "acquired",
                pg_target = state.view.pg_target,
                "GATEWAY-LEASE: PostgreSQL granted advisory"
            );
        }
    }

    pub fn adopted(&self) {
        let mut state = self.0.lock().unwrap_or_else(|e| e.into_inner());
        state.adopted();
    }

    pub fn adopted_holder(&self, lease: &mut AdvisoryLockLease) {
        let holder_revision = {
            let mut state = self.0.lock().unwrap_or_else(|e| e.into_inner());
            state.adopted();
            state.invalidate_holder();
            state.view.snapshot_at = Some(chrono::Utc::now().to_rfc3339());
            state.view.snapshot_attempts += 1;
            match lease.session_identity() {
                Some(identity) => {
                    state.view.holder = Some(Holder {
                        pid: Some(identity.pid),
                        client_addr: identity.client_addr.clone(),
                        backend_start: identity.backend_start,
                    });
                    state.view.snapshot_status = SnapshotStatus::Held;
                }
                None => {
                    state.view.snapshot_failures += 1;
                    state.view.snapshot_status = SnapshotStatus::Err;
                    tracing::warn!(
                        provider = state.view.provider,
                        advisory_key = state.view.advisory_key,
                        "GATEWAY-LEASE: local holder snapshot unavailable"
                    );
                }
            }
            state.holder_revision
        };
        let diagnostics = self.clone();
        lease.on_release(move || {
            let mut state = diagnostics.0.lock().unwrap_or_else(|e| e.into_inner());
            if state.holder_revision == holder_revision {
                state.invalidate_holder();
            }
        });
    }

    fn reserve(&self, now: Instant, result: LeaseResult) -> Option<(u64, u64, bool)> {
        let mut state = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let new_streak = state.failure_result.replace(result).is_none();
        state.pending |= new_streak;
        if state.in_flight || state.next_snapshot.is_some_and(|next| now < next) {
            return None;
        }
        state.next_snapshot = Some(now + MINUTE);
        state.in_flight = true;
        state.view.snapshot_attempts += 1;
        let triggered = std::mem::take(&mut state.pending);
        Some((state.revision, state.holder_revision, triggered))
    }

    pub async fn failure(
        &self,
        pool: &sqlx::PgPool,
        key: i64,
        result: LeaseResult,
        short_circuit: bool,
    ) {
        let Some((revision, holder_revision, triggered)) = self.reserve(Instant::now(), result)
        else {
            self.summary();
            return;
        };
        // Cancellation releases the in-flight fence, while retaining the reserved minute budget.
        let mut reservation = Reservation {
            diagnostics: self,
            completed: false,
        };
        // Prepared transactions can retain a lock without an activity row.
        let observed = sqlx::query_as::<_, Holder>(
            "SELECT l.pid, a.client_addr::text AS client_addr, a.backend_start
               FROM pg_locks l LEFT JOIN pg_stat_activity a ON a.pid = l.pid
              WHERE l.locktype = 'advisory' AND l.granted
                AND l.classid = (($1::BIGINT >> 32) & 4294967295)::OID
                AND l.objid = ($1::BIGINT & 4294967295)::OID AND l.objsubid = 1
                AND l.database = (SELECT oid FROM pg_database WHERE datname = current_database())
              LIMIT 1",
        )
        .bind(key)
        .fetch_optional(pool);
        let observed = tokio::time::timeout(SNAPSHOT_TIMEOUT, observed)
            .await
            .unwrap_or_else(|_| Err(sqlx::Error::Io(std::io::ErrorKind::TimedOut.into())));
        {
            let mut state = self.0.lock().unwrap_or_else(|e| e.into_inner());
            if state.holder_revision != holder_revision || state.view.advisory_key != Some(key) {
                state.pending = true;
                return;
            }
            state.view.snapshot_at = Some(chrono::Utc::now().to_rfc3339());

            match observed {
                Ok(holder) => {
                    state.view.snapshot_status = if holder.is_some() {
                        SnapshotStatus::Held
                    } else {
                        SnapshotStatus::Free
                    };
                    let changed = state
                        .view
                        .holder
                        .as_ref()
                        .map(|h| (h.pid, &h.backend_start))
                        != holder.as_ref().map(|h| (h.pid, &h.backend_start));
                    // Only this observation can establish free; a cached free value is never evidence.
                    if short_circuit && holder.is_none() && state.revision == revision {
                        state.view.last_result = Some(LeaseResult::RefusedWhileFree);
                        *state
                            .view
                            .results
                            .entry(LeaseResult::RefusedWhileFree)
                            .or_default() += 1;
                    }
                    state.view.holder = holder;
                    if triggered || changed {
                        tracing::info!(
                            ?result,
                            triggered,
                            holder_identity_changed = changed,
                            snapshot = ?state.view,
                            "GATEWAY-LEASE: holder snapshot"
                        );
                    }
                }
                Err(error) => {
                    state.view.snapshot_failures += 1;
                    state.view.snapshot_status = SnapshotStatus::Err;
                    state.pending = true;
                    state.view.holder = None;
                    tracing::warn!(
                        provider = state.view.provider,
                        advisory_key = state.view.advisory_key,
                        %error,
                        "GATEWAY-LEASE: holder snapshot unavailable"
                    );
                }
            }
        }
        reservation.completed = true;
        drop(reservation);
        self.summary();
    }

    pub fn summary(&self) {
        let mut state = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        if state.next_line.is_some_and(|next| now < next) {
            return;
        }
        state.next_line = Some(now + MINUTE);
        let result = serde_json::to_value(state.view.last_result).unwrap_or_default();
        tracing::info!(
            provider = state.view.provider,
            advisory_key = state.view.advisory_key,
            loop_state = state.view.loop_state,
            tries = state.view.tries,
            last_result = result.as_str().unwrap_or("unknown"),
            diagnostic = ?state.view,
            "⏳ GATEWAY-LEASE: waiting for adoption"
        );
    }

    pub fn waiter_refreshed(&self) {
        let mut state = self.0.lock().unwrap_or_else(|e| e.into_inner());
        state.view.waiter_refreshed_at = Some(chrono::Utc::now().to_rfc3339());
        tracing::info!(
            provider = state.view.provider,
            advisory_key = state.view.advisory_key,
            waiter_refreshed_at = state.view.waiter_refreshed_at,
            "GATEWAY-LEASE: waiter refresh completed"
        );
    }
}

#[cfg(test)]
#[path = "gateway_lease_diagnostics_tests.rs"]
mod tests;
