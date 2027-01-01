#[cfg(any(test, feature = "test-support"))]
use sqlx::PgPool;
use sqlx::{Postgres, Transaction};
use uuid::Uuid;

use crate::domain::cluster_policy::AgentExecutionNode;
use crate::domain::intake_identity::OwnerIdentity;

#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct Preference {
    pub mode: String,
    pub home_instance_id: Option<String>,
    pub revision: i64,
    pub operation_id: Uuid,
}

#[derive(Debug, PartialEq, Eq)]
pub enum WriteOutcome {
    Applied(Preference),
    Reused(Preference),
    Conflict(Option<Preference>),
}

#[derive(Debug, thiserror::Error)]
pub enum WriteError {
    #[error("invalid home preference: {0}")]
    Invalid(&'static str),
    #[error("operation id was reused for a different home write")]
    OperationMismatch,
    #[error(transparent)]
    Storage(#[from] sqlx::Error),
}

pub const CHANNEL_HOMES_SQL: &str = "(SELECT DISTINCT ON (raw_channel_id) * FROM channel_home_preferences ORDER BY raw_channel_id, updated_at DESC, revision DESC)";

pub async fn read<'a>(
    pool: impl sqlx::Executor<'a, Database = Postgres>,
    identity: &OwnerIdentity,
) -> Result<Option<Preference>, sqlx::Error> {
    sqlx::query_as(sqlx::AssertSqlSafe(format!("SELECT mode, home_instance_id, revision, operation_id FROM {CHANNEL_HOMES_SQL} h WHERE raw_channel_id=$1")))
        .bind(identity.raw_channel_id()).fetch_optional(pool).await
}

pub async fn merged_choices(pool: &sqlx::PgPool) -> Result<(i64, String), sqlx::Error> {
    sqlx::query_as(
        "SELECT count(*), COALESCE(string_agg(channel||'='||picked[1]||' ('||saved||')', '; ' ORDER BY channel) FILTER (WHERE differs), '')
         FROM (SELECT raw_channel_id AS channel,
                array_agg(COALESCE(home_instance_id,'auto') ORDER BY updated_at DESC, revision DESC) AS picked,
                string_agg(provider||'='||COALESCE(home_instance_id,'auto'), ', ' ORDER BY provider) AS saved,
                count(DISTINCT COALESCE(home_instance_id,'auto'))>1 AS differs
               FROM channel_home_preferences GROUP BY raw_channel_id HAVING count(*)>1) c",
    )
    .fetch_one(pool)
    .await
}

#[cfg(any(test, feature = "test-support"))]
pub async fn write(
    pool: &PgPool,
    identity: &OwnerIdentity,
    expected_revision: i64,
    operation_id: Uuid,
    home: Option<&str>,
) -> Result<WriteOutcome, WriteError> {
    let mut tx = pool.begin().await?;
    let outcome = write_on_tx(&mut tx, identity, expected_revision, operation_id, home).await?;
    tx.commit().await?;
    Ok(outcome)
}

pub async fn write_on_tx(
    tx: &mut Transaction<'_, Postgres>,
    identity: &OwnerIdentity,
    expected_revision: i64,
    operation_id: Uuid,
    home: Option<&str>,
) -> Result<WriteOutcome, WriteError> {
    if identity.provider().is_empty() || identity.raw_channel_id().is_empty() {
        return Err(WriteError::Invalid("empty channel identity"));
    }
    let next_revision = expected_revision
        .checked_add(1)
        .filter(|_| expected_revision >= 0)
        .ok_or(WriteError::Invalid("invalid expected revision"))?;
    AgentExecutionNode {
        default_node_id: home.map(str::to_owned),
    }
    .validate()
    .map_err(WriteError::Invalid)?;
    let mode = if home.is_some() {
        "override"
    } else {
        "inherit"
    };
    crate::db::channel_custody_lock::lock(tx, identity).await?;
    let channel = OwnerIdentity::new("", identity.raw_channel_id());
    crate::db::channel_custody_lock::lock(tx, &channel).await?;
    let stored = read(&mut **tx, identity).await?;
    if let Some(previous) = &stored
        && previous.operation_id == operation_id
    {
        if previous.revision != next_revision
            || previous.home_instance_id.as_deref() != home
            || previous.mode != mode
        {
            return Err(WriteError::OperationMismatch);
        }
        return Ok(WriteOutcome::Reused(previous.clone()));
    }
    if stored.as_ref().map_or(0, |row| row.revision) != expected_revision {
        return Ok(WriteOutcome::Conflict(stored));
    }
    let saved = sqlx::query_as("INSERT INTO channel_home_preferences (provider,raw_channel_id,mode,home_instance_id,revision,operation_id) VALUES ($1,$2,$3,$4,$5,$6) ON CONFLICT (provider,raw_channel_id) DO UPDATE SET mode=EXCLUDED.mode,home_instance_id=EXCLUDED.home_instance_id,revision=EXCLUDED.revision,operation_id=EXCLUDED.operation_id,updated_at=NOW() RETURNING mode,home_instance_id,revision,operation_id")
        .bind(identity.provider()).bind(identity.raw_channel_id()).bind(mode).bind(home)
        .bind(next_revision).bind(operation_id).fetch_one(&mut **tx).await?;
    Ok(WriteOutcome::Applied(saved))
}

#[cfg(test)]
mod pg_tests;
