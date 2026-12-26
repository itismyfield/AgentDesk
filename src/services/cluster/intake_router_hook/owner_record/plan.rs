use super::{OwnerIdentity, custody, fallback::Target, snapshot};
use crate::db::channel_custody_lock;
use crate::db::dispatched_sessions::hosted_execution::{
    HostedCasOutcome, HostedObservation, HostedRecord, external,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::{PgPool, Postgres, Transaction};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Plan {
    pub version: u8,
    pub home: String,
    pub target: String,
    pub home_proof: Value,
    pub expected: Option<(String, i64, String)>,
}

fn context_from_proof(proof: &Value, policy: &str, pair: [String; 2]) -> snapshot::Context {
    snapshot::Context {
        fixed: proof["o_home"].is_string(),
        policy_channel: policy.into(),
        pair,
        gateway: Some(
            crate::services::cluster::node_registry::resolve_self_instance_id_without_config(),
        ),
        auth_profile: proof["auth_profile"].as_str().map(str::to_owned),
        lease_seconds: i64::try_from(super::super::worker_heartbeat_lease_secs())
            .unwrap_or(i64::MAX),
    }
}

impl Plan {
    pub(super) async fn proof_holds_on_tx(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        id: &OwnerIdentity,
    ) -> Result<bool, sqlx::Error> {
        let proof = &self.home_proof;
        let Some(policy) = proof["policy_channel"].as_str() else {
            return Ok(false);
        };
        let Some(target) = proof["o_home"].as_str() else {
            let home = snapshot::home_rows(tx, id, policy).await?;
            return Ok(["raw", "parent", "agents"]
                .iter()
                .all(|part| home[*part] == proof[*part]));
        };
        let context = context_from_proof(proof, policy, [target.into(), target.into()]);
        let fresh = snapshot::read_on_tx(tx, id, &context).await?;
        Ok(fresh.proof == *proof && fresh.availability[0].is_available())
    }
}

fn owner(snapshot: &snapshot::Shared) -> Option<(String, i64, String)> {
    snapshot
        .owner
        .as_ref()
        .map(|o| (o.owner_instance_id.clone(), o.generation, o.status.clone()))
}

pub(crate) fn build(observation: &snapshot::Shared) -> Result<Option<Plan>, sqlx::Error> {
    let Target::Selected(target) = observation.target() else {
        return Ok(None);
    };
    Ok(Some(Plan {
        version: 1,
        home: observation
            .home
            .clone()
            .ok_or_else(|| sqlx::Error::Protocol("plan has no home".into()))?,
        target: target.into(),
        home_proof: observation.proof.clone(),
        expected: owner(observation),
    }))
}

pub async fn save_on_tx(
    tx: &mut Transaction<'_, Postgres>,
    id: &OwnerIdentity,
    delivery: i64,
    observation: &snapshot::Shared,
) -> Result<Option<Plan>, sqlx::Error> {
    channel_custody_lock::lock(tx, id).await?;
    let Some(plan) = build(observation)? else {
        return Ok(None);
    };
    let target = plan.target.as_str();
    let fresh = snapshot::read_on_tx(tx, id, &observation.context).await?;
    let proof_matches = fresh.proof == observation.proof;
    if !proof_matches
        || owner(&fresh) != owner(observation)
        || fresh.target() != Target::Selected(target)
    {
        return Ok(None);
    }
    let changed = sqlx::query("UPDATE intake_outbox d SET routing_plan=$4,target_instance_id=$5 WHERE d.id=$1 AND d.provider=$2 AND d.channel_id=$3 AND d.routing_state='held' AND d.status='unknown' AND d.claim_owner IS NULL AND d.routing_home_revision=$6 AND d.routing_wait_owner_generation IS NOT DISTINCT FROM $7::BIGINT AND EXISTS(SELECT 1 FROM intake_outbox r WHERE r.id=d.routing_receipt_id AND r.replay_disposition='registered_not_started')")
        .bind(delivery).bind(id.provider()).bind(id.raw_channel_id()).bind(sqlx::types::Json(&plan))
        .bind(target).bind(observation.raw_revision).bind(observation.owner.as_ref().map(|o|o.generation))
        .execute(&mut **tx).await?.rows_affected();
    Ok((changed == 1).then_some(plan))
}

pub(crate) async fn read_on_tx(
    tx: &mut Transaction<'_, Postgres>,
    id: &OwnerIdentity,
    delivery: i64,
) -> Result<Option<Plan>, sqlx::Error> {
    let stored: Option<Option<Value>> = sqlx::query_scalar(
        "SELECT routing_plan FROM intake_outbox WHERE id=$1 AND provider=$2 AND channel_id=$3",
    )
    .bind(delivery)
    .bind(id.provider())
    .bind(id.raw_channel_id())
    .fetch_optional(&mut **tx)
    .await?;
    stored
        .flatten()
        .map(|value| {
            let plan: Plan =
                serde_json::from_value(value).map_err(|e| sqlx::Error::Protocol(e.to_string()))?;
            if plan.version != 1 || plan.home.is_empty() || plan.target.is_empty() {
                return Err(sqlx::Error::Protocol("unknown routing plan".into()));
            }
            Ok(plan)
        })
        .transpose()
}

#[cfg(any(test, feature = "test-support"))]
pub static AFTER_REFRESH: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

pub(crate) async fn channel_proof(
    pool: &sqlx::PgPool,
    id: &OwnerIdentity,
) -> Result<Option<Value>, sqlx::Error> {
    sqlx::query_scalar("SELECT routing_plan->'home_proof' FROM intake_outbox WHERE provider=$1 AND channel_id=$2 AND routing_receipt_id IS NOT NULL AND routing_plan IS NOT NULL ORDER BY id DESC LIMIT 1")
        .bind(id.provider()).bind(id.raw_channel_id()).fetch_optional(pool).await
}

pub(crate) async fn replan_held(
    pool: &sqlx::PgPool,
    id: &OwnerIdentity,
    context: &snapshot::Context,
) -> Result<Option<(i64, Plan)>, sqlx::Error> {
    let mut tx = pool.begin().await?;
    let fresh = snapshot::read_on_tx(&mut tx, id, context).await?;
    let Some(observed) = build(&fresh)? else {
        return Ok(None);
    };
    let held: Vec<(i64, i64, Option<i64>)> = sqlx::query_as("SELECT d.id,d.routing_home_revision,d.routing_wait_owner_generation FROM intake_outbox d JOIN intake_outbox r ON r.id=d.routing_receipt_id WHERE d.provider=$1 AND d.channel_id=$2 AND d.routing_state='held' AND d.status='unknown' AND d.claim_owner IS NULL AND r.replay_disposition='registered_not_started' ORDER BY d.id")
        .bind(id.provider()).bind(id.raw_channel_id()).fetch_all(&mut *tx).await?;
    let expected = fresh
        .owner
        .as_ref()
        .map(|o| (o.owner_instance_id.as_str(), o.generation));
    let mut head = None;
    for (index, (delivery, revision, wait)) in held.into_iter().enumerate() {
        let stale = revision != fresh.raw_revision || wait != expected.map(|(_, g)| g);
        if stale {
            custody::refresh_stage_on_tx(
                &mut tx,
                delivery,
                &observed.target,
                fresh.raw_revision,
                expected,
                0,
            )
            .await?;
            #[cfg(any(test, feature = "test-support"))]
            let hook = AFTER_REFRESH
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .take();
            #[cfg(any(test, feature = "test-support"))]
            if let Some(sql) = hook {
                sqlx::query(sqlx::AssertSqlSafe(sql)).execute(pool).await?;
            }
        }
        let Some(saved) = save_on_tx(&mut tx, id, delivery, &fresh).await? else {
            return Ok(None);
        };
        if index == 0 {
            head = Some((delivery, saved));
        }
    }
    tx.commit().await?;
    Ok(head)
}

const RELEASED: &str = "보류 중이던 입력을 home 설정이 바뀐 뒤 다시 배정하지 못해 처리하지 않았습니다. 필요하면 다시 보내 주세요.";

pub(crate) async fn replan_stale(
    pool: &sqlx::PgPool,
    id: &OwnerIdentity,
    proof: &Value,
) -> Result<Option<(i64, Plan)>, sqlx::Error> {
    let policy = proof["policy_channel"]
        .as_str()
        .unwrap_or(id.raw_channel_id());
    let fixed = proof["o_home"].as_str();
    let pair = if let Some(home) = fixed {
        [home.into(), home.into()]
    } else {
        let (fallback, _) = crate::services::cluster::input_fallback_config::current();
        let Some(pair) = fallback.pair_for(id.raw_channel_id(), policy).cloned() else {
            let mut tx = pool.begin().await?;
            channel_custody_lock::lock(&mut tx, id).await?;
            release_held_on_tx(&mut tx, id, RELEASED).await?;
            tx.commit().await?;
            return Ok(None);
        };
        pair
    };
    let context = context_from_proof(proof, policy, pair);
    replan_held(pool, id, &context).await
}

async fn settle_held_on_tx(
    tx: &mut Transaction<'_, Postgres>,
    id: &OwnerIdentity,
) -> Result<Vec<i64>, sqlx::Error> {
    let held: Vec<(i64, i64)> = sqlx::query_as("SELECT d.id,d.routing_receipt_id FROM intake_outbox d JOIN intake_outbox r ON r.id=d.routing_receipt_id WHERE d.provider=$1 AND d.channel_id=$2 AND d.routing_state='held' AND r.replay_disposition='registered_not_started' ORDER BY d.id FOR UPDATE OF d")
        .bind(id.provider()).bind(id.raw_channel_id()).fetch_all(&mut **tx).await?;
    let mut settled = Vec::with_capacity(held.len());
    for (delivery, receipt) in held {
        crate::db::replay_disposition::write::withhold_owner_loss_on_tx(tx, receipt).await?;
        sqlx::query("UPDATE intake_outbox SET routing_state='superseded' WHERE id=$1")
            .bind(delivery)
            .execute(&mut **tx)
            .await?;
        settled.push(delivery);
    }
    Ok(settled)
}

pub(crate) async fn release_held_on_tx(
    tx: &mut Transaction<'_, Postgres>,
    id: &OwnerIdentity,
    notice: &str,
) -> Result<(), sqlx::Error> {
    let target = format!("channel:{}", id.raw_channel_id());
    for delivery in settle_held_on_tx(tx, id).await? {
        let session = format!("routing-held:{delivery}");
        crate::services::message_outbox::enqueue_outbox_pg_returning_id_with_persistent_dedupe_on_tx(
            tx,
            crate::services::message_outbox::OutboxMessage {
                target: &target,
                content: notice,
                bot: super::event::BOT,
                source: "lifecycle_notifier",
                reason_code: Some("routing.held_released"),
                session_key: Some(&session),
            },
        )
        .await
        .map_err(|error| sqlx::Error::Protocol(format!("{error:?}")))?;
    }
    Ok(())
}

pub async fn retire_external(
    pool: &PgPool,
    observed: &HostedObservation,
    nonce: &str,
    notice: &str,
) -> Result<bool, String> {
    let HostedRecord::Known(record) = &observed.record else {
        return Err("external record is unreadable".into());
    };
    let thread = OwnerIdentity::new(&record.owner.provider, &record.owner.channel_id);
    let failed = |error: sqlx::Error| error.to_string();
    let mut tx = pool.begin().await.map_err(failed)?;
    match external::retire_external_on_tx(&mut tx, observed, nonce).await {
        Ok(HostedCasOutcome::Written) => {}
        Ok(HostedCasOutcome::Stale) => return Ok(false),
        Err(error) => return Err(format!("{error:?}")),
    }
    notify_release(tx, thread, notice, nonce).await
}

pub async fn release_thread(
    pool: &PgPool,
    thread: OwnerIdentity,
    notice: &str,
) -> Result<bool, String> {
    use crate::services::discord::runtime_store::channel_prefs::MOVE;
    let id = thread.raw_channel_id();
    let change = async {
        let mut tx = pool.begin().await?;
        channel_custody_lock::lock(&mut tx, &thread).await?;
        external::lock_thread_claim(&mut tx, id).await?;
        let released=sqlx::query("UPDATE external_threads SET bind_state='released' WHERE thread_id=$1 AND release_requested AND bind_state IN ('registered','managed')")
            .bind(id).execute(&mut *tx).await?;
        if released.rows_affected() != 1 {
            return Ok::<_, sqlx::Error>(None);
        }
        sqlx::query("UPDATE sessions SET hosted_execution=NULL, claude_session_id=NULL, raw_provider_session_id=NULL, status='disconnected'
            WHERE channel_id=$1 AND provider=$2").bind(id).bind(thread.provider()).execute(&mut *tx).await?;
        sqlx::query(
            "UPDATE intake_session_owners SET status='released',updated_at=NOW()
            WHERE raw_channel_id=$1 AND provider=$2 AND status='active'",
        )
        .bind(id)
        .bind(thread.provider())
        .execute(&mut *tx)
        .await?;
        sqlx::query("DELETE FROM kv_meta WHERE key=$1")
            .bind(format!("{MOVE}{id}"))
            .execute(&mut *tx)
            .await?;
        external::cancel_open(&mut tx, &thread).await?;
        Ok(Some(tx))
    };
    let Some(tx) = change.await.map_err(|e| e.to_string())? else {
        return Ok(false);
    };
    let key = format!("bind-{id}");
    notify_release(tx, thread, notice, &key).await
}

async fn notify_release(
    mut tx: Transaction<'_, Postgres>,
    thread: OwnerIdentity,
    notice: &str,
    nonce: &str,
) -> Result<bool, String> {
    let failed = |error: sqlx::Error| error.to_string();
    settle_held_on_tx(&mut tx, &thread).await.map_err(failed)?;
    crate::services::message_outbox::enqueue_outbox_pg_returning_id_with_persistent_dedupe_on_tx(
        &mut tx,
        crate::services::message_outbox::OutboxMessage {
            target: &format!("channel:{}", thread.raw_channel_id()),
            content: notice,
            bot: super::event::BOT,
            source: "lifecycle_notifier",
            reason_code: Some("external.unbound"),
            session_key: Some(&format!("external-unbound:{nonce}")),
        },
    )
    .await
    .map_err(|error| format!("{error:?}"))?;
    tx.commit().await.map_err(failed)?;
    Ok(true)
}
