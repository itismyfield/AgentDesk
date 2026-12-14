//! Host check HTTP kill-tmux and idle cleanup run before their first probe or write.
//! Only one found sessions row with no hosted record and no non-tmux marker is legacy.

use sqlx::PgPool;

use crate::db::dispatched_session_canonical_identity::{
    CanonicalSessionIdentity, SessionIdentityKind,
};
use crate::db::dispatched_sessions::hosted_execution::{
    CleanupRow, HostedExecution, HostedLookup, HostedLookupKey, HostedRecord, load_cleanup_row_pg,
    load_hosted_execution_pg,
};
use crate::domain::host_observation::{HostKind, HostKindMarker};
use crate::domain::session_identity::{SessionIdentity, tmux_name_from_session_key};
use crate::services::session_host::read_host_kind_marker;
use crate::services::session_host::{herdr_endpoints, host_for};

/// Legacy rows also require every locator's marker to be absent or tmux.
pub fn cleanup_row_deletable(row: &CleanupRow) -> bool {
    row.record_deletable() && (!row.is_legacy() || first_non_tmux_marker(row).is_none())
}

fn first_non_tmux_marker(row: &CleanupRow) -> Option<HostKindMarker> {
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

pub(crate) fn idle_cleanup_support(row: &CleanupRow) -> Result<(), CleanupHostRefusal> {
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
        Ok(HostedRecord::Known(record)) => {
            herdr_endpoints()
                .idle_cleanup_support(Some(&record))
                .map_err(CleanupHostRefusal::Unsupported)?;
            let logical = &record.owner.logical_key;
            if !crate::services::session_host::operation_policy::terminate_enabled()
                || crate::config::session_hosts::local_node().as_ref()
                    != Some(&record.owner.owner_node)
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

    pub(crate) fn channel_id(&self) -> &str {
        &self.record.owner.channel_id
    }

    pub async fn current(
        &self,
        pool: &PgPool,
        session_key: &str,
        expected: &HostedExecution,
    ) -> bool {
        self.record.as_ref() == expected
            && matches!(confirm_idle_cleanup_key_pg(pool, session_key, Some(self.minutes)).await,
                Ok(Some(guard)) if &guard == self)
    }
}

pub(crate) async fn eligible_hosted_pg(pool: &PgPool, ids: &[i64], minutes: u64) -> Vec<i64> {
    if ids.is_empty() {
        return Vec::new();
    }
    sqlx::query_scalar(
        "SELECT s.id FROM sessions s
         WHERE s.id = ANY($1) AND s.closed_at IS NULL AND s.status = 'idle'
           AND s.provider IN ('claude', 'codex') AND s.hosted_execution->>'state' = 'bound'
           AND s.thread_channel_id IS NULL AND BTRIM(s.session_key) !~ '-t[0-9]{15,}(-dev)?$'
           AND s.active_dispatch_id IS NULL AND COALESCE(s.active_children, 0) = 0
           AND NOT EXISTS (SELECT 1 FROM sessions child
                           WHERE child.parent_session_id = s.id AND child.closed_at IS NULL)
           AND EXTRACT(EPOCH FROM COALESCE(s.last_heartbeat, s.created_at))
               < EXTRACT(EPOCH FROM NOW()) - $2::text::numeric * 60
           AND (NULLIF(BTRIM(s.instance_id), '') IS NULL
                OR BTRIM(s.instance_id) = s.hosted_execution->'owner'->>'owner_node'
                OR (BTRIM(s.instance_id) = 'single-node' AND $3))",
    )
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

pub(crate) async fn confirm_idle_cleanup_key_pg(
    pool: &PgPool,
    session_key: &str,
    minimum_idle_minutes: Option<u64>,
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
    idle_cleanup_support(&row)?;
    if row.hosted_record().as_ref() != Ok(&found.record) {
        return Err(CleanupHostRefusal::RowConflict);
    }
    match found.record {
        HostedRecord::Legacy => Ok(None),
        HostedRecord::Known(record) => {
            let minutes = minimum_idle_minutes
                .ok_or(CleanupHostRefusal::NotLegacyTmux)?
                .max(crate::config::session_hosts::idle_cleanup_threshold().minutes());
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
    /// No sessions row: never read as a legacy tmux session.
    RowMissing,
    LookupFailed,
    RowConflict,
    /// A hosted record of any state, an unreadable one, or a non-tmux host marker.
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

    pub(crate) fn candidate_reason(self) -> &'static str {
        match self {
            Self::Unsupported(reason) => reason,
            other => other.reason(),
        }
    }
}

/// `Ok(None)` only when no row matches; a found row must be legacy tmux.
async fn legacy_row_if_found_pg(
    pool: &PgPool,
    key: HostedLookupKey<'_>,
) -> Result<Option<i64>, CleanupHostRefusal> {
    let session_id = match load_hosted_execution_pg(pool, key).await {
        HostedLookup::Found(found) if found.record == HostedRecord::Legacy => found.session_id(),
        HostedLookup::Found(_) => return Err(CleanupHostRefusal::NotLegacyTmux),
        HostedLookup::Missing => return Ok(None),
        HostedLookup::Unknown(_) => return Err(CleanupHostRefusal::LookupFailed),
        HostedLookup::Conflict(_) => return Err(CleanupHostRefusal::RowConflict),
    };
    // The record is read again with every locator's marker, as ordinary cleanup reads it.
    match load_cleanup_row_pg(pool, session_id).await {
        Ok(Some(row)) if row.is_legacy() && cleanup_row_deletable(&row) => Ok(Some(session_id)),
        Ok(Some(_)) => Err(CleanupHostRefusal::NotLegacyTmux),
        Ok(None) => Ok(None),
        Err(_) => Err(CleanupHostRefusal::LookupFailed),
    }
}

/// Checks the channel's canonical row first; `session_key` names the tmux session only
/// after that, and its row must be the canonical one when both exist.
pub async fn confirm_legacy_tmux_channel_pg(
    pool: &PgPool,
    provider: &str,
    token_hash: &str,
    channel_id: &str,
    session_key: impl FnOnce() -> Option<String>,
) -> Result<String, CleanupHostRefusal> {
    let identity = CanonicalSessionIdentity {
        kind: SessionIdentityKind::DiscordChannel,
        discord_token_hash: token_hash,
        channel_id,
    };
    let canonical =
        legacy_row_if_found_pg(pool, HostedLookupKey::Canonical { provider, identity }).await?;
    let session_key = session_key().ok_or(CleanupHostRefusal::RowMissing)?;
    let keyed = legacy_row_if_found_pg(pool, HostedLookupKey::SessionKey(&session_key))
        .await?
        .ok_or(CleanupHostRefusal::RowMissing)?;
    if canonical.is_some_and(|canonical| canonical != keyed) {
        return Err(CleanupHostRefusal::RowConflict);
    }
    Ok(session_key)
}
