use super::{OwnerIdentity, custody, fallback::Target, snapshot};
use crate::db::channel_custody_lock;
use crate::db::dispatched_sessions::hosted_execution::external;
use crate::services::cluster::intake_router_hook::model::IntakeBlockedReason;
use crate::services::message_outbox::{
    OutboxMessage, enqueue_outbox_pg_returning_id_with_persistent_dedupe_on_tx,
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
        site_home: proof["site_home"].as_str().map(str::to_owned),
        default_fallback: proof["default_fallback"].as_str().map(str::to_owned),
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
        expected: observation
            .owner
            .as_ref()
            .map(|o| (o.owner_instance_id.clone(), o.generation, o.status.clone())),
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
    if fresh.proof != observation.proof
        || fresh.owner != observation.owner
        || fresh.target() != Target::Selected(target)
    {
        return Ok(None);
    }
    let changed = sqlx::query("UPDATE intake_outbox d SET routing_plan=$4,target_instance_id=$5,
            execution_requirements=COALESCE((SELECT a->'requirements' FROM jsonb_array_elements($4::jsonb#>'{home_proof,agents}') a WHERE a->>'id'=d.agent_id),'{}'::jsonb)
        WHERE d.id=$1 AND d.provider=$2 AND d.channel_id=$3 AND d.routing_state='held' AND d.status='unknown' AND d.claim_owner IS NULL AND d.routing_home_revision=$6 AND d.routing_wait_owner_generation IS NOT DISTINCT FROM $7::BIGINT AND EXISTS(SELECT 1 FROM intake_outbox r WHERE r.id=d.routing_receipt_id AND r.replay_disposition='registered_not_started')")
        .bind(delivery).bind(id.provider()).bind(id.raw_channel_id()).bind(sqlx::types::Json(&plan))
        .bind(target).bind(observation.raw_revision).bind(observation.owner.as_ref().map(|o|o.generation))
        .execute(&mut **tx).await?.rows_affected();
    if changed != 1 {
        return Ok(None);
    }
    notify_bound_input(tx, id.raw_channel_id(), delivery, &fresh).await?;
    Ok(Some(plan))
}

async fn notify_bound_input(
    tx: &mut Transaction<'_, Postgres>,
    thread: &str,
    delivery: i64,
    observed: &snapshot::Shared,
) -> sqlx::Result<()> {
    let context = &observed.context;
    let target = &context.pair[0];
    if !context.fixed {
        return Ok(());
    }
    if !observed.availability[0].is_available() {
        return notify(
            tx,
            &format!("channel:{thread}"),
            if observed.refusal == Some(IntakeBlockedReason::StreamRequired) {
                "담당 컴퓨터에서 이 채널을 화면 방식으로 열 수 없어 글을 보관했어요. 준비되면 순서대로 전달해요."
            } else {
                "담당 컴퓨터에서 이 AI를 실행할 준비가 되지 않아 글을 보관했어요. 준비되면 순서대로 전달해요."
            },
            "external.unavailable",
            &format!("external-input:{delivery}"),
        )
        .await
        .map_err(sqlx::Error::Protocol);
    }
    if context.policy_channel == thread
        || context.gateway.as_ref() == Some(target)
        || !observed
            .owner
            .as_ref()
            .is_some_and(|o| o.status == "active" && o.owner_instance_id == *target)
    {
        return Ok(());
    }
    let registered: Option<bool> = sqlx::query_scalar(
        "SELECT bind_state='registered' FROM external_threads WHERE thread_id=$1
         AND bind_state IN ('registered','managed') AND NOT release_requested",
    )
    .bind(thread)
    .fetch_optional(&mut **tx)
    .await?;
    if registered != Some(true) {
        return Ok(());
    }
    notify(
        tx,
        &format!("channel:{thread}"),
        "글을 보관했어요. 원래 창이 열려 있으면 닫아 주세요. 준비되면 순서대로 전달해요.",
        "external.waiting",
        &format!("external-wait:bind-{thread}"),
    )
    .await
    .map_err(sqlx::Error::Protocol)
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

pub async fn move_unstarted_on_tx(
    tx: &mut Transaction<'_, Postgres>,
    id: &OwnerIdentity,
    policy: &str,
    target: &str,
    old: &str,
    generation: Option<i64>,
    deliveries: &[i64],
) -> Result<(), sqlx::Error> {
    let moved: Vec<(i64, Option<Value>)> = sqlx::query_as(
        "UPDATE intake_outbox d SET routing_state='held',status='unknown',claimed_at=NULL,claim_owner=NULL,
           accepted_at=NULL,spawned_at=NULL,completed_at=NULL,owner_instance_id=NULL,owner_generation=NULL
         FROM intake_outbox r WHERE d.provider=$1 AND d.channel_id=$2 AND r.id=d.routing_receipt_id
           AND r.replay_disposition='registered_not_started' AND (d.routing_state='held'
           OR d.routing_state='admitted' AND (d.status IN ('pending','claimed','accepted','spawned')
           OR d.status='done' AND d.id=ANY($5) AND d.target_instance_id=$3 AND d.owner_instance_id=$3 AND d.owner_generation=$4
           AND r.provider=d.provider AND r.channel_id=d.channel_id))
         RETURNING d.id,d.routing_plan->'home_proof'")
        .bind(id.provider()).bind(id.raw_channel_id()).bind(old).bind(generation).bind(deliveries).fetch_all(&mut **tx).await?;
    if moved
        .iter()
        .filter(|(id, _)| deliveries.contains(id))
        .count()
        != deliveries.len()
    {
        return Err(sqlx::Error::Protocol(
            "waiting input changed during move".into(),
        ));
    }
    for (delivery, proof) in moved {
        let mut context = context_from_proof(
            &proof.unwrap_or_default(),
            policy,
            [target.into(), target.into()],
        );
        context.fixed = true;
        context.default_fallback = None;
        let fresh = snapshot::read_on_tx(tx, id, &context).await?;
        let owner = fresh.owner.as_ref().map(|o| (target, o.generation));
        if !custody::refresh_stage_on_tx(tx, delivery, target, fresh.raw_revision, owner, 0).await?
            || save_on_tx(tx, id, delivery, &fresh).await?.is_none()
        {
            return Err(sqlx::Error::Protocol("input changed during move".into()));
        }
    }
    Ok(())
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

const RELEASED: &str =
    "기본 컴퓨터가 바뀌어 보관한 글을 처리하지 못했어요. 필요하면 다시 보내 주세요.";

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
            let target = format!("channel:{}", id.raw_channel_id());
            for delivery in settle_held_on_tx(&mut tx, id).await? {
                notify(
                    &mut tx,
                    &target,
                    RELEASED,
                    "routing.held_released",
                    &format!("routing-held:{delivery}"),
                )
                .await
                .map_err(sqlx::Error::Protocol)?;
            }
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
    let held: Vec<(i64, i64)> = sqlx::query_as("SELECT d.id,d.routing_receipt_id FROM intake_outbox r JOIN intake_outbox d ON r.id=d.routing_receipt_id WHERE d.provider=$1 AND d.channel_id=$2 AND d.routing_state='held' AND r.replay_disposition='registered_not_started' ORDER BY d.id FOR UPDATE OF r, d")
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

pub async fn release_thread(
    pool: &PgPool,
    thread: OwnerIdentity,
    notice: &str,
) -> Result<bool, String> {
    let id = thread.raw_channel_id();
    let Some(mut tx) = external::begin_release(pool, &thread)
        .await
        .map_err(|e| e.to_string())?
    else {
        return Ok(false);
    };
    crate::db::postgres::shared_config::delete_settings(
        &mut *tx,
        &["channel_pref:terminal_move", "agy_window"],
        id,
    )
    .await?;
    let failed = |error: sqlx::Error| error.to_string();
    settle_held_on_tx(&mut tx, &thread).await.map_err(failed)?;
    notify(
        &mut tx,
        &format!("channel:{id}"),
        notice,
        "external.unbound",
        &format!("external-unbound:bind-{id}"),
    )
    .await?;
    tx.commit().await.map_err(failed)?;
    Ok(true)
}

async fn notify(
    tx: &mut Transaction<'_, Postgres>,
    target: &str,
    content: &str,
    reason: &str,
    session: &str,
) -> Result<(), String> {
    enqueue_outbox_pg_returning_id_with_persistent_dedupe_on_tx(
        tx,
        OutboxMessage {
            target,
            content,
            bot: crate::domain::bot_role::UtilityBotRole::Notify.alias(),
            source: "lifecycle_notifier",
            reason_code: Some(reason),
            session_key: Some(session),
        },
    )
    .await
    .map_err(|error| format!("{error:?}"))?;
    Ok(())
}
