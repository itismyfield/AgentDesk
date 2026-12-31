use anyhow::Result;
use serde_json::Value;
use sqlx::{PgConnection, PgPool, Postgres, Row, Transaction};

use super::channel_common::{
    AgentChannelBindings, channel_clear_floor, channel_owner_rows, channel_provider,
    channel_snapshot, open_channel_session,
};
use crate::db::postgres::shared_config::Setting;
use crate::domain::provider::ProviderKind;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChannelAssignment {
    pub provider: ProviderKind,
    pub model: String,
    pub effort: String,
    pub reason: String,
}

impl ChannelAssignment {
    fn from_state(state: &Value) -> Result<Option<Self>> {
        let saved = &state["auto_assignment"];
        if saved.is_null() {
            return Ok(None);
        }
        let provider = channel_provider(saved, "provider")
            .ok_or_else(|| anyhow::anyhow!("invalid automatic channel provider"))?;
        let string = |key: &str| {
            saved[key]
                .as_str()
                .map(str::to_owned)
                .ok_or_else(|| anyhow::anyhow!("invalid automatic channel assignment"))
        };
        anyhow::ensure!(
            state["provider"] == provider.as_str(),
            "automatic assignment and channel provider differ"
        );
        Ok(Some(Self {
            provider,
            model: string("model")?,
            effort: string("effort")?,
            reason: string("reason")?,
        }))
    }

    fn json(&self) -> Value {
        serde_json::json!({
            "provider": self.provider.as_str(),
            "model": self.model,
            "effort": self.effort,
            "reason": self.reason
        })
    }
}

pub enum AutoClaim {
    Manual,
    Assigned(ChannelAssignment),
    Pending,
    Stale,
    Claimed {
        claim: uuid::Uuid,
        provider: ProviderKind,
        fixed: bool,
        agent_id: String,
        clear_generation: i64,
    },
    Expired {
        claim: uuid::Uuid,
        provider: ProviderKind,
        fixed: bool,
        agent_id: String,
        clear_generation: i64,
    },
}

pub enum AutoRecovery {
    Current,
    Assigned(ChannelAssignment),
    Stale,
    Retry,
}

fn auto_mode<'a>(state: &'a Value, parent: &'a Value) -> &'a Value {
    if state["auto_mode"].is_boolean() {
        state
    } else {
        parent
    }
}

pub(crate) fn clear_auto_assignment(state: &mut Value) -> bool {
    let Some(fields) = state.as_object_mut() else {
        return false;
    };
    let assignment = fields
        .remove("auto_assignment")
        .is_some_and(|value| !value.is_null());
    let claim = fields
        .remove("auto_claim")
        .is_some_and(|value| !value.is_null());
    assignment || claim
}

pub(super) fn manual_channel_mode(state: &mut Value) -> bool {
    let changed = state["auto_mode"] != false;
    if changed {
        state["auto_mode"] = false.into();
        state["auto_mode_revision"] = uuid::Uuid::new_v4().to_string().into();
    }
    clear_auto_assignment(state) || changed
}

async fn locked_auto_channel(
    tx: &mut Transaction<'_, Postgres>,
    id: u64,
    parent: u64,
) -> Result<(Value, Value)> {
    let parent_state = if id != parent {
        let raw = Setting("channel_ai", &parent.to_string())
            .lock_preference(&mut **tx)
            .await?;
        serde_json::from_str(raw.as_deref().unwrap_or("{}"))?
    } else {
        Value::Null
    };
    let raw = Setting("channel_ai", &id.to_string())
        .lock_preference(&mut **tx)
        .await?;
    Ok((
        serde_json::from_str(raw.as_deref().unwrap_or("{}"))?,
        parent_state,
    ))
}

async fn store_auto_channel(
    tx: &mut Transaction<'_, Postgres>,
    id: u64,
    state: &Value,
) -> Result<()> {
    Setting("channel_ai", &id.to_string())
        .put(&mut **tx, &state.to_string(), true)
        .await?;
    wake_auto_channel(&mut **tx, id).await?;
    Ok(())
}

pub const AUTO_CHANNEL_WAKE: &str = "channel-auto";

pub(crate) async fn wake_auto_channel(db: impl sqlx::PgExecutor<'_>, id: u64) -> sqlx::Result<()> {
    sqlx::query(
        "SELECT pg_notify('adk_cluster_intake', json_build_array($1::text, $2::text)::text)",
    )
    .bind(AUTO_CHANNEL_WAKE)
    .bind(id.to_string())
    .execute(db)
    .await
    .map(drop)
}

