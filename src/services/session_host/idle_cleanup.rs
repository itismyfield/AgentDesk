use super::{HostKind, HostKindMarker, read_host_kind_marker};
use crate::db::dispatched_sessions::hosted_execution::{
    CleanupRow, HostedExecution, HostedLookup, HostedLookupKey, HostedRecord, HostedState,
    idle_cleanup_policy_sql, load_cleanup_row_pg, load_hosted_execution_pg,
};
use crate::domain::session_identity::{SessionIdentity, tmux_name_from_session_key};
use sqlx::PgPool;

pub struct IdleWorkspaceSweep<'a> {
    pub logical_key: &'a str,
    pub current: &'a [(String, String)],
    pub dispatch_in_flight: bool,
    pub idle_for: std::time::Duration,
    pub witness: &'a super::ServerWitness,
}

#[derive(Clone, Copy)]
pub struct HostedIdlePolicy {
    pub local_execution_enabled: fn(&HostedExecution) -> bool,
    pub minimum_idle_minutes: fn() -> u64,
}

impl HostedIdlePolicy {
    pub(super) const fn live(local_execution_enabled: fn(&HostedExecution) -> bool) -> Self {
        Self {
            local_execution_enabled,
            minimum_idle_minutes: || crate::config::session_idle().close_minutes,
        }
    }
}

pub fn idle_cleanup_support(
    row: &CleanupRow,
    local_execution_enabled: fn(&HostedExecution) -> bool,
) -> Result<(), CleanupHostRefusal> {
    use CleanupHostRefusal::{NotHosted, RowConflict, Unsupported};
    let key = row
        .session_key
        .as_deref()
        .and_then(SessionIdentity::parse)
        .ok_or(NotHosted)?;
    let HostedRecord::Known(record) = row.hosted_record().map_err(|_| RowConflict)? else {
        return Err(NotHosted);
    };
    if record.external().is_some() {
        return Err(Unsupported(super::adopted::EXTERNAL_OWNED));
    }
    let owner = &record.owner;
    let at = record.location.as_ref().ok_or(NotHosted)?;
    if !cfg!(unix)
        || record.state != HostedState::Bound
        || at.execution_node != owner.owner_node
        || !local_execution_enabled(&record)
    {
        return Err(Unsupported("idle_cleanup_requires_core"));
    }
    let marker = HostKindMarker::Known(HostKind::from_persisted(&at.host).ok_or(NotHosted)?);
    if crate::config::runtime_root().as_deref() != Some(std::path::Path::new(&owner.runtime_root))
        || key.tmux_name != owner.logical_key
        || key.provider_from_key.is_some_and(|p| p != owner.provider)
        || key
            .token_hash
            .is_some_and(|hash| hash != owner.discord_token_hash)
        || read_host_kind_marker(&owner.logical_key) != marker
        || row.locator_keys().any(|key| {
            tmux_name_from_session_key(key).is_none_or(|name| {
                let found = read_host_kind_marker(&name);
                found != HostKindMarker::Absent && found != marker
            })
        })
    {
        return Err(RowConflict);
    }
    Ok(())
}

pub trait HostedIdlePort: Send + Sync {
    fn terminate_idle(
        &self,
        pool: PgPool,
        key: String,
        guard: HostedIdleGuard,
    ) -> futures::future::BoxFuture<'_, Result<(), &'static str>>;
}

#[derive(Clone, PartialEq, Eq)]
pub struct HostedIdleGuard {
    row: i64,
    seen: chrono::DateTime<chrono::Utc>,
    minutes: u64,
    finished_routine: bool,
    pub(super) record: Box<HostedExecution>,
}

impl HostedIdleGuard {
    pub fn minutes(&self) -> u64 {
        self.minutes
    }

    pub fn finished_routine(&self) -> bool {
        self.finished_routine
    }

    pub fn execution_nonce(&self) -> &str {
        &self.record.execution_nonce
    }

    pub fn channel_id(&self) -> &str {
        &self.record.owner.channel_id
    }

    pub async fn disconnected(&self, pool: &PgPool) -> bool {
        let mut retired = self.record.as_ref().clone();
        retired.state = HostedState::Retired;
        sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM sessions WHERE id=$1
                            AND hosted_execution=$2 AND status='disconnected')",
        )
        .bind(self.row)
        .bind(sqlx::types::Json(retired))
        .fetch_one(pool)
        .await
        .unwrap_or(false)
    }

    pub async fn current(
        &self,
        pool: &PgPool,
        session_key: &str,
        expected: &HostedExecution,
        policy: HostedIdlePolicy,
    ) -> bool {
        if self.finished_routine {
            let Ok(channel) = self.channel_id().parse() else {
                return false;
            };
            if !matches!(
                crate::services::tui_o::writer::host::no_debt(channel, &[]).await,
                Ok(Some(0))
            ) {
                return false;
            }
        }
        self.record.as_ref() == expected
            && matches!(confirm_idle_cleanup_key_pg(pool, session_key, self.minutes, policy).await,
                Ok(guard) if &guard == self)
    }
}

