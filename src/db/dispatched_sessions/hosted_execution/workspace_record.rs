use serde_json::Value;
use sqlx::{PgExecutor, PgPool, Row};

use super::{HostedLocation, HostedOwner};
use crate::db::dispatched_session_canonical_identity::CanonicalSessionIdentity;

/// An execution with evidence and a display request or a name still to be resolved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DisplayDue {
    pub owner: HostedOwner,
    pub nonce: String,
    pub location: HostedLocation,
    pub name: Option<String>,
}

pub struct DisplayClearScope {
    pub node: String,
    pub runtime_root: String,
}

fn decode<T: serde::de::DeserializeOwned>(value: Value) -> Result<T, String> {
    serde_json::from_value(value).map_err(|error| error.to_string())
}

fn owner_value(owner: &HostedOwner) -> Result<Value, String> {
    serde_json::to_value(owner).map_err(|error| format!("encode owner: {error}"))
}

/// Asks to show `name` for execution `nonce` of `owner`; only a record never asked takes it.
pub(super) async fn request_display_pg<'e>(
    executor: impl PgExecutor<'e>,
    owner: &HostedOwner,
    nonce: &str,
    name: &str,
) -> Result<bool, String> {
    let updated = sqlx::query(
        "UPDATE herdr_execution_workspaces
         SET display_name = $3, display_state = 'requested', updated_at = NOW()
         WHERE execution_nonce = $1 AND owner = $2 AND display_state = 'none'
           AND successor_nonce IS NULL AND state IN ('pending', 'bound')",
    )
    .bind(nonce)
    .bind(owner_value(owner)?)
    .bind(name)
    .execute(executor)
    .await
    .map_err(|error| format!("request herdr display: {error}"))?;
    Ok(updated.rows_affected() == 1)
}

/// Initializes an eligible pre-upgrade execution once its actual name is known.
pub async fn initialize_display_pg(
    pool: &PgPool,
    due: &DisplayDue,
    name: &str,
) -> Result<bool, String> {
    request_display_pg(pool, &due.owner, &due.nonce, name).await
}

/// Cancels a display inside the transaction that records clear's intent for this execution.
pub(in crate::db::dispatched_sessions) async fn cancel_display_pg<'e>(
    executor: impl PgExecutor<'e>,
    execution: Option<&Value>,
    scope: Option<&DisplayClearScope>,
) -> Result<(), sqlx::Error> {
    let (Some(execution), Some(scope)) = (execution, scope) else {
        return Ok(());
    };
    sqlx::query(
        "UPDATE herdr_execution_workspaces
         SET display_state = 'cancelled', updated_at = NOW()
         WHERE execution_nonce = $1::JSONB ->> 'execution_nonce'
           AND owner = $1::JSONB -> 'owner' AND display_state IN ('none', 'requested')
           AND owner ->> 'owner_node' = $2 AND owner ->> 'runtime_root' = $3
           AND COALESCE(location ->> 'execution_node', $2) = $2",
    )
    .bind(execution)
    .bind(&scope.node)
    .bind(&scope.runtime_root)
    .execute(executor)
    .await
    .map(drop)
}

/// The local channel clear's durable boundary cancels the current incarnation only.
pub async fn cancel_channel_display_pg(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    provider: &str,
    identity: CanonicalSessionIdentity<'_>,
    scope: &DisplayClearScope,
) -> Result<(), sqlx::Error> {
    let execution: Option<Value> = sqlx::query_scalar(
        "SELECT hosted_execution FROM sessions
         WHERE provider = $1 AND identity_kind = 'discord_channel'
           AND discord_token_hash = $2 AND channel_id = $3
           AND hosted_execution #>> '{owner,owner_node}' = $4
           AND hosted_execution #>> '{owner,runtime_root}' = $5
         FOR UPDATE",
    )
    .bind(provider)
    .bind(identity.discord_token_hash)
    .bind(identity.channel_id)
    .bind(&scope.node)
    .bind(&scope.runtime_root)
    .fetch_optional(&mut **tx)
    .await?;
    cancel_display_pg(&mut **tx, execution.as_ref(), Some(scope)).await
}