pub async fn auto_channel_status(
    pool: &PgPool,
    id: u64,
    parent: u64,
) -> Result<(bool, Option<ChannelAssignment>)> {
    let mut tx = pool.begin().await?;
    let (state, parent_state) = locked_auto_channel(&mut tx, id, parent).await?;
    tx.commit().await?;
    Ok((
        auto_mode(&state, &parent_state)["auto_mode"] == true,
        ChannelAssignment::from_state(&state)?,
    ))
}

pub async fn auto_channel_mode(pool: &PgPool, id: u64, parent: u64) -> Result<bool> {
    Ok(auto_channel_status(pool, id, parent).await?.0)
}

pub async fn auto_channel_assignment(pool: &PgPool, id: u64) -> Result<Option<ChannelAssignment>> {
    ChannelAssignment::from_state(&channel_snapshot(pool, id).await?)
}

pub async fn set_auto_channel_mode(
    pool: &PgPool,
    id: u64,
    parent: u64,
    enabled: bool,
) -> Result<bool> {
    let mut tx = pool.begin().await?;
    let (mut state, parent_state) = locked_auto_channel(&mut tx, id, parent).await?;
    let was_auto = auto_mode(&state, &parent_state)["auto_mode"] == true;
    let assigned = !state["auto_assignment"].is_null();
    if enabled {
        anyhow::ensure!(
            sole_auto_owner(&mut tx, parent).await?.is_some(),
            "채널 담당을 확인하지 못했어요."
        );
        anyhow::ensure!(
            !crate::db::dispatched_sessions::hosted_execution::external::thread_is_external_pg(
                &mut *tx,
                &id.to_string()
            )
            .await?,
            "외부 연결을 해제한 뒤 자동 배정을 켤 수 있어요."
        );
        if state["auto_mode"] != true {
            state["auto_mode"] = true.into();
            state["auto_mode_revision"] = uuid::Uuid::new_v4().to_string().into();
        }
    } else {
        manual_channel_mode(&mut state);
    }
    store_auto_channel(&mut tx, id, &state).await?;
    tx.commit().await?;
    Ok(if enabled {
        !was_auto
    } else {
        was_auto || assigned
    })
}

async fn auto_channel_started(db: &mut PgConnection, id: u64, state: &Value) -> Result<bool> {
    if !state["previous"].is_null()
        || crate::db::dispatched_sessions::hosted_execution::external::thread_is_external_pg(
            &mut *db,
            &id.to_string(),
        )
        .await?
    {
        return Ok(true);
    }
    if open_channel_session(&mut *db, id, None).await? {
        return Ok(true);
    }
    let floor = channel_clear_floor(&mut *db, id, state).await?;
    Ok(sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM intake_outbox i
              LEFT JOIN intake_outbox r ON r.id=i.routing_receipt_id
              LEFT JOIN channel_session_clear_boundaries b ON b.channel_id=i.channel_id
              WHERE i.channel_id=$1
                AND (i.status IN ('pending','claimed','accepted','spawned','dispatched') OR i.routing_state='held')
                AND i.routing_state IS DISTINCT FROM 'superseded'
                AND COALESCE(r.replay_disposition,i.replay_disposition,'registered_not_started')
                    IN ('registered_not_started','started_unclassified')
                AND CASE WHEN COALESCE(r.replay_request_key,i.replay_request_key) LIKE 'discord:%'
                               AND COALESCE(r.user_msg_id,i.user_msg_id) ~ '^[0-9]{1,20}$'
                         THEN COALESCE(r.user_msg_id,i.user_msg_id)::numeric > ($2::text)::numeric
                         ELSE COALESCE(r.created_at,i.created_at) > COALESCE(b.cleared_at,TIMESTAMPTZ 'epoch')
                    END)",
    )
    .bind(id.to_string())
    .bind(floor.to_string())
    .fetch_one(db)
    .await?)
}

pub async fn auto_claim_active_on(
    db: impl sqlx::PgExecutor<'_>,
    state: &Value,
) -> sqlx::Result<bool> {
    let Some(until) = state["auto_claim"]["expires_ms"]
        .as_i64()
        .filter(|until| *until > 0)
    else {
        return Ok(false);
    };
    sqlx::query_scalar("SELECT $1::bigint > (EXTRACT(EPOCH FROM clock_timestamp()) * 1000)::bigint")
        .bind(until)
        .fetch_one(db)
        .await
}

