use anyhow::Result;
use serde_json::{Value, json};
use sqlx::{PgConnection, PgPool, Row};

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

#[derive(Debug, PartialEq, Eq)]
pub enum ConversationRoute {
    Current,
    Assigned(ChannelAssignment),
    Stale,
}

fn assignment(state: &Value) -> Result<Option<ChannelAssignment>> {
    let Some(reason) = state["auto_reason"].as_str() else {
        return Ok(None);
    };
    Ok(Some(ChannelAssignment {
        provider: channel_provider(state, "provider")
            .ok_or_else(|| anyhow::anyhow!("missing channel AI"))?,
        model: serde_json::from_value(state["model"].clone())?,
        effort: serde_json::from_value(state["effort"].clone())?,
        reason: reason.into(),
    }))
}

pub(crate) fn clear_auto_assignment(state: &mut Value) -> bool {
    if state["auto_claim"].is_null() && state["auto_reason"].is_null() {
        return false;
    }
    let pending = state["auto_claim"].take();
    if state["auto_reason"].take().is_null() {
        return !pending.is_null();
    }
    state["model"].take();
    state["effort"].take();
    true
}

pub(super) fn manual_channel_mode(state: &mut Value) -> bool {
    let changed = state["auto_mode"] != false;
    state["auto_mode"] = false.into();
    clear_auto_assignment(state) || changed
}

// A thread inherits the parent's mode, never the parent's running model.
// Enabling creates a new generation so an off/on change fences an older pick.
async fn locked(
    db: &mut PgConnection,
    id: u64,
    parent: u64,
) -> Result<(Value, Value, Option<ProviderKind>)> {
    async fn read(db: &mut PgConnection, id: u64) -> Result<Value> {
        let raw = Setting("channel_ai", &id.to_string())
            .lock_preference(db)
            .await?;
        Ok(serde_json::from_str(raw.as_deref().unwrap_or("{}"))?)
    }
    let inherited = if id == parent {
        Value::Null
    } else {
        read(db, parent).await?
    };
    let state = read(db, id).await?;
    let mode = if state["auto_mode"].is_null() {
        inherited["auto_mode"].clone()
    } else {
        state["auto_mode"].clone()
    };
    Ok((state, mode, channel_provider(&inherited, "provider")))
}

async fn store(db: &mut PgConnection, id: u64, state: Value) -> Result<()> {
    Setting("channel_ai", &id.to_string())
        .put(&mut *db, &state.to_string(), true)
        .await?;
    wake_auto_channel(db, id).await?;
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
    let (state, mode, _) = locked(&mut tx, id, parent).await?;
    tx.commit().await?;
    Ok((mode.is_string(), assignment(&state)?))
}

pub async fn auto_channel_mode(pool: &PgPool, id: u64, parent: u64) -> Result<bool> {
    Ok(auto_channel_status(pool, id, parent).await?.0)
}

pub async fn auto_channel_assignment(pool: &PgPool, id: u64) -> Result<Option<ChannelAssignment>> {
    assignment(&channel_snapshot(pool, id).await?)
}

