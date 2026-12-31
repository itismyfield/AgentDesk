use super::OwnerIdentity;
use crate::db::channel_custody_lock;
use crate::domain::intake_identity::MISSING_STAMP;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqlx::{PgPool, Postgres, Transaction};
use std::future::Future;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, sqlx::FromRow)]
#[serde(deny_unknown_fields)]
pub struct Origin {
    pub(super) delivery: i64,
    pub(super) provider: String,
    pub(super) channel: String,
    pub(super) executor: String,
    pub(super) generation: i64,
    pub(super) receipt: i64,
    pub(super) nonce: String,
    pub(super) incarnation: String,
    pub(super) binding: serde_json::Value,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    #[sqlx(skip)]
    project: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Artifact {
    origin: Box<Origin>,
    payload_hash: String,
}

pub(crate) fn hash(payload: &str) -> String {
    hex::encode(Sha256::digest(payload.as_bytes()))
}

impl Origin {
    pub fn provider(&self) -> &str {
        &self.provider
    }

    pub async fn start_prompt(&self, pool: &PgPool) -> Result<(), AcquireError> {
        let scope = Scope {
            pool: pool.clone(),
            provider: self.provider.clone(),
            execution: None,
        };
        let guard = scope
            .acquire(&self.channel, "", Some(&self.seal("")))
            .await?;
        if self.delivery == 0 {
            return Ok(());
        }
        let mut tx = guard.0.ok_or(AcquireError::Withheld(MISSING_STAMP))?;
        let updated = sqlx::query("UPDATE intake_outbox SET replay_disposition='started_unclassified'
            WHERE id=$1 AND replay_episode_nonce=$2 AND replay_disposition IN ('registered_not_started','started_unclassified')")
            .bind(self.receipt).bind(&self.nonce).execute(&mut *tx).await?;
        if updated.rows_affected() != 1 {
            return Err(AcquireError::Withheld("recorded input ownership changed"));
        }
        Ok(tx.commit().await?)
    }

    pub fn restore_execution(&self, scope: &mut Scope, channel: u64) -> bool {
        if self.provider != scope.provider || self.channel != channel.to_string() {
            return false;
        }
        let saved = (self.executor.clone(), self.generation);
        scope.execution.get_or_insert_with(|| saved.clone()) == &saved
    }

    pub fn seal(&self, payload: &str) -> Artifact {
        Artifact {
            origin: Box::new(self.clone()),
            payload_hash: hash(payload),
        }
    }
}

#[derive(Clone, Debug)]
pub struct Scope {
    pub pool: PgPool,
    pub provider: String,
    pub execution: Option<(String, i64)>,
}

#[derive(Debug, thiserror::Error)]
pub enum AcquireError {
    #[error("{0}")]
    Withheld(&'static str),
    #[error(transparent)]
    Database(#[from] sqlx::Error),
}

#[must_use]
pub struct EffectGuard(Option<Transaction<'static, Postgres>>);

async fn begin(pool: &PgPool) -> Result<Transaction<'static, Postgres>, sqlx::Error> {
    let mut tx = pool.begin().await?;
    sqlx::query("SET LOCAL idle_in_transaction_session_timeout='65s'")
        .execute(&mut *tx)
        .await?;
    Ok(tx)
}

impl Scope {
    pub async fn verified_foreground(&self, channel: u64, id: u64) -> bool {
        sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS (SELECT 1 FROM intake_outbox WHERE provider=$1
             AND channel_id=$2 AND user_msg_id=$3 AND turn_kind='foreground'
             AND verified_human IS TRUE)",
        )
        .bind(&self.provider)
        .bind(channel.to_string())
        .bind(id.to_string())
        .fetch_one(&self.pool)
        .await
        .unwrap_or(false)
    }

    fn owner_origin(&self, channel: String) -> Option<Origin> {
        let (executor, generation) = self.execution.clone()?;
        Some(Origin {
            provider: self.provider.clone(),
            channel,
            executor,
            generation,
            ..Origin::default()
        })
    }

    pub fn stamp(&self) -> Option<Artifact> {
        Some(self.owner_origin(String::new())?.seal(""))
    }

    pub fn execution_origin(&self, channel: u64) -> Option<Origin> {
        let mut origin = self.owner_origin(channel.to_string())?;
        origin.project = true;
        Some(origin)
    }

    pub fn stamp_for(&self, channel: u64) -> Option<Artifact> {
        Some(self.owner_origin(channel.to_string())?.seal(""))
    }

    pub(crate) async fn reply_origin(
        &self,
        channel: u64,
        message: u64,
        payload: &str,
    ) -> Result<Option<Artifact>, String> {
        let origin = source_origin(
            Some(&self.pool),
            &self.provider,
            &channel.to_string(),
            &message.to_string(),
            None,
        )
        .await?;
        Ok(origin.map(|origin| origin.seal(payload)))
    }

    pub(crate) fn executed(&self, output: Option<&Artifact>) -> bool {
        let ours = output.filter(|output| output.provider() == self.provider);
        let made_by = ours.map(|o| (o.origin.executor.clone(), o.origin.generation));
        self.execution.is_none() || self.execution == made_by
    }

    #[cfg(any(test, feature = "test-support"))]
    pub async fn acquire_for_test(
        &self,
        channel: &str,
        payload: &str,
        artifact: Option<&Artifact>,
    ) -> Result<EffectGuard, AcquireError> {
        self.acquire(channel, payload, artifact).await
    }

    pub(crate) async fn acquire(
        &self,
        channel: &str,
        payload: &str,
        artifact: Option<&Artifact>,
    ) -> Result<EffectGuard, AcquireError> {
        let id = OwnerIdentity::new(&self.provider, channel);
        let input = artifact.filter(|artifact| artifact.origin.delivery != 0);
        if let Some(artifact) = input {
            let o = &artifact.origin;
            if o.provider != id.provider()
                || o.channel != id.raw_channel_id()
                || artifact.payload_hash != hash(payload)
                || !o.binding.is_object()
                || o.delivery <= 0
                || o.receipt <= 0
                || o.generation < 0
                || o.executor.trim().is_empty()
                || o.nonce.trim().is_empty()
                || o.incarnation.trim().is_empty()
            {
                return Err(AcquireError::Withheld(
                    "output origin scope or payload changed",
                ));
            }
        }
        let mut tx = begin(&self.pool).await?;
        channel_custody_lock::lock(&mut tx, &id).await?;
        match (input, artifact) {
            (Some(artifact), _) => {
                let o = &artifact.origin;
                let valid: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM intake_session_owners o JOIN intake_outbox r ON r.id=$6 JOIN intake_outbox d ON r.id=d.routing_receipt_id AND o.provider=d.provider AND o.raw_channel_id=d.channel_id AND o.owner_instance_id=d.owner_instance_id AND o.generation=d.owner_generation AND o.status='active' AND o.routing_cleanup IS NULL WHERE d.id=$1 AND d.provider=$2 AND d.channel_id=$3 AND d.routing_state='admitted' AND d.owner_instance_id=$4 AND d.owner_generation=$5 AND r.replay_episode_nonce=$7 AND r.replay_owner_incarnation=$8 AND r.replay_disposition IN ('registered_not_started','started_unclassified','classified_normal') AND r.replay_preserved #> '{projection,binding}'=$9::jsonb FOR SHARE OF o, r, d)")
                    .bind(o.delivery).bind(&o.provider).bind(&o.channel).bind(&o.executor)
                    .bind(o.generation).bind(o.receipt).bind(&o.nonce).bind(&o.incarnation)
                    .bind(&o.binding).fetch_one(&mut *tx).await?;
                if !valid {
                    return Err(AcquireError::Withheld(
                        "output owner or original source revoked",
                    ));
                }
            }
            (None, Some(Artifact { origin, .. })) => {
                if origin.provider != id.provider()
                    || !origin.channel.is_empty() && origin.channel != id.raw_channel_id()
                {
                    return Err(AcquireError::Withheld("output owner scope changed"));
                }
                let owns: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM intake_session_owners
                    WHERE provider=$1 AND raw_channel_id=$2 AND owner_instance_id=$3 AND generation=$4 AND status='active'
                      AND (NOT $6 OR project_run_id IS NOT NULL)
                      AND (COALESCE(project_run_id,project_handoff_id) IS NULL OR raw_channel_id=$5 AND routing_cleanup IS NULL) FOR SHARE)")
                    .bind(id.provider()).bind(id.raw_channel_id()).bind(&origin.executor).bind(origin.generation)
                    .bind(&origin.channel).bind(origin.project).fetch_one(&mut *tx).await?;
                if !owns {
                    return Err(AcquireError::Withheld("output owner revoked"));
                }
            }
            (None, None) => {
                let managed: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM intake_outbox WHERE provider=$1 AND channel_id=$2 AND routing_receipt_id IS NOT NULL)
                    OR EXISTS(SELECT 1 FROM intake_session_owners WHERE provider=$1 AND raw_channel_id=$2 AND COALESCE(project_run_id,project_handoff_id) IS NOT NULL AND status='active')")
                    .bind(id.provider()).bind(id.raw_channel_id()).fetch_one(&mut *tx).await?;
                if managed || self.execution.is_some() {
                    return Err(AcquireError::Withheld(MISSING_STAMP));
                }
            }
        }
        Ok(EffectGuard(Some(tx)))
    }
}

impl Artifact {
    pub fn provider(&self) -> &str {
        &self.origin.provider
    }
}

impl EffectGuard {
    pub async fn run<T>(self, request: impl Future<Output = T>) -> Result<T, String> {
        if self.0.is_none() {
            return Ok(request.await);
        }
        tokio::time::timeout(std::time::Duration::from_secs(60), request)
            .await
            .map_err(|e| e.to_string())
    }
}

pub async fn acquire(
    scope: Option<&Scope>,
    channel: &str,
    payload: &str,
    artifact: Option<&Artifact>,
) -> Result<EffectGuard, AcquireError> {
    match scope {
        Some(scope) => scope.acquire(channel, payload, artifact).await,
        None if artifact.is_some() => Err(AcquireError::Database(sqlx::Error::PoolClosed)),
        None => Ok(EffectGuard(None)),
    }
}

pub async fn source_origin(
    pool: Option<&PgPool>,
    provider: &str,
    channel: &str,
    message: &str,
    delivery: Option<i64>,
) -> Result<Option<Origin>, String> {
    let Some(pool) = pool else {
        return if delivery.is_some() {
            Err("original output PG unavailable".into())
        } else {
            Ok(None)
        };
    };
    let rows: Vec<Origin> = sqlx::query_as(
        "SELECT d.id AS delivery,d.provider,d.channel_id AS channel,d.owner_instance_id AS executor,d.owner_generation AS generation,r.id AS receipt,r.replay_episode_nonce AS nonce,r.replay_owner_incarnation AS incarnation,r.replay_preserved #> '{projection,binding}' AS binding FROM intake_outbox d JOIN intake_outbox r ON r.id=d.routing_receipt_id WHERE d.provider=$1 AND d.channel_id=$2 AND (($3::bigint IS NOT NULL AND d.id=$3) OR ($3 IS NULL AND (d.user_msg_id=$4 OR $4=ANY(r.replay_source_message_ids)))) AND (r.replay_disposition IN ('started_unclassified','classified_normal','withheld') OR r.replay_disposition='registered_not_started' AND r.replay_preserved #> '{projection,binding}' IS NOT NULL)")
        .bind(provider).bind(channel).bind(delivery).bind(message).fetch_all(pool).await.map_err(|e|e.to_string())?;
    if rows.len() > 1 {
        return Err("ambiguous original output admission".into());
    }
    Ok(rows.into_iter().next())
}

#[cfg(any(test, feature = "test-support"))]
impl Origin {
    pub fn channel_for_test(&self) -> &str {
        &self.channel
    }

    pub fn receipt_for_test(&self) -> i64 {
        self.receipt
    }
}

#[cfg(any(test, feature = "test-support"))]
#[path = "output_fixture_tests.rs"]
pub mod tests;
