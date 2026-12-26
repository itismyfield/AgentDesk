use sqlx::{PgConnection, PgPool};

use super::resolve_session_locator_pg;
use crate::db::agents::resolve_agent_channel_for_provider_pg;
use crate::db::session_agent_resolution::normalize_thread_channel_id;
use crate::db::session_status::{AWAITING_BG, IDLE};

type ForceKillSession = (
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
);

pub async fn load_force_kill_session_pg(
    pool: &PgPool,
    session_key: &str,
) -> Result<Option<(String, ForceKillSession)>, String> {
    let selected = select(pool, session_key).await?;
    Ok(selected.map(|(session, row)| (row.session_key, session)))
}

pub struct ForceKillHosted {
    pub execution: KillExecution,
    pub session_key: String,
    pub identity: [Option<String>; 4],
    pub hosted: Option<serde_json::Value>,
}

pub async fn load_force_kill_session_hosted_pg(
    pool: &PgPool,
    session_key: &str,
) -> Result<Option<(ForceKillSession, ForceKillHosted)>, String> {
    let selected = select(pool, session_key).await?;
    Ok(selected.map(|(session, row)| {
        let hosted = ForceKillHosted {
            execution: KillExecution {
                row_id: row.id,
                primary: row.session_key.clone(),
                owner: row.instance_id,
                nonce: row.active_turn_nonce,
                dispatch: row.active_dispatch_id,
                status: row.status,
                channel: row.thread_channel_id,
                agent: row.agent_id,
                provider: row.provider.clone(),
            },
            session_key: row.session_key,
            identity: [
                row.provider,
                row.identity_kind,
                row.discord_token_hash,
                row.channel_id,
            ],
            hosted: row.hosted_execution,
        };
        (session, hosted)
    }))
}

#[derive(sqlx::FromRow)]
struct ForceKillRow {
    id: i64,
    active_turn_nonce: Option<String>,
    status: Option<String>,
    active_dispatch_id: Option<String>,
    agent_id: Option<String>,
    thread_channel_id: Option<String>,
    provider: Option<String>,
    instance_id: Option<String>,
    session_key: String,
    identity_kind: Option<String>,
    discord_token_hash: Option<String>,
    channel_id: Option<String>,
    hosted_execution: Option<serde_json::Value>,
}

async fn select(
    pool: &PgPool,
    session_key: &str,
) -> Result<Option<(ForceKillSession, ForceKillRow)>, String> {
    let resolved_session_key =
        resolve_session_locator_pg(pool, session_key, "force-kill session").await?;
    let Some(resolved_session_key) = resolved_session_key else {
        return Ok(None);
    };
    let row = sqlx::query_as::<_, ForceKillRow>(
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

    let key_provider = crate::domain::session_identity::naming::recorded_provider(
        None,
        Some(&resolved_session_key),
    );
    let effective_provider = (row.provider.as_deref())
        .filter(|stored| !stored.trim().is_empty())
        .or(key_provider.as_ref().map(|provider| provider.as_str()));
    let runtime_channel_id =
        if let Some(channel_id) = normalize_thread_channel_id(row.thread_channel_id.as_deref()) {
            Some(channel_id)
        } else if let Some(agent_id) = row.agent_id.as_deref() {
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
        row.agent_id.clone(),
        runtime_channel_id,
        row.provider.clone(),
        row.instance_id.clone(),
    );
    Ok(Some((session, row)))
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

pub async fn disconnect_and_forget_provider_pg(
    pool: &PgPool,
    session_key: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE sessions
         SET status = 'disconnected',
             claude_session_id = NULL,
             raw_provider_session_id = NULL
         WHERE session_key = $1",
    )
    .bind(session_key)
    .execute(pool)
    .await
    .map(drop)
}

pub async fn disconnect_channel_turns_pg(
    pool: &PgPool,
    thread_channel_id: &str,
) -> Result<u64, sqlx::Error> {
    sqlx::query(
        "UPDATE sessions
            SET status = 'disconnected'
          WHERE thread_channel_id = $1
            AND status IN ('turn_active', 'working')",
    )
    .bind(thread_channel_id)
    .execute(pool)
    .await
    .map(|result| result.rows_affected())
}

pub async fn disconnect_cancelled_turn_pg(
    pool: &PgPool,
    session_key: &str,
    hosted: Option<serde_json::Value>,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE sessions
            SET status = 'disconnected',
                claude_session_id = NULL
          WHERE session_key = $1
            AND hosted_execution IS NOT DISTINCT FROM $2
            AND COALESCE(hosted_execution->>'state', 'retired') = 'retired'",
    )
    .bind(session_key)
    .bind(hosted)
    .execute(pool)
    .await
    .map(drop)
}

