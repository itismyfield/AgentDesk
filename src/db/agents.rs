use std::collections::BTreeMap;

use anyhow::Result;
use sqlx::{PgConnection, PgPool, Postgres, Row as SqlxRow, Transaction};

use crate::domain::provider::ProviderKind;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AgentChannelBindings {
    pub provider: Option<String>,
    pub discord_channel_id: Option<String>,
}

impl AgentChannelBindings {
    pub fn resolved_primary_provider_kind(&self) -> Option<ProviderKind> {
        self.primary_channel()?;
        match self.provider.as_deref() {
            Some(raw) => ProviderKind::from_str(raw).filter(ProviderKind::is_supported),
            None => crate::config_live_reload::default_channel_provider(),
        }
    }

    pub fn primary_channel(&self) -> Option<String> {
        self.bound_channel().map(str::to_owned)
    }

    pub fn selected_channel(&self, provider: Option<&str>) -> Option<String> {
        if let Some(raw) = provider {
            ProviderKind::from_str(raw).filter(ProviderKind::is_supported)?;
        }
        self.primary_channel()
    }

    pub fn bound_channel(&self) -> Option<&str> {
        self.discord_channel_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
    }

    pub fn binds_channel(&self, channel: &str) -> bool {
        self.bound_channel() == Some(channel)
    }

    pub fn provider_for_channel(&self, matches: impl Fn(&str) -> bool) -> Option<ProviderKind> {
        self.bound_channel().filter(|id| matches(id))?;
        self.resolved_primary_provider_kind()
    }

    pub fn from_row(row: &sqlx::postgres::PgRow) -> Result<Self, sqlx::Error> {
        Ok(Self {
            provider: row.try_get("provider")?,
            discord_channel_id: row.try_get("discord_channel_id")?,
        })
    }
}

pub struct AgentDefinition<'a> {
    pub id: &'a str,
    pub name: &'a str,
    pub name_ko: Option<&'a str>,
    pub provider: &'a str,
    pub avatar_emoji: Option<&'a str>,
    pub channel: Option<String>,
    pub preferred_intake_node_labels: Option<serde_json::Value>,
}

pub async fn begin_definition_edit_pg(
    pool: &PgPool,
) -> Result<Transaction<'static, Postgres>, sqlx::Error> {
    let mut tx = pool.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtext('agent_definition'))")
        .execute(&mut *tx)
        .await?;
    Ok(tx)
}

pub enum DefinitionWrite<'a> {
    Create,
    Refresh,
    Onboard {
        description: Option<&'a str>,
        system_prompt: Option<&'a str>,
    },
}

pub async fn upsert_agent_from_config_pg(
    connection: &mut PgConnection,
    agent: &AgentDefinition<'_>,
    write: DefinitionWrite<'_>,
) -> Result<bool, String> {
    let (description, prompt) = match write {
        DefinitionWrite::Onboard {
            description,
            system_prompt,
        } => (description, system_prompt),
        _ => (None, None),
    };
    sqlx::query(
        "INSERT INTO agents (
            id, name, name_ko, provider, avatar_emoji,
            discord_channel_id, preferred_intake_node_labels, description, system_prompt
         )
         VALUES ($1, $2, $3, $4, $5, $6, COALESCE($7, '[]'::JSONB), $8, $9)
         ON CONFLICT (id) DO UPDATE
         SET name = EXCLUDED.name,
             name_ko = EXCLUDED.name_ko,
             provider = EXCLUDED.provider,
             avatar_emoji = EXCLUDED.avatar_emoji,
             discord_channel_id = EXCLUDED.discord_channel_id,
             preferred_intake_node_labels =
                 COALESCE($7, agents.preferred_intake_node_labels),
             description = COALESCE(EXCLUDED.description, agents.description),
             system_prompt = COALESCE(EXCLUDED.system_prompt, agents.system_prompt),
             updated_at = CASE WHEN $10 THEN NOW() ELSE agents.updated_at END
         WHERE NOT $11",
    )
    .bind(agent.id)
    .bind(agent.name)
    .bind(agent.name_ko)
    .bind(agent.provider)
    .bind(agent.avatar_emoji)
    .bind(&agent.channel)
    .bind(&agent.preferred_intake_node_labels)
    .bind(description)
    .bind(prompt)
    .bind(matches!(write, DefinitionWrite::Onboard { .. }))
    .bind(matches!(write, DefinitionWrite::Create))
    .execute(connection)
    .await
    .map(|result| result.rows_affected() == 1)
    .map_err(|error| format!("upsert postgres agent {}: {error}", agent.id))
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct AgentPatch {
    pub sprite_number: Option<i64>,
    pub status: Option<String>,
    pub description: Option<String>,
    pub system_prompt: Option<String>,
}

