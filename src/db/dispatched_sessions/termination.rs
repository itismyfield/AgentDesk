use sqlx::{PgConnection, PgPool};

use super::load_resolved_session;
use crate::db::agents::resolve_agent_channel_for_provider_pg;
use crate::db::session_agent_resolution::normalize_thread_channel_id;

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
    Ok(selected.map(|(session, row)| (row.execution.primary, session)))
}

pub struct ForceKillHosted {
    pub execution: KillExecution,
    pub session_key: String,
    pub identity: [Option<String>; 4],
    pub hosted: Option<serde_json::Value>,
    version: String,
}

impl ForceKillHosted {
    pub async fn disconnect_ended_project_session(&self, pool: &PgPool) -> sqlx::Result<bool> {
        use super::hosted_execution::{HostedRecord, HostedState};
        match HostedRecord::decode(self.hosted.as_ref()) {
            HostedRecord::Legacy => {}
            HostedRecord::Known(record)
                if record.state == HostedState::Retired
                    && (record.on_retired_host()
                        || !record.direct
                            && record.location.is_none()
                            && record.retired_without_evidence())
                    && record.external().is_none()
                    && self.execution.execution_node.as_ref() == Some(&record.owner.owner_node)
                    && super::hosted_execution::owner_matches_row(
                        &record.owner,
                        &self.identity,
                    ) => {}
            _ => return Ok(false),
        }
        let result = sqlx::query(
            "UPDATE sessions s SET status='disconnected'
             WHERE s.id=$1 AND s.session_key=$2 AND s.xmin::text=$3
               AND s.status IN ('idle','turn_active','working')
               AND (s.hosted_execution IS NULL OR (s.status='idle' AND s.active_turn_nonce IS NULL))
               AND CASE WHEN s.hosted_execution IS NULL THEN session_idle_status(s, s.hosted_execution)='disconnected'
                        ELSE NOT replay_session_held(s.current_replay_receipt_id, s.active_dispatch_id) END
               AND s.active_turn_delivery_outbox_id IS NULL AND COALESCE(s.active_children,0)=0
               AND NOT EXISTS (SELECT FROM sessions child WHERE child.parent_session_id=s.id AND child.closed_at IS NULL)
               AND EXISTS (SELECT FROM projects p JOIN project_items i ON i.project_id=p.id
                   JOIN stage_runs r ON r.item_uid=i.uid
                   WHERE p.control='stopping' AND r.state='settled' AND r.kind='work' AND r.executor->>'type'='agent'
                     AND r.executor->>'agent'=s.agent_id
                     AND r.evidence->>'thread_id'=COALESCE(NULLIF(s.thread_channel_id,''),s.channel_id))",
        )
        .bind(self.execution.row_id)
        .bind(&self.session_key)
        .bind(&self.version)
        .execute(pool)
        .await?;
        Ok(result.rows_affected() == 1)
    }
}

pub async fn load_force_kill_session_hosted_pg(
    pool: &PgPool,
    session_key: &str,
) -> Result<Option<(ForceKillSession, ForceKillHosted)>, String> {
    let selected = select(pool, session_key).await?;
    Ok(selected.map(|(session, row)| {
        let hosted = ForceKillHosted {
            version: row.version,
            session_key: row.execution.primary.clone(),
            identity: [
                row.execution.provider.clone(),
                row.identity_kind,
                row.discord_token_hash,
                row.channel_id,
            ],
            execution: row.execution,
            hosted: row.hosted_execution,
        };
        (session, hosted)
    }))
}

#[derive(sqlx::FromRow)]
struct ForceKillRow {
    version: String,
    #[sqlx(flatten)]
    execution: KillExecution,
    identity_kind: Option<String>,
    discord_token_hash: Option<String>,
    channel_id: Option<String>,
    hosted_execution: Option<serde_json::Value>,
}

async fn select(
    pool: &PgPool,
    session_key: &str,
) -> Result<Option<(ForceKillSession, ForceKillRow)>, String> {
    let row = load_resolved_session::<ForceKillRow>(
        pool, session_key, "force-kill session", "postgres session",
        "SELECT id AS row_id, xmin::text AS version, active_turn_nonce AS nonce, status, active_dispatch_id AS dispatch,
                agent_id AS agent, thread_channel_id AS channel, provider, instance_id AS execution_node,
                session_key AS \"primary\", identity_kind, discord_token_hash, channel_id, hosted_execution
         FROM sessions
         WHERE session_key = $1",
    )
    .await?;
    let Some(row) = row else {
        return Ok(None);
    };

    let execution = &row.execution;
    let key_provider =
        crate::domain::session_identity::naming::recorded_provider(None, Some(&execution.primary));
    let effective_provider = (execution.provider.as_deref())
        .filter(|stored| !stored.trim().is_empty())
        .or(key_provider.as_ref().map(|provider| provider.as_str()));
    let runtime_channel_id =
        if let Some(channel_id) = normalize_thread_channel_id(execution.channel.as_deref()) {
            Some(channel_id)
        } else if let Some(agent_id) = execution.agent.as_deref() {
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
        execution.agent.clone(),
        runtime_channel_id,
        execution.provider.clone(),
        execution.execution_node.clone(),
    );
    Ok(Some((session, row)))
}

#[derive(Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, sqlx::FromRow)]
#[serde(deny_unknown_fields)]
pub struct KillExecution {
    row_id: i64,
    pub primary: String,
    #[serde(rename = "owner")]
    pub execution_node: Option<String>,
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
        .bind(&self.execution_node)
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
        .bind(&execution.execution_node)
        .fetch_one(&mut *self.0)
        .await
        .map_err(|_| "force-kill execution changed".to_owned())?;
        self.0
            .commit()
            .await
            .map_err(|_| "force-kill commit failed".to_owned())
    }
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

pub async fn prepare_mailbox_disconnect_pg(
    tx: &mut PgConnection,
    channel: &str,
    revision: &str,
    has_token: bool,
) -> sqlx::Result<Option<u64>> {
    let row: Option<(i64, bool)> = sqlx::query_as(
        "SELECT id, status IN ('turn_active', 'working') FROM sessions
         WHERE channel_id = $1 AND id::text || '/' || xmin::text = $2
           AND (thread_channel_id = $1 OR ($3 AND thread_channel_id IS NULL))
           AND status IN ('turn_active', 'working', 'idle', 'disconnected', 'aborted')
           AND COALESCE(active_children, 0) = 0 AND active_dispatch_id IS NULL
           AND NOT replay_session_held(current_replay_receipt_id, active_dispatch_id)
           AND NOT EXISTS (SELECT 1 FROM sessions child WHERE child.parent_session_id = sessions.id
                           AND child.closed_at IS NULL)
         FOR UPDATE NOWAIT",
    )
    .bind(channel)
    .bind(revision)
    .bind(has_token)
    .fetch_optional(&mut *tx)
    .await?;
    match row {
        Some((id, true)) => {
            sqlx::query("UPDATE sessions SET status = 'disconnected' WHERE id = $1")
                .bind(id)
                .execute(tx)
                .await
                .map(|result| Some(result.rows_affected()))
        }
        Some((_, false)) if has_token => Ok(Some(0)),
        _ => Ok(None),
    }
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