async fn auto_claim_clock(db: &mut PgConnection) -> Result<i64> {
    Ok(
        sqlx::query_scalar("SELECT (EXTRACT(EPOCH FROM clock_timestamp()) * 1000)::bigint")
            .fetch_one(db)
            .await?,
    )
}

fn current_auto_provider(
    state: &Value,
    parent: &Value,
    owner: &AgentChannelBindings,
    parent_id: u64,
    initial: &ProviderKind,
    fixed: bool,
) -> ProviderKind {
    if fixed {
        let key = parent_id.to_string();
        owner
            .provider_for_channel(|channel| channel == key)
            .unwrap_or_else(|| initial.clone())
    } else {
        channel_provider(state, "provider")
            .or_else(|| channel_provider(parent, "provider"))
            .unwrap_or_else(|| initial.clone())
    }
}

async fn auto_clear_generation(db: &mut PgConnection, id: u64) -> Result<i64> {
    Ok(sqlx::query_scalar(
        "SELECT COALESCE((SELECT clear_generation FROM channel_session_clear_boundaries WHERE channel_id=$1),0)",
    )
    .bind(id.to_string())
    .fetch_one(db)
    .await?)
}

const AUTO_CLAIM_LEASE_MS: i64 = 4500;

pub async fn claim_auto_channel(
    pool: &PgPool,
    id: u64,
    parent: u64,
    initial: &ProviderKind,
    message_id: Option<u64>,
) -> Result<AutoClaim> {
    let mut tx = pool.begin().await?;
    let (mut state, parent_state) = locked_auto_channel(&mut tx, id, parent).await?;
    if let Some(message) = message_id
        && message <= channel_clear_floor(&mut *tx, id, &state).await?
    {
        return Ok(AutoClaim::Stale);
    }
    if let Some(assignment) = ChannelAssignment::from_state(&state)? {
        return Ok(AutoClaim::Assigned(assignment));
    }
    let mode = auto_mode(&state, &parent_state);
    if mode["auto_mode"] != true || auto_channel_started(&mut tx, id, &state).await? {
        if !state["auto_claim"].is_null() {
            state["auto_claim"] = Value::Null;
            store_auto_channel(&mut tx, id, &state).await?;
            tx.commit().await?;
        }
        return Ok(AutoClaim::Manual);
    }
    let mode_revision = mode["auto_mode_revision"].clone();
    let Some((owner_id, owner)) = sole_auto_owner(&mut tx, parent).await? else {
        return Ok(AutoClaim::Manual);
    };
    let fixed = owner.sole_channel().is_none();
    let provider = current_auto_provider(&state, &parent_state, &owner, parent, initial, fixed);
    let now = auto_claim_clock(&mut tx).await?;
    let prior = &state["auto_claim"];
    let expired = !prior.is_null();
    if expired
        && prior["expires_ms"]
            .as_i64()
            .is_some_and(|until| now < until)
        && prior["mode_revision"] == mode_revision
        && prior["owner"] == owner_id
    {
        return Ok(AutoClaim::Pending);
    }
    let claim = uuid::Uuid::new_v4();
    let clear_generation = auto_clear_generation(&mut tx, id).await?;
    state["provider"] = provider.as_str().into();
    if id != parent {
        state["parent"] = parent.into();
    }
    state["auto_claim"] = serde_json::json!({
        "id": claim.to_string(),
        "expires_ms": now + AUTO_CLAIM_LEASE_MS,
        "mode_revision": mode_revision,
        "owner": &owner_id,
        "provider": provider.as_str(),
        "fixed": fixed,
        "fallback_only": expired
    });
    store_auto_channel(&mut tx, id, &state).await?;
    tx.commit().await?;
    Ok(if expired {
        AutoClaim::Expired {
            claim,
            provider,
            fixed,
            agent_id: owner_id,
            clear_generation,
        }
    } else {
        AutoClaim::Claimed {
            claim,
            provider,
            fixed,
            agent_id: owner_id,
            clear_generation,
        }
    })
}

