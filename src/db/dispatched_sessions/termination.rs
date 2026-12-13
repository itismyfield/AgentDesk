//! The session reads and writes of a session force-kill.

use sqlx::postgres::PgRow;
use sqlx::{PgPool, Row};

use super::resolve_session_locator_pg;
use crate::db::agents::resolve_agent_channel_for_provider_pg;
use crate::db::session_agent_resolution::normalize_thread_channel_id;

/// Active dispatch, agent, runtime channel, stored provider and owner instance of a session.
type ForceKillSession = (
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
);

/// The row a primary key or alias names, with the row's current primary key: every later read,
/// write and tmux name must follow that key, never the tail of the key that was asked for.
pub async fn load_force_kill_session_pg(
    pool: &PgPool,
    session_key: &str,
) -> Result<Option<(String, ForceKillSession)>, String> {
    let selected = select(pool, session_key, |row| row.try_get("session_key")).await?;
    Ok(selected.map(|(session, current)| (current, session)))
}

/// The selected row's own key, identity columns (provider, identity kind, token hash, channel)
/// and hosted execution record, as the same read returned them.
pub struct ForceKillHosted {
    pub execution: KillExecution,
    pub session_key: String,
    pub identity: [Option<String>; 4],
    pub hosted: Option<serde_json::Value>,
}

/// [`load_force_kill_session_pg`]'s read with the selected row's hosted record.
pub async fn load_force_kill_session_hosted_pg(
    pool: &PgPool,
    session_key: &str,
) -> Result<Option<(ForceKillSession, ForceKillHosted)>, String> {
    select(pool, session_key, |row| {
        Ok(ForceKillHosted {
            execution: KillExecution {
                row_id: row.try_get("id")?,
                primary: row.try_get("session_key")?,
                owner: row.try_get("instance_id")?,
                nonce: row.try_get("active_turn_nonce")?,
                dispatch: row.try_get("active_dispatch_id")?,
                status: row.try_get("status")?,
                channel: row.try_get("thread_channel_id")?,
                agent: row.try_get("agent_id")?,
                provider: row.try_get("provider")?,
            },
            session_key: row.try_get("session_key")?,
            identity: [
                row.try_get("provider")?,
                row.try_get("identity_kind")?,
                row.try_get("discord_token_hash")?,
                row.try_get("channel_id")?,
            ],
            hosted: row.try_get("hosted_execution")?,
        })
    })
    .await
}

async fn select<R>(
    pool: &PgPool,
    session_key: &str,
    read: impl Fn(&PgRow) -> Result<R, sqlx::Error>,
) -> Result<Option<(ForceKillSession, R)>, String> {
    let resolved_session_key =
        resolve_session_locator_pg(pool, session_key, "force-kill session").await?;
    let Some(resolved_session_key) = resolved_session_key else {
        return Ok(None);
    };
    let row = sqlx::query(
        "SELECT id, active_turn_nonce, status, active_dispatch_id, agent_id, thread_channel_id, provider, instance_id,
                session_key, identity_kind, discord_token_hash, channel_id, hosted_execution
         FROM sessions
         WHERE session_key = $1",
    )
    .bind(&resolved_session_key)
    .fetch_optional(pool)
    .await
    .map_err(|error| {
        format!(
            "load postgres session {session_key}: {}",
            crate::utils::redact::redact_known_secrets(&error.to_string())
        )
    })?;

    let Some(row) = row else {
        return Ok(None);
    };

    let active_dispatch_id: Option<String> = row
        .try_get("active_dispatch_id")
        .map_err(|error| format!("decode active_dispatch_id for {session_key}: {error}"))?;
    let agent_id: Option<String> = row
        .try_get("agent_id")
        .map_err(|error| format!("decode agent_id for {session_key}: {error}"))?;
    let thread_channel_id: Option<String> = row
        .try_get("thread_channel_id")
        .map_err(|error| format!("decode thread_channel_id for {session_key}: {error}"))?;
    let session_provider: Option<String> = row
        .try_get("provider")
        .map_err(|error| format!("decode provider for {session_key}: {error}"))?;
    let instance_id: Option<String> = row
        .try_get("instance_id")
        .map_err(|error| format!("decode instance_id for {session_key}: {error}"))?;
    let read = read(&row).map_err(|error| format!("decode row for {session_key}: {error}"))?;

    // The row's own provider, else what its current key records; the request names neither.
    let key_provider = crate::domain::session_identity::naming::recorded_provider(
        None,
        Some(&resolved_session_key),
    );
    let effective_provider = (session_provider.as_deref())
        .filter(|stored| !stored.trim().is_empty())
        .or(key_provider.as_ref().map(|provider| provider.as_str()));
    let runtime_channel_id =
        if let Some(channel_id) = normalize_thread_channel_id(thread_channel_id.as_deref()) {
            Some(channel_id)
        } else if let Some(agent_id) = agent_id.as_deref() {
            resolve_agent_channel_for_provider_pg(pool, agent_id, effective_provider)
            .await
            .map_err(|error| {
                format!(
                    "resolve postgres channel for session {session_key} / agent {agent_id}: {error}"
                )
            })?
            .and_then(|channel| normalize_thread_channel_id(Some(channel.as_str())))
        } else {
            None
        };

    let session = (
        active_dispatch_id,
        agent_id,
        runtime_channel_id,
        session_provider,
        instance_id,
    );
    Ok(Some((session, read)))
}

