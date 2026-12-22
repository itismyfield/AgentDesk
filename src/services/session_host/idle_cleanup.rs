use super::{
    HostCapabilities, HostKind, HostKindMarker, TmuxHost, herdr_endpoints, host_for,
    read_host_kind_marker,
};
use crate::db::dispatched_sessions::hosted_execution::{
    CleanupRow, HostedExecution, HostedLookup, HostedLookupKey, HostedRecord,
    idle_cleanup_channel_scope, load_cleanup_row_pg, load_hosted_execution_pg,
};
use crate::domain::session_identity::{SessionIdentity, tmux_name_from_session_key};
use crate::services::session_host::{TmuxSourceAuthority, with_tmux_source_authority};
use sqlx::PgPool;

pub type IdleCleanupPreserved = (&'static str, Option<serde_json::Value>);
type ProveIdle<'a> =
    Box<dyn FnOnce(&TmuxSourceAuthority<'_>) -> Result<(), IdleCleanupPreserved> + 'a>;

pub struct IdleCleanupRequest<'a> {
    pub session_name: &'a str,
    pub reason: &'a str,
    pub prove_idle: ProveIdle<'a>,
}

pub struct IdleWorkspaceSweep<'a> {
    pub logical_key: &'a str,
    /// Current executions' pane IDs and their launch markers.
    pub current: &'a [(String, String)],
    pub dispatch_in_flight: bool,
    pub idle_for: std::time::Duration,
    pub witness: &'a super::ServerWitness,
}

pub(super) fn support(kind: HostKind, capabilities: HostCapabilities) -> Result<(), &'static str> {
    match kind {
        HostKind::Tmux | HostKind::Herdr if capabilities.idle_cleanup => Ok(()),
        HostKind::Herdr => Err("herdr_idle_cleanup_requires_core"),
        _ => Err("host_idle_cleanup_unsupported"),
    }
}

pub(super) fn cleanup(
    kind: HostKind,
    request: IdleCleanupRequest<'_>,
) -> Result<bool, IdleCleanupPreserved> {
    if kind != HostKind::Tmux {
        return Err(("host_idle_cleanup_unsupported", None));
    }
    with_tmux_source_authority(request.session_name, |authority| {
        (request.prove_idle)(authority)?;
        Ok(TmuxHost
            .kill_output_timeout(
                request.session_name,
                request.reason,
                std::time::Duration::from_secs(2),
            )
            .is_ok_and(|output| output.status.success()))
    })
}

pub fn first_non_tmux_marker(row: &CleanupRow) -> Option<HostKindMarker> {
    row.locator_keys()
        .filter_map(tmux_name_from_session_key)
        .map(|name| read_host_kind_marker(&name))
        .find(|marker| {
            !matches!(
                marker,
                HostKindMarker::Absent | HostKindMarker::Known(HostKind::Tmux)
            )
        })
}

#[derive(Clone, Copy)]
pub struct HostedIdlePolicy {
    pub local_owner_enabled: fn(&str) -> bool,
    pub minimum_idle_minutes: fn() -> u64,
}

pub fn idle_cleanup_support(
    row: &CleanupRow,
    local_owner_enabled: fn(&str) -> bool,
) -> Result<(), CleanupHostRefusal> {
    if row
        .session_key
        .as_deref()
        .and_then(tmux_name_from_session_key)
        .is_none()
    {
        return Err(CleanupHostRefusal::NotLegacyTmux);
    }
    let support = match row.hosted_record() {
        Ok(HostedRecord::Legacy) => match first_non_tmux_marker(row) {
            None => {
                let process = row
                    .locator_keys()
                    .filter_map(tmux_name_from_session_key)
                    .any(|name| {
                        crate::services::session_backend::process_session_pid(&name).is_some()
                    });
                host_for(if process {
                    HostKind::Process
                } else {
                    HostKind::Tmux
                })
                .idle_cleanup_support()
            }
            Some(HostKindMarker::Known(HostKind::Herdr)) => {
                herdr_endpoints().idle_cleanup_support(None)
            }
            Some(HostKindMarker::Known(HostKind::Process)) => {
                host_for(HostKind::Process).idle_cleanup_support()
            }
            Some(_) => return Err(CleanupHostRefusal::NotLegacyTmux),
        },
        Ok(HostedRecord::Known(record)) if record.external().is_some() => {
            return Err(CleanupHostRefusal::Unsupported(
                super::adopted::EXTERNAL_OWNED,
            ));
        }
        Ok(HostedRecord::Known(record)) => {
            herdr_endpoints()
                .idle_cleanup_support(Some(&record))
                .map_err(CleanupHostRefusal::Unsupported)?;
            let logical = &record.owner.logical_key;
            if !local_owner_enabled(&record.owner.owner_node)
                || crate::config::runtime_root().as_deref()
                    != Some(std::path::Path::new(&record.owner.runtime_root))
                || row
                    .session_key
                    .as_deref()
                    .and_then(SessionIdentity::parse)
                    .is_none_or(|key| {
                        key.tmux_name != *logical
                            || key
                                .provider_from_key
                                .is_some_and(|provider| provider != record.owner.provider)
                            || key
                                .token_hash
                                .is_some_and(|token| token != record.owner.discord_token_hash)
                    })
                || read_host_kind_marker(logical) != HostKindMarker::Known(HostKind::Herdr)
                || row.locator_keys().any(|key| {
                    tmux_name_from_session_key(key).is_none_or(|name| {
                        !matches!(
                            read_host_kind_marker(&name),
                            HostKindMarker::Absent | HostKindMarker::Known(HostKind::Herdr)
                        ) || crate::services::session_backend::process_session_pid(&name).is_some()
                    })
                })
            {
                return Err(CleanupHostRefusal::RowConflict);
            }
            Ok(())
        }
        Ok(HostedRecord::Unknown(_)) => return Err(CleanupHostRefusal::NotLegacyTmux),
        Err(_) => return Err(CleanupHostRefusal::RowConflict),
    };
    support.map_err(CleanupHostRefusal::Unsupported)
}