pub async fn finish_auto_channel(
    pool: &PgPool,
    id: u64,
    parent: u64,
    claim: uuid::Uuid,
    assignment: &ChannelAssignment,
) -> Result<bool> {
    let mut tx = pool.begin().await?;
    let (mut state, parent_state) = locked_auto_channel(&mut tx, id, parent).await?;
    let mode = auto_mode(&state, &parent_state);
    let saved = &state["auto_claim"];
    if saved["id"] != claim.to_string()
        || mode["auto_mode"] != true
        || saved["mode_revision"] != mode["auto_mode_revision"]
        || !state["auto_assignment"].is_null()
        || !assignment.provider.is_supported()
        || auto_channel_started(&mut tx, id, &state).await?
    {
        return Ok(false);
    }
    let Some((owner_id, owner)) = sole_auto_owner(&mut tx, parent).await? else {
        return Ok(false);
    };
    let Some(current) = channel_provider(&state, "provider") else {
        return Ok(false);
    };
    let fixed = owner.sole_channel().is_none();
    let now = auto_claim_clock(&mut tx).await?;
    if saved["provider"] != current.as_str()
        || saved["owner"] != owner_id
        || saved["fixed"] != fixed
        || (saved["fallback_only"] == true && assignment.provider != current)
        || (fixed
            && (assignment.provider != current
                || current_auto_provider(&state, &parent_state, &owner, parent, &current, fixed)
                    != current))
        || saved["expires_ms"]
            .as_i64()
            .is_none_or(|until| until <= now)
    {
        return Ok(false);
    }
    state["provider"] = assignment.provider.as_str().into();
    state["auto_assignment"] = assignment.json();
    state["auto_claim"] = Value::Null;
    store_auto_channel(&mut tx, id, &state).await?;
    tx.commit().await?;
    Ok(true)
}

pub async fn auto_channel_after_failed_finish(
    pool: &PgPool,
    id: u64,
    parent: u64,
    claim: uuid::Uuid,
    clear_generation: i64,
    agent_id: &str,
    message_id: Option<u64>,
) -> Result<AutoRecovery> {
    let mut tx = pool.begin().await?;
    let (mut state, parent_state) = locked_auto_channel(&mut tx, id, parent).await?;
    if clear_generation != auto_clear_generation(&mut tx, id).await?
        || (if let Some(message) = message_id {
            message <= channel_clear_floor(&mut *tx, id, &state).await?
        } else {
            false
        })
    {
        return Ok(AutoRecovery::Stale);
    }
    let Some((owner_id, owner)) = sole_auto_owner(&mut tx, parent).await? else {
        return Ok(AutoRecovery::Stale);
    };
    if owner_id != agent_id {
        return Ok(AutoRecovery::Stale);
    }
    if let Some(assignment) = ChannelAssignment::from_state(&state)? {
        return Ok(AutoRecovery::Assigned(assignment));
    }
    let mode = auto_mode(&state, &parent_state);
    let saved = &state["auto_claim"];
    let same_claim = saved["id"] == claim.to_string();
    let automatic = mode["auto_mode"] == true;
    if same_claim
        && automatic
        && (saved["mode_revision"] != mode["auto_mode_revision"]
            || saved["owner"] != owner_id
            || saved["fixed"] != owner.sole_channel().is_none()
            || saved["provider"] != state["provider"])
    {
        state["auto_claim"] = Value::Null;
        store_auto_channel(&mut tx, id, &state).await?;
        tx.commit().await?;
        return Ok(AutoRecovery::Stale);
    }
    if !automatic || auto_channel_started(&mut tx, id, &state).await? {
        if !state["auto_claim"].is_null() {
            state["auto_claim"] = Value::Null;
            store_auto_channel(&mut tx, id, &state).await?;
            tx.commit().await?;
        }
        return Ok(AutoRecovery::Current);
    }
    Ok(AutoRecovery::Retry)
}

pub async fn release_auto_channel_claim(
    pool: &PgPool,
    id: u64,
    parent: u64,
    claim: uuid::Uuid,
) -> Result<()> {
    let mut tx = pool.begin().await?;
    let (mut state, _) = locked_auto_channel(&mut tx, id, parent).await?;
    if state["auto_claim"]["id"] == claim.to_string() {
        state["auto_claim"]["expires_ms"] = 0.into();
        store_auto_channel(&mut tx, id, &state).await?;
    }
    tx.commit().await?;
    Ok(())
}

async fn sole_auto_owner(
    db: &mut PgConnection,
    parent: u64,
) -> Result<Option<(String, AgentChannelBindings)>> {
    let rows = channel_owner_rows(db, parent).await?;
    let [row] = rows.as_slice() else {
        return Ok(None);
    };
    Ok(Some((
        row.try_get("id")?,
        AgentChannelBindings::from_row(row)?,
    )))
}