pub type EligibleSession = (i64, i64, chrono::DateTime<chrono::Utc>, bool);

pub async fn eligible_hosted_pg(
    pool: &PgPool,
    ids: &[i64],
    policy: HostedIdlePolicy,
    requested: u64,
) -> Vec<EligibleSession> {
    if ids.is_empty() {
        return Vec::new();
    }
    let query = format!(
        "SELECT s.id, idle.minutes::bigint, latest.seen, routine.id IS NOT NULL AND latest.minutes = 0
         FROM sessions s
         {}
         CROSS JOIN LATERAL (SELECT GREATEST(latest.minutes, $2::text::numeric) AS minutes) idle
         WHERE s.id = ANY($3) AND s.closed_at IS NULL AND s.status = 'idle'
           AND s.provider IN ('claude', 'codex') AND s.hosted_execution->>'state' = 'bound'
           AND s.hosted_execution->'ownership' IS NULL
           AND s.hosted_execution->'source_ref'->>'initial_source' IS NULL
           AND EXTRACT(EPOCH FROM latest.seen) <= EXTRACT(EPOCH FROM NOW()) - idle.minutes * 60
           AND (NULLIF(BTRIM(s.instance_id), '') IS NULL
                OR BTRIM(s.instance_id) = s.hosted_execution->'owner'->>'owner_node'
                OR (BTRIM(s.instance_id) = 'single-node' AND $4))",
        idle_cleanup_policy_sql(),
    );
    sqlx::query_as(sqlx::AssertSqlSafe(query))
        .bind((policy.minimum_idle_minutes)().to_string())
        .bind(requested.to_string())
        .bind(ids)
        .bind(
            crate::services::platform::SELF_INSTANCE_ID
                .get()
                .is_some_and(|id| id == "single-node"),
        )
        .fetch_all(pool)
        .await
        .unwrap_or_default()
}

pub async fn confirm_idle_cleanup_key_pg(
    pool: &PgPool,
    session_key: &str,
    requested: u64,
    policy: HostedIdlePolicy,
) -> Result<HostedIdleGuard, CleanupHostRefusal> {
    let found = match load_hosted_execution_pg(pool, HostedLookupKey::SessionKey(session_key)).await
    {
        HostedLookup::Found(found) => found,
        HostedLookup::Missing => return Err(CleanupHostRefusal::RowMissing),
        HostedLookup::Unknown(_) => return Err(CleanupHostRefusal::LookupFailed),
        HostedLookup::Conflict(_) => return Err(CleanupHostRefusal::RowConflict),
    };
    let row = load_cleanup_row_pg(pool, found.session_id())
        .await
        .map_err(|_| CleanupHostRefusal::LookupFailed)?
        .ok_or(CleanupHostRefusal::RowMissing)?;
    idle_cleanup_support(&row, policy.local_execution_enabled)?;
    if row.hosted_record().as_ref() != Ok(&found.record) {
        return Err(CleanupHostRefusal::RowConflict);
    }
    let HostedRecord::Known(record) = found.record else {
        return Err(CleanupHostRefusal::NotHosted);
    };
    let (_, minutes, seen, finished_routine) =
        eligible_hosted_pg(pool, &[row.id], policy, requested)
            .await
            .pop()
            .filter(|_| row.session_key.as_deref() == Some(session_key))
            .ok_or(CleanupHostRefusal::Unsupported(
                "session_occupied_or_recent",
            ))?;
    Ok(HostedIdleGuard {
        row: row.id,
        seen,
        minutes: minutes as u64,
        finished_routine,
        record,
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CleanupHostRefusal {
    RowMissing,
    LookupFailed,
    RowConflict,
    NotHosted,
    Unsupported(&'static str),
}

impl CleanupHostRefusal {
    pub fn reason(self) -> &'static str {
        match self {
            Self::RowMissing => "host_row_missing",
            Self::LookupFailed => "host_lookup_failed",
            Self::RowConflict => "host_row_conflict",
            Self::NotHosted | Self::Unsupported(_) => "host_unsupported",
        }
    }

    pub fn candidate_reason(self) -> &'static str {
        match self {
            Self::Unsupported(reason) => reason,
            other => other.reason(),
        }
    }
}