pub async fn patch_agent_pg(
    connection: &mut PgConnection,
    id: &str,
    patch: &AgentPatch,
) -> Result<bool, sqlx::Error> {
    let updated = sqlx::query(
        "UPDATE agents SET
             sprite_number = COALESCE($2::BIGINT, sprite_number),
             status = COALESCE($3, status),
             description = COALESCE($4, description),
             system_prompt = COALESCE($5, system_prompt),
             updated_at = NOW()
          WHERE id = $1",
    )
    .bind(id)
    .bind(patch.sprite_number)
    .bind(&patch.status)
    .bind(&patch.description)
    .bind(&patch.system_prompt)
    .execute(connection)
    .await?;
    Ok(updated.rows_affected() > 0)
}

pub(crate) async fn set_execution_node_pg(
    pool: &PgPool,
    id: &str,
    node_id: Option<&str>,
) -> Result<bool, sqlx::Error> {
    sqlx::query("UPDATE agents SET default_execution_node_id=$2, updated_at=NOW() WHERE id=$1")
        .bind(id)
        .bind(node_id)
        .execute(pool)
        .await
        .map(|result| result.rows_affected() > 0)
}

pub async fn delete_agent_row_pg(
    connection: &mut PgConnection,
    id: &str,
) -> Result<bool, sqlx::Error> {
    sqlx::query("DELETE FROM agents WHERE id = $1")
        .bind(id)
        .execute(connection)
        .await
        .map(|result| result.rows_affected() > 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_first_input_floor_can_move_back_to_a_clear_request() {
        let mut state = serde_json::json!({"floor": 200});
        assert_eq!(preserve_stored_floor(&state, 100), 200);
        for (input, expected) in [
            (false.into(), 200),
            (true.into(), 100),
            (250_u64.into(), 200),
        ] {
            state["floor_from_input"] = input;
            assert_eq!(preserve_stored_floor(&state, 100), expected);
        }
    }

    #[test]
    fn one_address_accepts_supported_providers_only() {
        let bindings = AgentChannelBindings {
            provider: Some("codex".into()),
            discord_channel_id: Some(" 101 ".into()),
        };
        for name in ["claude", "codex", "antigravity"] {
            assert_eq!(
                bindings.selected_channel(Some(name)).as_deref(),
                Some("101")
            );
        }
        assert_eq!(bindings.selected_channel(Some("retired")), None);
        assert_eq!(bindings.provider_for_channel(|id| id == "102"), None);
    }

    #[tokio::test]
    async fn changed_default_drains_the_previous_answer_and_keeps_chat_selection_pg() {
        use crate::domain::provider::ProviderKind::{Antigravity, Claude, Codex};
        let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let sync = async |provider: &ProviderKind| {
            let agent = AgentDefinition {
                id: "switch",
                name: "Switch",
                name_ko: None,
                provider: provider.as_str(),
                avatar_emoji: None,
                channel: Some("101".into()),
                preferred_intake_node_labels: None,
            };
            crate::db::postgres::sync_agents_from_config_pg(&pool, &[agent])
                .await
                .unwrap();
        };
        sync(&Claude).await;
        for pair in [Claude, Antigravity, Claude, Codex, Claude].windows(2) {
            let (old, next) = (&pair[0], &pair[1]);
            sqlx::query("INSERT INTO sessions (session_key, provider, status, identity_kind, discord_token_hash, channel_id)
                        VALUES ('before-restart', $1, 'turn_active', 'discord_channel', 'fixture', '101')")
                .bind(old.as_str()).execute(&pool).await.unwrap();
            sync(next).await;
            let state = channel_snapshot(&pool, 101).await.unwrap();
            assert_eq!(
                selection_from(&state).unwrap(),
                Some((next.clone(), Some(old.clone())))
            );
            assert!(answering(&pool, 101, old.as_str()).await.unwrap());
            assert!(!allows_channel_input(&state, next.as_str()));
            sqlx::query("DELETE FROM sessions WHERE session_key='before-restart'")
                .execute(&pool)
                .await
                .unwrap();
            assert!(!answering(&pool, 101, old.as_str()).await.unwrap());
            finish_switch(&pool, 101, old, next).await.unwrap();
            assert_eq!(
                &channel_ai(&pool, 101, 101, next, None).await.unwrap(),
                next
            );
        }
        channel_ai(&pool, 101, 101, &Claude, Some(&Codex))
            .await
            .unwrap();
        finish_switch(&pool, 101, &Claude, &Codex).await.unwrap();
        sync(&Claude).await;
        assert_eq!(
            channel_selection(&pool, 101).await.unwrap(),
            Some((Codex, None))
        );
        pool.close().await;
        db.drop().await;
    }

    #[tokio::test]
    async fn provider_channels_antigravity_binding_pg() {
        let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let agent = "multi-provider";
        insert_agent_channels_for_tests(&pool, agent, Some("101"), "claude").await;
        for address in [" 101 ", "00101"] {
            let duplicate = sqlx::query(
                "INSERT INTO agents (id,name,discord_channel_id) VALUES ('other','other',$1)",
            )
            .bind(address)
            .execute(&pool)
            .await;
            assert!(
                duplicate
                    .unwrap_err()
                    .as_database_error()
                    .unwrap()
                    .is_unique_violation()
            );
        }
        let pick = |id, provider| channel_ai(&pool, id, 101, &ProviderKind::Claude, provider);
        pick(101, Some(&ProviderKind::Codex)).await.unwrap();
        assert_eq!(pick(102, None).await.unwrap(), ProviderKind::Codex);
        finish_switch(&pool, 101, &ProviderKind::Claude, &ProviderKind::Codex)
            .await
            .unwrap();
        channel_ai(
            &pool,
            101,
            101,
            &ProviderKind::Codex,
            Some(&ProviderKind::Antigravity),
        )
        .await
        .unwrap();
        assert_eq!(pick(102, None).await.unwrap(), ProviderKind::Codex);
        assert_eq!(pick(103, None).await.unwrap(), ProviderKind::Antigravity);
        let bindings = load_agent_channel_bindings_pg(&pool, agent)
            .await
            .unwrap()
            .unwrap();
        let all = load_all_agent_channel_bindings_pg(&pool).await.unwrap();
        pool.close().await;
        db.drop().await;
        assert_eq!(bindings, all[agent]);
        assert_eq!(bindings.bound_channel(), Some("101"));
        assert_eq!(
            bindings.provider_for_channel(|id| id == "101"),
            Some(ProviderKind::Antigravity)
        );
    }
}

use crate::db::postgres::shared_config::Setting;

pub async fn check_channel_choice<'e>(
    db: impl sqlx::PgExecutor<'e>,
    key: &str,
    state: &Value,
    initial: &ProviderKind,
    target: &ProviderKind,
) -> Result<()> {
    anyhow::ensure!(
        target.is_supported() && channel_provider(state, "provider").as_ref() == Some(initial),
        "채널 담당이 바뀌었습니다. 다시 선택해 주세요."
    );
    anyhow::ensure!(
        state["previous"].is_null(),
        "앞선 AI 전환을 마친 뒤에 다시 선택해 주세요."
    );
    anyhow::ensure!(
        !crate::db::dispatched_sessions::hosted_execution::external::thread_is_external_pg(db, key)
            .await
            .map_err(|_| anyhow::anyhow!("외부 연결 상태를 확인하지 못했어요."))?,
        "외부 연결을 해제한 뒤 AI를 바꿀 수 있습니다."
    );
    Ok(())
}

pub async fn channel_ai(
    pool: &PgPool,
    id: u64,
    parent: u64,
    initial: &ProviderKind,
    change: Option<&ProviderKind>,
) -> Result<ProviderKind> {
    resolve_channel_ai(pool, id, parent, initial, change, None).await
}

fn choose_channel_ai(state: &mut Value, current: &ProviderKind, target: &ProviderKind) {
    if target != current {
        let previous = channel_provider(state, "previous").unwrap_or_else(|| current.clone());
        state["previous"] = if &previous == target {
            Value::Null
        } else {
            previous.as_str().into()
        };
    }
    state["provider"] = target.as_str().into();
    state["after"] = state["consumed"].as_u64().unwrap_or_default().into();
}

pub(super) async fn change_channel_default(
    db: &mut PgConnection,
    id: u64,
    old: ProviderKind,
    target: ProviderKind,
) -> Result<()> {
    let key = id.to_string();
    let address = Setting("channel_ai", &key);
    let saved = address.lock_preference(db).await?;
    let mut state: Value = serde_json::from_str(saved.as_deref().unwrap_or("{}"))?;
    let current = selection_from(&state)?.map_or(old, |s| s.0);
    if current != target {
        choose_channel_ai(&mut state, &current, &target);
        address.put(&mut *db, &state.to_string(), true).await?;
        wake_switch_receiver(db, id).await?;
    }
    Ok(())
}

pub fn channel_history_floor(state: &Value) -> Option<u64> {
    state["floor"].as_u64().filter(|&floor| floor > 0)
}

pub(crate) fn discord_floor_at(at: chrono::DateTime<chrono::Utc>) -> u64 {
    let millis = u64::try_from(at.timestamp_millis() - 1_420_070_400_000).unwrap_or_default();
    (millis << 22) | ((1 << 22) - 1)
}

pub async fn channel_clear_floor(
    db: impl sqlx::PgExecutor<'_>,
    channel: u64,
    state: &Value,
) -> Result<u64> {
    if (state["floor_from_input"] == false || state["floor_from_input"].is_u64())
        && let Some(floor) = channel_history_floor(state)
    {
        return Ok(floor);
    }
    let cleared = sqlx::query_scalar::<_, chrono::DateTime<chrono::Utc>>(
        "SELECT cleared_at FROM channel_session_clear_boundaries
         WHERE channel_id = $1 AND cleared_at > TIMESTAMPTZ 'epoch'",
    )
    .bind(channel.to_string())
    .fetch_optional(db)
    .await?;
    Ok(preserve_stored_floor(
        state,
        cleared.map_or(0, discord_floor_at),
    ))
}

fn preserve_stored_floor(state: &Value, requested: u64) -> u64 {
    if state["floor_from_input"] == true {
        requested
    } else {
        requested.max(channel_history_floor(state).unwrap_or_default())
    }
}

pub fn record_initial_message(state: &mut Value, id: u64) -> bool {
    if let Some(floor) = channel_history_floor(state)
        && (state["floor_from_input"] != true || id > floor)
    {
        return false;
    }
    state["floor"] = id.saturating_sub(1).into();
    state["floor_from_input"] = true.into();
    true
}

pub async fn resolve_channel_ai(
    pool: &PgPool,
    id: u64,
    parent: u64,
    initial: &ProviderKind,
    change: Option<&ProviderKind>,
    message_id: Option<u64>,
) -> Result<ProviderKind> {
    let mut tx = pool.begin().await?;
    let key = id.to_string();
    let address = Setting("channel_ai", &key);
    let saved = address.lock_preference(&mut tx).await?;
    let mut state: Value = serde_json::from_str(saved.as_deref().unwrap_or("{}"))?;
    let missing = state["provider"].is_null();
    if missing {
        let parent_key = parent.to_string();
        let inherited = if parent == id {
            None
        } else {
            Setting("channel_ai", &parent_key).read(&mut *tx).await?
        };
        let inherited: Value = serde_json::from_str(inherited.as_deref().unwrap_or("{}"))?;
        state["provider"] = inherited["provider"]
            .as_str()
            .unwrap_or(initial.as_str())
            .into();
    }
    let current = channel_provider(&state, "provider")
        .ok_or_else(|| anyhow::anyhow!("invalid channel AI"))?;
    if let Some(target) = change {
        check_channel_choice(&mut *tx, &key, &state, initial, target).await?;
        choose_channel_ai(&mut state, &current, target);
    }
    let remember_parent = parent != id && state["parent"].as_u64() != Some(parent);
    if remember_parent {
        state["parent"] = parent.into();
    }
    let earlier = message_id.is_some_and(|id| record_initial_message(&mut state, id));
    if change.is_some() || missing || remember_parent || earlier {
        address.put(&mut *tx, &state.to_string(), true).await?;
    }
    tx.commit().await?;
    Ok(change.cloned().unwrap_or(current))
}

use serde_json::Value;

pub async fn update_channel<T>(
    pool: &PgPool,
    id: u64,
    change: impl FnOnce(&mut Value) -> T,
) -> Result<T> {
    let mut tx = pool.begin().await?;
    let key = id.to_string();
    let setting = Setting("channel_ai", &key);
    let saved = setting.lock_preference(&mut tx).await?;
    let mut state: Value = serde_json::from_str(saved.as_deref().unwrap_or("{}"))?;
    let switching = !state["previous"].is_null();
    let out = change(&mut state);
    setting.put(&mut *tx, &state.to_string(), true).await?;
    if switching && state["previous"].is_null() {
        let mode = Setting("channel_pref:tuimode", &key);
        let raw = mode.lock_preference(&mut tx).await?;
        let mut surface: Value = serde_json::from_str(raw.as_deref().unwrap_or("{}"))?;
        surface["mode"] = "stream".into();
        mode.put(&mut *tx, &surface.to_string(), false).await?;
        wake_switch_receiver(&mut *tx, id).await?;
    }
    tx.commit().await?;
    Ok(out)
}

pub async fn has_open_session(pool: &PgPool, id: u64, p: &str) -> sqlx::Result<bool> {
    sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM sessions WHERE provider=$1 AND COALESCE(NULLIF(thread_channel_id,''),channel_id)=$2 AND closed_at IS NULL
        AND (NULLIF(BTRIM(claude_session_id),'') IS NOT NULL OR NULLIF(BTRIM(raw_provider_session_id),'') IS NOT NULL
        OR status IN ('working','turn_active','awaiting_bg')
        OR (hosted_execution IS NOT NULL AND hosted_execution->>'state' IS DISTINCT FROM 'retired')))").bind(p).bind(id.to_string()).fetch_one(pool).await
}

