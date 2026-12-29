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

pub async fn insert_agent_row_pg(
    connection: &mut PgConnection,
    id: &str,
    name: &str,
) -> Result<bool, sqlx::Error> {
    let inserted =
        sqlx::query("INSERT INTO agents (id, name) VALUES ($1, $2) ON CONFLICT (id) DO NOTHING")
            .bind(id)
            .bind(name)
            .execute(connection)
            .await?;
    Ok(inserted.rows_affected() == 1)
}

pub async fn upsert_agent_from_config_pg(
    connection: &mut PgConnection,
    agent: &AgentDefinition<'_>,
) -> Result<(), String> {
    sqlx::query(
        "INSERT INTO agents (
            id, name, name_ko, provider, avatar_emoji,
            discord_channel_id, preferred_intake_node_labels
         )
         VALUES ($1, $2, $3, $4, $5, $6, COALESCE($7, '[]'::JSONB))
         ON CONFLICT (id) DO UPDATE
         SET name = EXCLUDED.name,
             name_ko = EXCLUDED.name_ko,
             provider = EXCLUDED.provider,
             avatar_emoji = EXCLUDED.avatar_emoji,
             discord_channel_id = EXCLUDED.discord_channel_id,
             preferred_intake_node_labels =
                 COALESCE($7, agents.preferred_intake_node_labels)",
    )
    .bind(agent.id)
    .bind(agent.name)
    .bind(agent.name_ko)
    .bind(agent.provider)
    .bind(agent.avatar_emoji)
    .bind(&agent.channel)
    .bind(&agent.preferred_intake_node_labels)
    .execute(connection)
    .await
    .map(drop)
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

pub struct OnboardedAgent<'a> {
    pub id: &'a str,
    pub description: Option<&'a str>,
    pub system_prompt: Option<&'a str>,
    pub new_status: &'a str,
}

pub async fn store_onboarded_agent_pg(
    connection: &mut PgConnection,
    agent: &OnboardedAgent<'_>,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO agents (id, name, description, system_prompt, status)
         VALUES ($1, $1, $2, $3, $4)
         ON CONFLICT (id) DO UPDATE SET
           description = COALESCE(EXCLUDED.description, agents.description),
           system_prompt = COALESCE(EXCLUDED.system_prompt, agents.system_prompt),
           updated_at = NOW()",
    )
    .bind(agent.id)
    .bind(agent.description)
    .bind(agent.system_prompt)
    .bind(agent.new_status)
    .execute(connection)
    .await
    .map(drop)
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
    resolve_channel_ai(pool, id, parent, initial, change)
        .await
        .map(|(provider, _)| provider)
}

pub async fn resolve_channel_ai(
    pool: &PgPool,
    id: u64,
    parent: u64,
    initial: &ProviderKind,
    change: Option<&ProviderKind>,
) -> Result<(ProviderKind, Value)> {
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
        if target != &current {
            state["previous"] = current.as_str().into();
        }
        state["provider"] = target.as_str().into();
        state["after"] = state["consumed"].as_u64().unwrap_or_default().into();
    }
    let remember_parent = parent != id && state["parent"].as_u64() != Some(parent);
    if remember_parent {
        state["parent"] = parent.into();
    }
    if change.is_some() || missing || remember_parent {
        address.put(&mut *tx, &state.to_string(), true).await?;
    }
    tx.commit().await?;
    Ok((change.cloned().unwrap_or(current), state))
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
    update_channel(pool, id, |state| {
        if state["previous"] == old.as_str() && state["provider"] == new.as_str() {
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
                    }
                    r["pending"] = Value::Null;
                }
            }
            s["last"] = m.max(s["last"].as_u64().unwrap_or_default()).into();
            if let Some(readers) = s["read"].as_object_mut() {
                for (name, r) in readers {
                    if name != p {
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
    sqlx::query_scalar("SELECT id FROM agents WHERE id = $1 LIMIT 1")
        .bind(agent_id)
        .fetch_optional(pool)
        .await
        .ok()
        .flatten()
}