async fn owner(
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

pub async fn set_auto_channel_mode(
    pool: &PgPool,
    id: u64,
    parent: u64,
    enabled: bool,
) -> Result<bool> {
    let mut tx = pool.begin().await?;
    let (mut state, mode, _) = locked(&mut tx, id, parent).await?;
    let changed = mode.is_string() != enabled || !enabled && !state["auto_reason"].is_null();
    if enabled {
        anyhow::ensure!(
            owner(&mut tx, parent).await?.is_some(),
            "채널 담당을 확인하지 못했어요."
        );
        anyhow::ensure!(
            !external(&mut tx, id).await?,
            "외부 연결을 해제한 뒤 자동 배정을 켤 수 있어요."
        );
        if !state["auto_mode"].is_string() {
            state["auto_mode"] = uuid::Uuid::new_v4().to_string().into();
        }
    } else {
        manual_channel_mode(&mut state);
    }
    store(&mut tx, id, state).await?;
    tx.commit().await?;
    Ok(changed)
}

async fn external(db: &mut PgConnection, id: u64) -> Result<bool> {
    Ok(
        crate::db::dispatched_sessions::hosted_execution::external::thread_is_external_pg(
            db,
            &id.to_string(),
        )
        .await?,
    )
}

async fn auto_channel_started(db: &mut PgConnection, id: u64, state: &Value) -> Result<bool> {
    if !state["previous"].is_null()
        || external(db, id).await?
        || open_channel_session(&mut *db, id, None).await?
    {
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

async fn auto_clear_generation(db: &mut PgConnection, id: u64) -> Result<i64> {
    Ok(sqlx::query_scalar(
        "SELECT COALESCE((SELECT clear_generation FROM channel_session_clear_boundaries WHERE channel_id=$1),0)",
    )
    .bind(id.to_string())
    .fetch_one(db)
    .await?)
}

pub struct AutoPick {
    id: u64,
    parent: u64,
    token: Value,
    generation: i64,
    pub provider: ProviderKind,
    pub agent: String,
    pub fixed: bool,
    pub fallback_only: bool,
}

pub enum AutoClaim {
    Ready(ConversationRoute),
    Pending,
    Pick(AutoPick),
}

fn fixed_provider(
    owner: &AgentChannelBindings,
    parent: u64,
    initial: &ProviderKind,
) -> Option<ProviderKind> {
    let key = parent.to_string();
    owner.sole_channel().is_none().then(|| {
        owner
            .provider_for_channel(|c| c == key)
            .unwrap_or_else(|| initial.clone())
    })
}

// Discord intake positions are process-local. HTTP may also arrive without an
// origin key. Serialize just the first pick without holding a connection over RPC.
pub async fn claim_auto_channel(
    pool: &PgPool,
    id: u64,
    parent: u64,
    initial: &ProviderKind,
    message: Option<u64>,
) -> Result<AutoClaim> {
    use AutoClaim::*;
    use ConversationRoute::*;
    let mut tx = pool.begin().await?;
    let (mut state, mode, inherited) = locked(&mut tx, id, parent).await?;
    if let Some(message) = message
        && message <= channel_clear_floor(&mut *tx, id, &state).await?
    {
        return Ok(Ready(Stale));
    }
    if let Some(saved) = assignment(&state)? {
        return Ok(Ready(Assigned(saved)));
    }
    if !mode.is_string() || auto_channel_started(&mut tx, id, &state).await? {
        if !state["auto_claim"].take().is_null() {
            store(&mut tx, id, state).await?;
            tx.commit().await?;
        }
        return Ok(Ready(Current));
    }
    let Some((agent, owner)) = owner(&mut tx, parent).await? else {
        return Ok(Ready(Current));
    };
    let generation = auto_clear_generation(&mut tx, id).await?;
    let old = &state["auto_claim"];
    if old["mode"] == mode
        && old["agent"] == agent
        && auto_claim_active_on(&mut *tx, &state).await?
    {
        return Ok(Pending);
    }
    let fallback_only = !old.is_null();
    let fixed = fixed_provider(&owner, parent, initial);
    let provider = fixed
        .clone()
        .or_else(|| channel_provider(&state, "provider"))
        .or(inherited)
        .unwrap_or_else(|| initial.clone());
    let until: i64 =
        sqlx::query_scalar("SELECT (EXTRACT(EPOCH FROM clock_timestamp()) * 1000)::bigint + 4500")
            .fetch_one(&mut *tx)
            .await?;
    let token =
        json!({"id":uuid::Uuid::new_v4().to_string(),"expires_ms":until,"mode":mode,"agent":agent});
    state["auto_claim"] = token.clone();
    state["provider"] = provider.as_str().into();
    if parent != id {
        state["parent"] = parent.into()
    }
    store(&mut tx, id, state).await?;
    tx.commit().await?;
    Ok(Pick(AutoPick {
        id,
        parent,
        token,
        generation,
        provider,
        agent,
        fixed: fixed.is_some(),
        fallback_only,
    }))
}

impl AutoPick {
    pub async fn finish(
        &self,
        pool: &PgPool,
        selected: Option<ChannelAssignment>,
    ) -> Result<ConversationRoute> {
        use ConversationRoute::*;
        let mut tx = pool.begin().await?;
        let (mut state, mode, _) = locked(&mut tx, self.id, self.parent).await?;
        let Some((agent, owner)) = owner(&mut tx, self.parent).await? else {
            return Ok(Stale);
        };
        if self.generation != auto_clear_generation(&mut tx, self.id).await? || agent != self.agent
        {
            return Ok(Stale);
        }
        if let Some(saved) = assignment(&state)? {
            return Ok(Assigned(saved));
        }
        if state["auto_claim"] != self.token {
            return Ok(if !mode.is_string() { Current } else { Stale });
        }
        if selected.as_ref().is_some_and(|choice| {
            !choice.provider.is_supported()
                || ((self.fixed || self.fallback_only) && choice.provider != self.provider)
        }) {
            return Ok(Stale);
        }
        let fixed = fixed_provider(&owner, self.parent, &self.provider);
        let result = if auto_channel_started(&mut tx, self.id, &state).await? || !mode.is_string() {
            state["auto_claim"] = Value::Null;
            Current
        } else if let Some(choice) = selected
            && self.token["mode"] == mode
            && self.fixed == fixed.is_some()
            && fixed.is_none_or(|p| p == self.provider)
            && state["provider"] == self.provider.as_str()
            && auto_claim_active_on(&mut *tx, &state).await?
        {
            state["auto_claim"] = Value::Null;
            state["provider"] = choice.provider.as_str().into();
            state["model"] = choice.model.clone().into();
            state["effort"] = choice.effort.clone().into();
            state["auto_reason"] = choice.reason.clone().into();
            Assigned(choice)
        } else {
            state["auto_claim"]["expires_ms"] = 0.into();
            Stale
        };
        store(&mut tx, self.id, state).await?;
        tx.commit().await?;
        Ok(result)
    }
}