pub async fn background(pool: &PgPool, id: u64, p: &str) -> sqlx::Result<bool> {
    sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM sessions WHERE provider=$1 AND COALESCE(NULLIF(thread_channel_id,''),channel_id)=$2 AND closed_at IS NULL AND status='awaiting_bg')").bind(p).bind(id.to_string()).fetch_one(pool).await
}

pub async fn answering(pool: &PgPool, channel: u64, p: &str) -> sqlx::Result<bool> {
    let done =
        crate::db::turns::input_recorded_sql("('discord:'||r.channel_id||':'||r.user_msg_id)");
    sqlx::query_scalar(sqlx::AssertSqlSafe(format!("SELECT EXISTS(SELECT 1 FROM sessions WHERE provider=$1 AND COALESCE(NULLIF(thread_channel_id,''),channel_id)=$2 AND closed_at IS NULL AND status IN ('working','turn_active'))
        OR EXISTS(SELECT 1 FROM intake_outbox r WHERE r.provider=$1 AND r.channel_id=$2 AND r.replay_request_key LIKE 'discord:%' AND NOT {done}
        AND (r.replay_disposition='started_unclassified' OR r.replay_disposition='registered_not_started' AND EXISTS(
        SELECT 1 FROM intake_outbox d WHERE d.routing_receipt_id=r.id AND d.routing_state IN ('held','admitted'))))")))
    .bind(p).bind(channel.to_string()).fetch_one(pool).await
}

pub async fn wake_switch_receiver(db: impl sqlx::PgExecutor<'_>, channel: u64) -> sqlx::Result<()> {
    sqlx::query(
        "SELECT pg_notify('adk_cluster_intake', json_build_array('channel-ai', $1::text)::text)",
    )
    .bind(channel.to_string())
    .execute(db)
    .await?;
    Ok(())
}

pub async fn switching_channels(pool: &PgPool) -> sqlx::Result<Vec<String>> {
    sqlx::query_scalar(
        "SELECT scope_key FROM kv_meta WHERE setting_name='channel_ai'
        AND (CASE WHEN setting_name='channel_ai' THEN value::jsonb END)->>'previous' IS NOT NULL",
    )
    .fetch_all(pool)
    .await
}

pub async fn finish_switch(
    pool: &PgPool,
    id: u64,
    old: &ProviderKind,
    new: &ProviderKind,
) -> Result<()> {
    finish_switch_with_background(pool, id, old, new, false).await
}

pub async fn finish_switch_with_background(
    pool: &PgPool,
    id: u64,
    old: &ProviderKind,
    new: &ProviderKind,
    running: bool,
) -> Result<()> {
    let state = channel_snapshot(pool, id).await?;
    let mut tree = state["worktree"].clone();
    if state["parent"].is_u64() && tree.is_null()
        && let Some((node, cwd)) = sqlx::query_as::<_, (String, String)>(
            "SELECT COALESCE(NULLIF(hosted_execution#>>'{location,execution_node}',''),instance_id,''), COALESCE(cwd,'')
             FROM sessions WHERE provider=$1 AND COALESCE(NULLIF(thread_channel_id,''),channel_id)=$2
             ORDER BY COALESCE(last_heartbeat,created_at) DESC, session_key DESC LIMIT 1",
        )
        .bind(old.as_str()).bind(id.to_string()).fetch_optional(pool).await?
    {
        tree = serde_json::json!({"node":node, "cwd":cwd});
    }
    if !tree.is_null() {
        tree["busy"] = (running || background(pool, id, old.as_str()).await?).into();
        tree["at"] = chrono::Utc::now().timestamp().into();
    }
    update_channel(pool, id, |state| {
        if state["previous"] == old.as_str() && state["provider"] == new.as_str() {
            if !tree.is_null() {
                state["worktree"] = tree;
            }
            state["previous"] = Value::Null;
        }
    })
    .await
}

pub async fn visible(pool: &PgPool, id: u64, p: &str, ids: &[u64], bot: Option<u64>) -> Result<()> {
    update_channel(pool, id, |s| {
        for &m in ids {
            if m <= s["floor"].as_u64().unwrap_or_default() {
                continue;
            }
            if let Some(bot) = bot {
                s["bots"][p] = bot.into();
            } else {
                s["consumed"] = m.max(s["consumed"].as_u64().unwrap_or_default()).into();
                let r = &mut s["read"][p];
                if r["pending"]["id"] == m {
                    r["seen"] = r["pending"]["high"].clone();
                    r["session"] = r["pending"]["session"].clone();
                    if r["pending"]["revision"] == r["revision"] {
                        r["from"] = Value::Null;
                    } else if !r["pending"]["from"].is_null() {
                        r["from"] = r["pending"]["from"].take();
                    }
                    r["pending"] = Value::Null;
                }
            }
            s["last"] = m.max(s["last"].as_u64().unwrap_or_default()).into();
            if let Some(readers) = s["read"].as_object_mut() {
                for (name, r) in readers {
                    if name != p {
                        let pending = &r["pending"];
                        if let Some(high) = pending["high"].as_u64()
                            && (pending["revision"] == r["revision"] || pending["from"].is_u64())
                        {
                            let start = pending["from"].as_u64().unwrap_or(high);
                            r["pending"]["from"] = start.min(m - 1).into();
                        }
                        r["revision"] = (r["revision"].as_u64().unwrap_or_default() + 1).into();
                        let start = r["from"]
                            .as_u64()
                            .or_else(|| r["seen"].as_u64())
                            .unwrap_or_default();
                        r["from"] = start.min(m - 1).into();
                    }
                }
            }
        }
    })
    .await
}

pub async fn channel_snapshot(pool: &PgPool, channel: u64) -> Result<Value> {
    let raw = Setting("channel_ai", &channel.to_string())
        .read(pool)
        .await?;
    Ok(serde_json::from_str(raw.as_deref().unwrap_or("{}"))?)
}

pub async fn channel_selection(
    pool: &PgPool,
    channel: u64,
) -> Result<Option<(ProviderKind, Option<ProviderKind>)>> {
    selection_from(&channel_snapshot(pool, channel).await?)
}

pub fn allows_channel_input(state: &Value, provider: &str) -> bool {
    state.is_object()
        && state["previous"].is_null()
        && (state["provider"].is_null() || state["provider"] == provider)
}

pub async fn can_join_turn(pool: &PgPool, channel: u64, provider: &str) -> bool {
    channel_snapshot(pool, channel).await.is_ok_and(|state| {
        allows_channel_input(&state, provider)
            && state["reset"][provider] != true
            && state["read"][provider]["from"].is_null()
    })
}

pub fn selection_from(state: &Value) -> Result<Option<(ProviderKind, Option<ProviderKind>)>> {
    if state["provider"].is_null() {
        return Ok(None);
    }
    Ok(Some((
        channel_provider(state, "provider").ok_or_else(|| anyhow::anyhow!("invalid channel AI"))?,
        channel_provider(state, "previous"),
    )))
}

fn channel_provider(state: &Value, key: &str) -> Option<ProviderKind> {
    state[key]
        .as_str()
        .and_then(ProviderKind::from_str)
        .filter(ProviderKind::is_supported)
}

pub async fn retire_transferred(
    pool: &PgPool,
    id: u64,
    old: &str,
    message: u64,
) -> sqlx::Result<()> {
    sqlx::query(
        "UPDATE intake_outbox d SET status='unknown',routing_state='superseded'
        FROM intake_outbox r WHERE r.id=d.routing_receipt_id AND r.provider=$1 AND r.channel_id=$2
        AND $3=ANY(r.replay_source_message_ids) AND r.replay_disposition='registered_not_started'
        AND d.routing_state IN ('held','admitted')",
    )
    .bind(old)
    .bind(id.to_string())
    .bind(message.to_string())
    .execute(pool)
    .await
    .map(drop)
}

pub const CHANNEL_AGENTS_SQL: &str = "(SELECT a.*, COALESCE(k.value::jsonb->>'provider', a.provider) AS channel_provider
    FROM agents a LEFT JOIN kv_meta k ON k.setting_name='channel_ai' AND k.scope_key=a.discord_channel_id
    WHERE a.discord_channel_id=$1) channel_agents";

pub async fn load_agent_channel_bindings_pg(
    pool: &PgPool,
    agent_id: &str,
) -> Result<Option<AgentChannelBindings>, sqlx::Error> {
    load_agent_channel_bindings_on(pool, agent_id).await
}

pub async fn load_agent_channel_bindings_on<'e>(
    executor: impl sqlx::PgExecutor<'e>,
    agent_id: &str,
) -> Result<Option<AgentChannelBindings>, sqlx::Error> {
    let row = sqlx::query(
        "SELECT COALESCE(k.value::jsonb->>'provider', a.provider) AS provider, a.discord_channel_id
         FROM agents a LEFT JOIN kv_meta k ON k.setting_name='channel_ai' AND k.scope_key=a.discord_channel_id
         WHERE a.id = $1",
    )
    .bind(agent_id)
    .fetch_optional(executor)
    .await?;

    row.as_ref().map(AgentChannelBindings::from_row).transpose()
}

pub async fn load_all_agent_channel_bindings_pg(
    pool: &PgPool,
) -> Result<BTreeMap<String, AgentChannelBindings>, sqlx::Error> {
    agent_bindings(pool, true).await
}

pub async fn configured_agent_bindings(
    pool: &PgPool,
) -> Result<BTreeMap<String, AgentChannelBindings>, sqlx::Error> {
    agent_bindings(pool, false).await
}

async fn agent_bindings(
    pool: &PgPool,
    selected: bool,
) -> Result<BTreeMap<String, AgentChannelBindings>, sqlx::Error> {
    let rows = sqlx::query(
        "SELECT a.id, COALESCE(k.value::jsonb->>'provider', a.provider) AS provider, a.discord_channel_id
         FROM agents a LEFT JOIN kv_meta k ON $1 AND k.setting_name='channel_ai' AND k.scope_key=a.discord_channel_id",
    )
    .bind(selected)
    .fetch_all(pool)
    .await?;

    rows.iter()
        .map(|row| Ok((row.try_get("id")?, AgentChannelBindings::from_row(row)?)))
        .collect()
}

pub async fn resolve_agent_channel_for_provider_pg(
    pool: &PgPool,
    agent_id: &str,
    provider: Option<&str>,
) -> Result<Option<String>, sqlx::Error> {
    Ok(load_agent_channel_bindings_pg(pool, agent_id)
        .await?
        .and_then(|bindings| bindings.selected_channel(provider)))
}

#[cfg(any(test, feature = "test-support"))]
pub async fn insert_agent_channels_for_tests(
    pool: &PgPool,
    agent_id: &str,
    channel: Option<&str>,
    provider: &str,
) {
    sqlx::query(
        "INSERT INTO agents (id, name, provider, discord_channel_id)
         VALUES ($1, $1, $2, $3)",
    )
    .bind(agent_id)
    .bind(provider)
    .bind(channel)
    .execute(pool)
    .await
    .expect("seed agent channels"); // agentdesk-audit: allow-unwrap — #[cfg(test)] seed helper; a failed insert must abort the test
}

pub async fn resolve_existing_agent_id_with_pg(pool: &PgPool, agent_id: &str) -> Option<String> {
    try_resolve_existing_agent_id_with_pg(pool, agent_id)
        .await
        .ok()
        .flatten()
}

pub(super) async fn try_resolve_existing_agent_id_with_pg(
    pool: &PgPool,
    agent_id: &str,
) -> sqlx::Result<Option<String>> {
    sqlx::query_scalar("SELECT id FROM agents WHERE id = $1 LIMIT 1")
        .bind(agent_id)
        .fetch_optional(pool)
        .await
}