/// Records the workspace that shows execution `nonce`'s marker, only while `name` is still
/// asked for and the execution's sessions row holds it, live, with launch evidence.
pub async fn admit_display_pg(
    pool: &PgPool,
    nonce: &str,
    name: &str,
    workspace_id: &str,
    witness: Value,
) -> Result<bool, String> {
    let updated = sqlx::query(
        "UPDATE herdr_execution_workspaces kept
         SET workspace_id = $3, witness = $4, updated_at = NOW()
         WHERE kept.execution_nonce = $1 AND kept.display_name = $2
           AND kept.display_state = 'requested'
           AND (kept.workspace_id IS NULL OR kept.workspace_id = $3)
           AND EXISTS (
               SELECT 1 FROM sessions s
               WHERE s.hosted_execution ->> 'execution_nonce' = $1
                 AND s.hosted_execution ->> 'state' IN ('pending', 'bound')
                 AND jsonb_typeof(s.hosted_execution -> 'expected') = 'object'
                 AND s.hosted_execution -> 'owner' = kept.owner)",
    )
    .bind(nonce)
    .bind(name)
    .bind(workspace_id)
    .bind(witness)
    .execute(pool)
    .await
    .map_err(|error| format!("admit herdr display: {error}"))?;
    Ok(updated.rows_affected() == 1)
}

/// Ends an asked-for display as `state` (`shown` or `kept`).
pub async fn finish_display_pg(pool: &PgPool, nonce: &str, state: &str) -> Result<(), String> {
    sqlx::query(
        "UPDATE herdr_execution_workspaces SET display_state = $2, updated_at = NOW()
         WHERE execution_nonce = $1 AND display_state = 'requested'",
    )
    .bind(nonce)
    .bind(state)
    .execute(pool)
    .await
    .map(drop)
    .map_err(|error| format!("finish herdr display: {error}"))
}

/// Eligible displays on `node`, including executions backfilled without a display name.
pub async fn displays_due_pg(pool: &PgPool, node: &str) -> Result<Vec<DisplayDue>, String> {
    select_displays_pg(pool, Some(node), None).await
}

pub async fn display_due_for_nonce_pg(
    pool: &PgPool,
    nonce: &str,
) -> Result<Option<DisplayDue>, String> {
    Ok(select_displays_pg(pool, None, Some(nonce)).await?.pop())
}

async fn select_displays_pg(
    pool: &PgPool,
    node: Option<&str>,
    nonce: Option<&str>,
) -> Result<Vec<DisplayDue>, String> {
    let rows = sqlx::query(
        "SELECT kept.execution_nonce, kept.owner, kept.location, kept.display_name
         FROM herdr_execution_workspaces kept
         JOIN sessions s ON s.hosted_execution ->> 'execution_nonce' = kept.execution_nonce
         WHERE kept.display_state IN ('none', 'requested')
           AND kept.successor_nonce IS NULL
           AND ($1::TEXT IS NULL OR kept.location ->> 'execution_node' = $1)
           AND ($2::TEXT IS NULL OR kept.execution_nonce = $2)
           AND jsonb_typeof(kept.location) = 'object'
           AND s.hosted_execution ->> 'state' IN ('pending', 'bound')
           AND jsonb_typeof(s.hosted_execution -> 'expected') = 'object'
           AND s.hosted_execution -> 'owner' = kept.owner
         ORDER BY kept.execution_nonce",
    )
    .bind(node)
    .bind(nonce)
    .fetch_all(pool)
    .await
    .map_err(|error| format!("list herdr displays: {error}"))?;
    let due = |row: &sqlx::postgres::PgRow| -> Result<DisplayDue, String> {
        Ok(DisplayDue {
            nonce: row.try_get("execution_nonce").map_err(|e| e.to_string())?,
            owner: decode(row.try_get("owner").map_err(|e| e.to_string())?)?,
            location: decode(row.try_get("location").map_err(|e| e.to_string())?)?,
            name: row.try_get("display_name").map_err(|e| e.to_string())?,
        })
    };
    rows.iter().map(due).collect()
}