pub trait HostedIdlePort: Send + Sync {
    fn terminate_idle(
        &self,
        pool: PgPool,
        key: String,
        guard: HostedIdleGuard,
    ) -> futures::future::BoxFuture<'_, Result<(), &'static str>>;
}

#[derive(PartialEq, Eq)]
pub struct HostedIdleGuard {
    row: i64,
    minutes: u64,
    record: Box<HostedExecution>,
}

impl HostedIdleGuard {
    pub fn minutes(&self) -> u64 {
        self.minutes
    }

    pub fn execution_nonce(&self) -> &str {
        &self.record.execution_nonce
    }

    pub fn channel_id(&self) -> &str {
        &self.record.owner.channel_id
    }

    pub async fn current(
        &self,
        pool: &PgPool,
        session_key: &str,
        expected: &HostedExecution,
        policy: HostedIdlePolicy,
    ) -> bool {
        self.record.as_ref() == expected
            && matches!(confirm_idle_cleanup_key_pg(pool, session_key, Some(self.minutes), policy).await,
                Ok(Some(guard)) if &guard == self)
    }
}

pub async fn eligible_hosted_pg(pool: &PgPool, ids: &[i64], minutes: u64) -> Vec<i64> {
    if ids.is_empty() {
        return Vec::new();
    }
    let query = format!(
        "SELECT s.id FROM sessions s
         WHERE s.id = ANY($1) AND s.closed_at IS NULL AND s.status = 'idle'
           AND s.provider IN ('claude', 'codex') AND s.hosted_execution->>'state' = 'bound'
           AND s.hosted_execution->'ownership' IS NULL
           AND {}
           AND s.active_dispatch_id IS NULL AND COALESCE(s.active_children, 0) = 0
           AND NOT EXISTS (SELECT 1 FROM sessions child
                           WHERE child.parent_session_id = s.id AND child.closed_at IS NULL)
           AND EXTRACT(EPOCH FROM COALESCE(s.last_heartbeat, s.created_at))
               < EXTRACT(EPOCH FROM NOW()) - $2::text::numeric * 60
           AND (NULLIF(BTRIM(s.instance_id), '') IS NULL
                OR BTRIM(s.instance_id) = s.hosted_execution->'owner'->>'owner_node'
                OR (BTRIM(s.instance_id) = 'single-node' AND $3))",
        idle_cleanup_channel_scope(),
    );
    sqlx::query_scalar(sqlx::AssertSqlSafe(query))
        .bind(ids)
        .bind(minutes.to_string())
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
    minimum_idle_minutes: Option<u64>,
    policy: HostedIdlePolicy,
) -> Result<Option<HostedIdleGuard>, CleanupHostRefusal> {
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
    idle_cleanup_support(&row, policy.local_owner_enabled)?;
    if row.hosted_record().as_ref() != Ok(&found.record) {
        return Err(CleanupHostRefusal::RowConflict);
    }
    match found.record {
        HostedRecord::Legacy => Ok(None),
        HostedRecord::Known(record) => {
            let minutes = minimum_idle_minutes
                .ok_or(CleanupHostRefusal::NotLegacyTmux)?
                .max((policy.minimum_idle_minutes)());
            if row.session_key.as_deref() != Some(session_key)
                || !eligible_hosted_pg(pool, &[row.id], minutes)
                    .await
                    .contains(&row.id)
            {
                return Err(CleanupHostRefusal::Unsupported(
                    "session_occupied_or_recent",
                ));
            }
            Ok(Some(HostedIdleGuard {
                row: row.id,
                minutes,
                record: Box::new(record),
            }))
        }
        HostedRecord::Unknown(_) => Err(CleanupHostRefusal::NotLegacyTmux),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CleanupHostRefusal {
    RowMissing,
    LookupFailed,
    RowConflict,
    NotLegacyTmux,
    Unsupported(&'static str),
}

impl CleanupHostRefusal {
    pub fn reason(self) -> &'static str {
        match self {
            Self::RowMissing => "host_row_missing",
            Self::LookupFailed => "host_lookup_failed",
            Self::RowConflict => "host_row_conflict",
            Self::NotLegacyTmux | Self::Unsupported(_) => "host_not_legacy_tmux",
        }
    }

    pub fn candidate_reason(self) -> &'static str {
        match self {
            Self::Unsupported(reason) => reason,
            other => other.reason(),
        }
    }
}

#[cfg(unix)]
pub fn agy_process_ended(
    record: &crate::db::dispatched_sessions::hosted_execution::HostedExecution,
) -> bool {
    let registry = super::herdr_endpoints();
    let (Some(view), Some(target)) = (registry.view(record), registry.target(record)) else {
        return false;
    };
    let reading = view.read_execution();
    view.ended(record, &reading) && target.provider_absent() == Ok(true)
}