pub async fn disconnect_unhosted_pg(pool: &PgPool, session_key: &str) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE sessions
         SET status = 'disconnected'
         WHERE session_key = $1 AND hosted_execution IS NULL",
    )
    .bind(session_key)
    .execute(pool)
    .await
    .map(drop)
}

pub async fn release_failed_delivery_pg(
    pool: &PgPool,
    thread_channel_id: &str,
    outbox_id: i64,
) -> Result<u64, sqlx::Error> {
    sqlx::query(
        "WITH lock_guard AS (
            SELECT pg_advisory_xact_lock(1752, hashtext($1))
         ),
         failed_outbox AS (
            SELECT id, session_key
              FROM message_outbox
             WHERE id = $2
         )
         UPDATE sessions
            SET status = 'idle',
                active_turn_delivery_outbox_id = NULL
           FROM failed_outbox, lock_guard
          WHERE sessions.thread_channel_id = $1
            AND sessions.status IN ('turn_active', 'working')
            AND sessions.active_turn_delivery_outbox_id = failed_outbox.id
            AND (
                failed_outbox.session_key IS NULL
                OR failed_outbox.session_key = ''
                OR sessions.session_key = failed_outbox.session_key
            )",
    )
    .bind(thread_channel_id)
    .bind(outbox_id)
    .execute(pool)
    .await
    .map(|result| result.rows_affected())
}

pub async fn clear_delivery_marker_pg(
    connection: &mut PgConnection,
    session_key: &str,
    thread_channel_id: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE sessions
            SET active_turn_delivery_outbox_id = NULL
          WHERE session_key = $1
            AND thread_channel_id = $2
            AND active_turn_delivery_outbox_id IS NOT NULL",
    )
    .bind(session_key)
    .bind(thread_channel_id)
    .execute(connection)
    .await
    .map(drop)
}

pub async fn clear_idle_recap_pg(
    pool: &PgPool,
    session_key: &str,
    expected_message_id: i64,
) -> Result<bool, sqlx::Error> {
    sqlx::query(
        "UPDATE sessions
         SET idle_recap_message_id = NULL,
             idle_recap_channel_id = NULL
         WHERE session_key = $1
           AND idle_recap_message_id = $2",
    )
    .bind(session_key)
    .bind(expected_message_id)
    .execute(pool)
    .await
    .map(|result| result.rows_affected() > 0)
}

pub(crate) async fn forget_agent_pg(
    connection: &mut PgConnection,
    agent_id: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query("UPDATE sessions SET agent_id = NULL WHERE agent_id = $1")
        .bind(agent_id)
        .execute(connection)
        .await
        .map(drop)
}

pub(crate) async fn close_background_child_pg(
    connection: &mut PgConnection,
    child_id: i64,
    parent_id: Option<i64>,
    status: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query("UPDATE sessions SET closed_at = NOW(), status = $2 WHERE id = $1")
        .bind(child_id)
        .bind(status)
        .execute(&mut *connection)
        .await?;
    let Some(parent_id) = parent_id else {
        return Ok(());
    };
    sqlx::query("SELECT 1 FROM sessions WHERE id = $1 FOR NO KEY UPDATE")
        .bind(parent_id)
        .execute(&mut *connection)
        .await?;
    sqlx::query(
        "UPDATE sessions
            SET active_children = GREATEST(active_children - 1, 0),
                status = CASE
                    WHEN GREATEST(active_children - 1, 0) = 0
                     AND status = $2
                     AND NOT EXISTS (
                         SELECT 1 FROM sessions child
                          WHERE child.parent_session_id = sessions.id
                            AND child.closed_at IS NULL
                     )
                    THEN $3
                    ELSE status
                END
          WHERE id = $1",
    )
    .bind(parent_id)
    .bind(AWAITING_BG)
    .bind(IDLE)
    .execute(connection)
    .await
    .map(drop)
}