#[derive(Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KillExecution {
    row_id: i64,
    pub primary: String,
    pub owner: Option<String>,
    pub nonce: Option<String>,
    pub dispatch: Option<String>,
    status: Option<String>,
    channel: Option<String>,
    agent: Option<String>,
    provider: Option<String>,
}

pub struct LockedExecution(sqlx::Transaction<'static, sqlx::Postgres>);

impl KillExecution {
    pub fn active(&self) -> bool {
        self.status.as_deref() == Some("turn_active")
            && self
                .nonce
                .as_deref()
                .is_some_and(|nonce| !nonce.trim().is_empty())
    }

    pub async fn lock(
        &self,
        pool: &PgPool,
        hosted: Option<&serde_json::Value>,
    ) -> Option<LockedExecution> {
        let mut tx = pool.begin().await.ok()?;
        sqlx::query(
            "SELECT id FROM sessions WHERE id=$1 AND session_key=$2 AND status='turn_active'
            AND active_turn_nonce=$3 AND active_dispatch_id IS NOT DISTINCT FROM $4
            AND instance_id IS NOT DISTINCT FROM $5 AND thread_channel_id IS NOT DISTINCT FROM $6
            AND agent_id IS NOT DISTINCT FROM $7 AND provider IS NOT DISTINCT FROM $8 AND hosted_execution IS NOT DISTINCT FROM $9
            FOR UPDATE NOWAIT",
        )
        .bind(self.row_id)
        .bind(&self.primary)
        .bind(&self.nonce)
        .bind(&self.dispatch)
        .bind(&self.owner)
        .bind(&self.channel)
        .bind(&self.agent)
        .bind(&self.provider)
        .bind(hosted)
        .fetch_one(&mut *tx)
        .await
        .ok()?;
        Some(LockedExecution(tx))
    }
}

impl LockedExecution {
    pub async fn disconnect(mut self, execution: &KillExecution) -> Result<(), String> {
        sqlx::query(
            "UPDATE sessions SET status='disconnected', active_dispatch_id=NULL
            WHERE id=$1 AND session_key=$2 AND active_turn_nonce=$3 AND status='turn_active'
            AND active_dispatch_id IS NOT DISTINCT FROM $4 AND instance_id IS NOT DISTINCT FROM $5
            RETURNING id",
        )
        .bind(execution.row_id)
        .bind(&execution.primary)
        .bind(&execution.nonce)
        .bind(&execution.dispatch)
        .bind(&execution.owner)
        .fetch_one(&mut *self.0)
        .await
        .map_err(|_| "force-kill execution changed".to_owned())?;
        self.0
            .commit()
            .await
            .map_err(|_| "force-kill commit failed".to_owned())
    }
}

pub async fn disconnect_session_pg(pool: &PgPool, session_key: &str) -> Result<(), String> {
    let mut tx = pool
        .begin()
        .await
        .map_err(|error| format!("begin postgres force-kill transaction: {error}"))?;

    sqlx::query(
        "UPDATE sessions
             SET status = 'disconnected',
                 active_dispatch_id = NULL
             WHERE session_key = $1",
    )
    .bind(session_key)
    .execute(&mut *tx)
    .await
    .map_err(|error| format!("disconnect postgres session {session_key}: {error}"))?;

    tx.commit()
        .await
        .map_err(|error| format!("commit postgres force-kill transaction: {error}"))
}
