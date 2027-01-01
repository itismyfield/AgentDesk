use anyhow::Result;
use serde_json::Value;
use sqlx::{PgConnection, PgPool, Row};

use super::channel_common::{
    AgentChannelBindings, channel_clear_floor, channel_owner_rows, channel_provider,
    channel_snapshot, choose_channel_ai, fixed_channel_provider, open_channel_session,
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

pub(crate) fn clear_auto_assignment(state: &mut Value) {
    if !state["auto_reason"].is_null() {
        state["auto_reason"].take();
        state["model"].take();
        state["effort"].take();
    }
}

pub(super) fn manual_channel_mode(state: &mut Value) {
    state["auto_mode"] = false.into();
    clear_auto_assignment(state);
}

async fn locked(db: &mut PgConnection, id: u64, parent: u64) -> Result<(Value, Value, Value)> {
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
    Ok((state, mode, inherited))
}

async fn store(db: &mut PgConnection, id: u64, state: Value) -> Result<()> {
    Setting("channel_ai", &id.to_string())
        .put(&mut *db, &state.to_string(), true)
        .await?;
    Ok(())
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
    if id == parent {
        return Ok(channel_snapshot(pool, id).await?["auto_mode"].is_string());
    }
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
    if id == parent && !enabled && !changed {
        return Ok(false);
    }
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

async fn only_routines_spoke(db: &mut PgConnection, id: u64) -> Result<bool> {
    Ok(sqlx::query_scalar(
        "SELECT COALESCE(bool_and(EXISTS(SELECT 1 FROM routine_runs r WHERE r.turn_id=t.turn_id)),FALSE)
                AND NOT EXISTS(SELECT 1 FROM sessions
                    WHERE COALESCE(NULLIF(thread_channel_id,''),channel_id)=$1 AND closed_at IS NULL
                      AND status IN ('working','turn_active','awaiting_bg'))
           FROM (SELECT turn_id,channel_id,COALESCE(started_at,created_at) AS at FROM turns
                 UNION ALL
                 SELECT turn_id,channel_id,COALESCE(started_at,created_at) FROM turns_archive) t
           LEFT JOIN channel_session_clear_boundaries b ON b.channel_id=t.channel_id
          WHERE t.channel_id=$1 AND t.at > COALESCE(b.cleared_at,TIMESTAMPTZ 'epoch')",
    )
    .bind(id.to_string())
    .fetch_one(db)
    .await?)
}

async fn auto_channel_started(db: &mut PgConnection, id: u64, state: &Value) -> Result<bool> {
    if !state["previous"].is_null()
        || external(db, id).await?
        || open_channel_session(&mut *db, id, None).await? && !only_routines_spoke(db, id).await?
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
    mode: Value,
    generation: i64,
    pub current: ProviderKind,
    pub provider: ProviderKind,
    pub agent: String,
    pub fixed: bool,
}

pub enum AutoPlan {
    Ready(ConversationRoute),
    Pick(AutoPick),
}

pub async fn prepare_auto_channel(
    pool: &PgPool,
    id: u64,
    parent: u64,
    initial: &ProviderKind,
    message: Option<u64>,
) -> Result<AutoPlan> {
    use AutoPlan::*;
    use ConversationRoute::*;
    let mut tx = pool.begin().await?;
    let (state, mode, inherited) = locked(&mut tx, id, parent).await?;
    if let Some(message) = message
        && message <= channel_clear_floor(&mut *tx, id, &state).await?
    {
        return Ok(Ready(Stale));
    }
    if let Some(saved) = assignment(&state)? {
        return Ok(Ready(Assigned(saved)));
    }
    if !mode.is_string() || auto_channel_started(&mut tx, id, &state).await? {
        return Ok(Ready(Current));
    }
    let Some((agent, owner)) = owner(&mut tx, parent).await? else {
        return Ok(Ready(Current));
    };
    let configured = owner
        .configured_provider_for_channel(|channel| channel == parent.to_string())
        .filter(ProviderKind::is_supported);
    let fixed = fixed_channel_provider(&[owner], parent, initial);
    let parent_provider = channel_provider(&inherited, "provider");
    let current = fixed
        .clone()
        .or_else(|| channel_provider(&state, "provider"))
        .or_else(|| parent_provider.clone())
        .unwrap_or_else(|| initial.clone());
    let provider = fixed
        .clone()
        .or(parent_provider.filter(|_| !inherited["auto_mode"].is_string()))
        .or(configured)
        .unwrap_or_else(|| current.clone());
    Ok(Pick(AutoPick {
        id,
        parent,
        mode,
        generation: auto_clear_generation(&mut tx, id).await?,
        current,
        provider,
        agent,
        fixed: fixed.is_some(),
    }))
}

impl AutoPick {
    pub async fn finish(
        &self,
        pool: &PgPool,
        choice: ChannelAssignment,
    ) -> Result<ConversationRoute> {
        use ConversationRoute::*;
        let mut tx = pool.begin().await?;
        let (mut state, mode, _) = locked(&mut tx, self.id, self.parent).await?;
        if self.generation != auto_clear_generation(&mut tx, self.id).await? {
            return Ok(Stale);
        }
        if let Some(saved) = assignment(&state)? {
            return Ok(Assigned(saved));
        }
        if !mode.is_string() || auto_channel_started(&mut tx, self.id, &state).await? {
            return Ok(Current);
        }
        let Some((agent, owner)) = owner(&mut tx, self.parent).await? else {
            return Ok(Stale);
        };
        let fixed = fixed_channel_provider(&[owner], self.parent, &self.provider);
        if agent != self.agent || !choice.provider.is_supported() {
            return Ok(Stale);
        }
        if mode != self.mode
            || self.fixed != fixed.is_some()
            || fixed.as_ref().is_some_and(|p| p != &self.provider)
        {
            return Ok(Current);
        }
        if fixed.is_some_and(|p| p != choice.provider) {
            return Ok(Stale);
        }
        if self.parent != self.id {
            state["parent"] = self.parent.into();
        }
        choose_channel_ai(&mut state, &self.current, &choice.provider);
        state["model"] = choice.model.clone().into();
        state["effort"] = choice.effort.clone().into();
        state["auto_reason"] = choice.reason.clone().into();
        store(&mut tx, self.id, state).await?;
        tx.commit().await?;
        Ok(Assigned(choice))
    }
}
