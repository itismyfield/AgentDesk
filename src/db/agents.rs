use std::collections::BTreeMap;

use anyhow::Result;
use sqlx::{PgConnection, PgPool, Postgres, Row as SqlxRow, Transaction};

use crate::db::normalized_opt;
use crate::domain::provider::ProviderKind;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AgentChannelBindings {
    pub selected: Option<ProviderKind>,
    pub previous: Option<ProviderKind>,
    pub provider: Option<String>,
    pub provider_channels: BTreeMap<String, String>,
    pub discord_channel_id: Option<String>,
    pub discord_channel_alt: Option<String>,
    pub discord_channel_cc: Option<String>,
    pub discord_channel_cdx: Option<String>,
}

impl AgentChannelBindings {
    pub(crate) fn configured_provider_kind(&self) -> Option<ProviderKind> {
        self.provider.as_deref().and_then(ProviderKind::from_str)
    }

    pub(crate) fn retired_provider(&self) -> Option<&'static str> {
        self.provider
            .as_deref()
            .and_then(crate::domain::provider::retired_provider_id)
    }

    fn mapped_channels(&self) -> impl Iterator<Item = (ProviderKind, &str)> {
        self.provider_channels.iter().filter_map(|(key, value)| {
            let kind = ProviderKind::from_str(key).filter(ProviderKind::is_supported)?;
            let channel = value.trim();
            (!channel.is_empty()).then_some((kind, channel))
        })
    }

    pub fn provider_specific_channel(&self, provider: &ProviderKind) -> Option<String> {
        if let Some((_, channel)) = self.mapped_channels().find(|(kind, _)| kind == provider) {
            return Some(channel.to_owned());
        }
        match provider {
            ProviderKind::Claude => self.claude_channel(),
            ProviderKind::Codex => self.codex_channel(),
            ProviderKind::Unsupported(_) => None,
            other if self.configured_provider_kind().as_ref() == Some(other) => {
                let explicit_claude = normalized_opt(self.discord_channel_cc.as_deref());
                self.legacy_primary_channel()
                    .filter(|primary| explicit_claude.as_ref() != Some(primary))
            }
            _ => None,
        }
    }

    pub fn sole_channel(&self) -> Option<&str> {
        let mut channels = self.channel_values();
        let first = channels.next()?;
        channels.all(|id| id == first).then_some(first)
    }

    pub fn bound_parent_channel(&self, provider: &ProviderKind) -> Option<String> {
        if provider.is_supported()
            && let Some(channel) = self.sole_channel()
        {
            return Some(channel.to_owned());
        }
        if self.resolved_primary_provider_kind().as_ref() == Some(provider) {
            return self.primary_channel();
        }
        self.provider_specific_channel(provider)
            .filter(|channel| {
                self.provider_for_channel(|candidate| candidate == channel)
                    .as_ref()
                    == Some(provider)
            })
            .or_else(|| self.provider_channels.get(provider.as_str()).cloned())
    }

    pub fn selected_channel(&self, provider: Option<&str>) -> Option<String> {
        match provider {
            Some(name) => ProviderKind::from_str(name)
                .filter(ProviderKind::is_supported)
                .and_then(|kind| self.bound_parent_channel(&kind)),
            None => self.primary_channel(),
        }
    }

    pub fn channel_for_provider(&self, provider: Option<&str>) -> Option<String> {
        match provider.and_then(ProviderKind::from_str) {
            Some(kind) => self
                .provider_specific_channel(&kind)
                .or_else(|| self.legacy_primary_channel()),
            _ => self.legacy_primary_channel(),
        }
    }

    pub(super) fn channel_values(&self) -> impl Iterator<Item = &str> {
        [
            self.discord_channel_id.as_deref(),
            self.discord_channel_alt.as_deref(),
            self.discord_channel_cc.as_deref(),
            self.discord_channel_cdx.as_deref(),
        ]
        .into_iter()
        .flatten()
        .map(str::trim)
        .filter(|channel| !channel.is_empty())
        .chain(self.mapped_channels().map(|(_, channel)| channel))
    }

    pub fn binds_channel(&self, channel: &str) -> bool {
        self.channel_values().any(|bound| bound == channel)
    }

    pub fn all_channels(&self) -> Vec<String> {
        let mut channels = Vec::new();
        for channel in self.channel_values() {
            if !channels.iter().any(|prior| prior == channel) {
                channels.push(channel.to_owned());
            }
        }
        channels
    }

    fn claude_channel(&self) -> Option<String> {
        normalized_opt(self.discord_channel_cc.as_deref())
            .or_else(|| normalized_opt(self.discord_channel_id.as_deref()))
    }

    fn codex_channel(&self) -> Option<String> {
        normalized_opt(self.discord_channel_cdx.as_deref())
            .or_else(|| normalized_opt(self.discord_channel_alt.as_deref()))
            .or_else(|| {
                (self.configured_provider_kind() == Some(ProviderKind::Codex)
                    && normalized_opt(self.discord_channel_cc.as_deref()).is_none())
                .then(|| self.legacy_primary_channel())
                .flatten()
            })
    }

    fn legacy_primary_channel(&self) -> Option<String> {
        normalized_opt(self.discord_channel_id.as_deref())
            .or_else(|| normalized_opt(self.discord_channel_cc.as_deref()))
    }

    fn primary_provider_kind(&self) -> Option<ProviderKind> {
        if self.retired_provider().is_some() {
            return None;
        }
        self.configured_provider_kind()
            .or_else(crate::config_live_reload::default_channel_provider)
    }

    pub fn sole_mapped_provider_kind(&self) -> Option<ProviderKind> {
        let mut mapped = self.mapped_channels();
        let (kind, channel) = mapped.next()?;
        (mapped.next().is_none() && self.channel_values().all(|id| id == channel)).then_some(kind)
    }

    pub fn resolved_primary_provider_kind(&self) -> Option<ProviderKind> {
        if let Some(selected) = self.previous.as_ref().or(self.selected.as_ref()) {
            return Some(selected.clone());
        }
        if self.retired_provider().is_none()
            && let Some(kind) = self.sole_mapped_provider_kind()
        {
            return Some(kind);
        }
        let configured = self.primary_provider_kind()?;
        let counterparts = configured.preferred_counterparts();
        std::iter::once(configured)
            .chain(counterparts)
            .find(|provider| self.provider_specific_channel(provider).is_some())
    }

    pub fn primary_channel(&self) -> Option<String> {
        if self.selected.is_some() {
            return self.sole_channel().map(str::to_owned);
        }
        self.resolved_primary_provider_kind()
            .and_then(|provider| self.provider_specific_channel(&provider))
            .or_else(|| self.legacy_primary_channel())
            .or_else(|| self.codex_channel())
    }

    pub fn counter_model_channel(&self) -> Option<String> {
        let provider = self.resolved_primary_provider_kind()?;
        let primary_channel = self.provider_specific_channel(&provider)?;
        provider
            .preferred_counterparts()
            .into_iter()
            .find_map(|counterpart| self.provider_specific_channel(&counterpart))
            .filter(|channel| channel != &primary_channel)
    }

    pub fn provider_for_request(
        &self,
        requested: Option<&ProviderKind>,
        matches: impl Fn(&str) -> bool,
    ) -> Option<ProviderKind> {
        if let Some(requested) = requested.filter(|p| p.is_supported())
            && self.sole_channel().is_some_and(&matches)
        {
            return Some(requested.clone());
        }
        self.provider_for_channel(matches)
    }

    pub fn provider_for_channel(&self, matches: impl Fn(&str) -> bool) -> Option<ProviderKind> {
        if let Some(selected) = self.previous.as_ref().or(self.selected.as_ref())
            && self.sole_channel().is_some_and(&matches)
        {
            return Some(selected.clone());
        }
        self.configured_provider_for_channel(matches)
    }

    pub fn configured_provider_for_channel(
        &self,
        matches: impl Fn(&str) -> bool,
    ) -> Option<ProviderKind> {
        let legacy = [
            (ProviderKind::Claude, self.discord_channel_cc.as_deref()),
            (ProviderKind::Codex, self.discord_channel_cdx.as_deref()),
            (ProviderKind::Codex, self.discord_channel_alt.as_deref()),
        ]
        .into_iter()
        .filter_map(|(kind, channel)| Some((kind, channel?.trim())));
        let mut owner = None;
        for (kind, channel) in legacy.chain(self.mapped_channels()) {
            if !channel.is_empty() && matches(channel) {
                if owner.as_ref().is_some_and(|prior| prior != &kind) {
                    return None;
                }
                owner = Some(kind);
            }
        }
        owner.or_else(|| {
            self.discord_channel_id
                .as_deref()
                .filter(|c| matches(c.trim()))
                .and_then(|_| self.primary_provider_kind())
        })
    }

    pub fn from_row(row: &sqlx::postgres::PgRow) -> Result<Self, sqlx::Error> {
        let configured: Option<serde_json::Value> = row.try_get("provider_channels")?;
        let provider_channels = configured
            .as_ref()
            .and_then(serde_json::Value::as_object)
            .into_iter()
            .flatten()
            .filter_map(|(key, value)| {
                let channel = value.as_str()?.trim();
                (!channel.is_empty()).then(|| (key.clone(), channel.to_owned()))
            })
            .collect();
        let choice = |key: &str| {
            row.try_get::<&str, _>(key)
                .ok()
                .and_then(ProviderKind::from_str)
                .filter(ProviderKind::is_supported)
        };
        Ok(Self {
            selected: choice("selected"),
            previous: choice("previous_provider"),
            provider_channels,
            provider: row.try_get("provider")?,
            discord_channel_id: row.try_get("discord_channel_id")?,
            discord_channel_alt: row.try_get("discord_channel_alt")?,
            discord_channel_cc: row.try_get("discord_channel_cc")?,
            discord_channel_cdx: row.try_get("discord_channel_cdx")?,
        })
    }
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct AgentChannelColumns {
    pub id: Option<String>,
    pub alt: Option<String>,
    pub cc: Option<String>,
    pub cdx: Option<String>,
}

pub struct AgentDefinition<'a> {
    pub id: &'a str,
    pub name: &'a str,
    pub name_ko: Option<&'a str>,
    pub provider: &'a str,
    pub avatar_emoji: Option<&'a str>,
    pub channels: AgentChannelColumns,
    pub provider_channels: serde_json::Value,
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
    SetProvider,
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
    let prior = if matches!(write, DefinitionWrite::Create) {
        None
    } else {
        load_agent_channel_bindings_on(&mut *connection, agent.id)
            .await
            .map_err(|e| e.to_string())?
    };
    let written = sqlx::query(
        "INSERT INTO agents (
            id, name, name_ko, provider, avatar_emoji,
            discord_channel_id, discord_channel_alt, discord_channel_cc, discord_channel_cdx,
            preferred_intake_node_labels, provider_channels, description, system_prompt
         )
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, COALESCE($10, '[]'::JSONB), $11, $12, $13)
         ON CONFLICT (id) DO UPDATE
         SET name = EXCLUDED.name,
             name_ko = EXCLUDED.name_ko,
             provider = EXCLUDED.provider,
             avatar_emoji = EXCLUDED.avatar_emoji,
             discord_channel_id = EXCLUDED.discord_channel_id,
             discord_channel_alt = EXCLUDED.discord_channel_alt,
             discord_channel_cc = EXCLUDED.discord_channel_cc,
             discord_channel_cdx = EXCLUDED.discord_channel_cdx,
             provider_channels = EXCLUDED.provider_channels,
             preferred_intake_node_labels =
                 COALESCE($10, agents.preferred_intake_node_labels),
             description = COALESCE(EXCLUDED.description, agents.description),
             system_prompt = COALESCE(EXCLUDED.system_prompt, agents.system_prompt),
             updated_at = CASE WHEN $14 THEN NOW() ELSE agents.updated_at END
         WHERE NOT $15",
    )
    .bind(agent.id)
    .bind(agent.name)
    .bind(agent.name_ko)
    .bind(agent.provider)
    .bind(agent.avatar_emoji)
    .bind(&agent.channels.id)
    .bind(&agent.channels.alt)
    .bind(&agent.channels.cc)
    .bind(&agent.channels.cdx)
    .bind(&agent.preferred_intake_node_labels)
    .bind(&agent.provider_channels)
    .bind(description)
    .bind(prompt)
    .bind(matches!(write, DefinitionWrite::Onboard { .. }))
    .bind(matches!(write, DefinitionWrite::Create))
    .execute(&mut *connection)
    .await
    .map(|result| result.rows_affected() == 1)
    .map_err(|error| format!("upsert postgres agent {}: {error}", agent.id))?;
    if written
        && let Some(before) = prior
        && let Some(old) = before
            .configured_provider_kind()
            .filter(ProviderKind::is_supported)
        && let Some(target) =
            ProviderKind::from_str(agent.provider).filter(ProviderKind::is_supported)
        && (old != target || matches!(write, DefinitionWrite::SetProvider))
        && let Some(channel) = before.sole_channel()
        && let Ok(id) = channel.parse::<u64>()
        && id > 0
        && let Some(after) = load_agent_channel_bindings_on(&mut *connection, agent.id)
            .await
            .map_err(|e| e.to_string())?
        && after.sole_channel() == Some(channel)
    {
        change_channel_default(connection, id, old, target)
            .await
            .map_err(|e| e.to_string())?;
    }
    Ok(written)
}

async fn change_channel_default(
    db: &mut PgConnection,
    id: u64,
    old: ProviderKind,
    target: ProviderKind,
) -> Result<()> {
    set_default_selection(db, id, None, &old, &target).await?;
    if old != target
        && !crate::config_live_reload::current()
            .is_some_and(|config| config.discord.channel_ai_switch)
    {
        let threads: Vec<String> = sqlx::query_scalar(
            "SELECT scope_key FROM kv_meta WHERE setting_name='channel_ai'
             AND (CASE WHEN setting_name='channel_ai' THEN value::jsonb END)->>'parent' = $1
             ORDER BY scope_key",
        )
        .bind(id.to_string())
        .fetch_all(&mut *db)
        .await?;
        for thread in threads {
            if let Ok(child) = thread.parse::<u64>()
                && child != id
                && child != 0
            {
                set_default_selection(db, child, Some(id), &old, &target).await?;
            }
        }
    }
    Ok(())
}

async fn set_default_selection(
    db: &mut PgConnection,
    id: u64,
    parent: Option<u64>,
    old: &ProviderKind,
    target: &ProviderKind,
) -> Result<()> {
    let key = id.to_string();
    let address = Setting("channel_ai", &key);
    let saved = address.lock_preference(db).await?;
    let mut state: Value = serde_json::from_str(saved.as_deref().unwrap_or("{}"))?;
    if let Some(parent) = parent
        && (state["parent"].as_u64() != Some(parent)
            || crate::db::dispatched_sessions::hosted_execution::external::thread_is_external_pg(
                &mut *db, &key,
            )
            .await?)
    {
        return Ok(());
    }
    let selected = selection_from(&state)?;
    let current = selected.as_ref().map_or(old, |s| &s.0);
    if current != target {
        choose_channel_ai(&mut state, current, target);
        address.put(&mut *db, &state.to_string(), true).await?;
        wake_switch_receiver(db, id).await?;
    }
    Ok(())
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
    fn provider_channels_refuse_ambiguous_owners_and_retired_keys() {
        let mut bindings = AgentChannelBindings {
            discord_channel_cc: Some("101".into()),
            provider_channels: BTreeMap::from([
                ("antigravity".into(), " 103 ".into()),
                ("gemini".into(), "104".into()),
                ("codex".into(), " ".into()),
            ]),
            ..Default::default()
        };
        let agy = ProviderKind::Antigravity;
        assert_eq!(bindings.all_channels(), ["101", "103"]);
        assert_eq!(
            bindings.provider_specific_channel(&agy).as_deref(),
            Some("103")
        );
        assert_eq!(
            bindings
                .channel_for_provider(Some("antigravity"))
                .as_deref(),
            Some("103")
        );
        assert_eq!(bindings.provider_for_channel(|c| c == "103"), Some(agy));
        bindings
            .provider_channels
            .insert("codex".into(), "103".into());
        assert_eq!(bindings.provider_for_channel(|c| c == "103"), None);
        bindings.discord_channel_cc = Some("103".into());
        bindings.provider_channels.remove("codex");
        assert_eq!(bindings.provider_for_channel(|c| c == "103"), None);
    }

    #[tokio::test]
    async fn only_one_bound_channel_can_switch_and_retain_an_ai_pg() -> Result<()> {
        use ProviderKind::{Claude, Codex};
        let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        insert_agent_channels_for_tests(&pool, "pair", Some("101"), Some("102")).await;
        insert_agent_channels_for_tests(&pool, "solo", Some("103"), None).await;
        for (channel, expected, other) in [(101, Claude, Codex), (102, Codex, Claude)] {
            assert_eq!(
                channel_ai(&pool, channel, channel, &other, None).await?,
                expected
            );
            assert!(
                channel_ai(&pool, channel, channel, &expected, Some(&other))
                    .await
                    .is_err()
            );
            assert!(
                channel_ai(&pool, channel + 100, channel, &expected, Some(&other))
                    .await
                    .is_err()
            );
        }
        channel_ai(&pool, 103, 103, &Claude, Some(&Codex)).await?;
        let pending = load_agent_channel_bindings_pg(&pool, "solo")
            .await?
            .unwrap();
        assert_eq!(pending.previous, Some(Claude));
        assert_eq!(pending.selected, Some(Codex));
        finish_switch(&pool, 103, &Claude, &Codex).await?;
        let bound = load_agent_channel_bindings_pg(&pool, "solo")
            .await?
            .unwrap();
        assert_eq!(bound.previous, None);
        assert_eq!(bound.provider.as_deref(), Some("claude"));
        assert_eq!(bound.discord_channel_cc.as_deref(), Some("103"));
        assert_eq!(
            bound.configured_provider_for_channel(|id| id == "103"),
            Some(Claude)
        );
        assert_eq!(bound.bound_parent_channel(&Claude).as_deref(), Some("103"));
        assert_eq!(bound.resolved_primary_provider_kind(), Some(Codex));
        assert_eq!(bound.provider_for_channel(|c| c == "103"), Some(Codex));
        assert_eq!(bound.primary_channel().as_deref(), Some("103"));
        let all = load_all_agent_channel_bindings_pg(&pool).await?;
        assert_eq!(all["solo"], bound);
        assert_eq!(
            all["pair"].provider_for_channel(|c| c == "101"),
            Some(Claude)
        );
        assert_eq!(channel_owners_on(&pool, 103).await?, [bound]);
        let listed = crate::db::agent_read::load_agent_row(&pool, "solo")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            sqlx::Row::try_get::<String, _>(&listed, "provider")?,
            "claude"
        );
        assert_eq!(
            sqlx::Row::try_get::<String, _>(&listed, "cli_provider")?,
            "codex"
        );
        let status =
            crate::db::dispatched_sessions::load_agent_status_payload_pg(&pool, "solo", "absent")
                .await
                .unwrap()
                .unwrap();
        assert_eq!(status["cli_provider"], "codex");
        assert_eq!(channel_ai(&pool, 103, 103, &Claude, None).await?, Codex);
        assert_eq!(channel_ai(&pool, 203, 103, &Claude, None).await?, Codex);
        channel_ai(&pool, 103, 103, &Codex, Some(&Claude)).await?;
        finish_switch(&pool, 103, &Codex, &Claude).await?;
        assert_eq!(channel_ai(&pool, 103, 103, &Claude, None).await?, Claude);
        assert_eq!(
            load_agent_channel_bindings_pg(&pool, "solo")
                .await?
                .unwrap()
                .resolved_primary_provider_kind(),
            Some(Claude)
        );
        insert_agent_channels_for_tests(&pool, "shared", Some("101"), None).await;
        assert_eq!(channel_ai(&pool, 101, 101, &Claude, None).await?, Claude);
        assert!(
            channel_ai(&pool, 101, 101, &Claude, Some(&Codex))
                .await
                .is_err()
        );
        pool.close().await;
        db.drop().await;
        Ok(())
    }

    #[tokio::test]
    async fn provider_channels_antigravity_binding_pg() {
        let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let agent = "multi-provider";
        insert_agent_channels_for_tests(&pool, agent, Some("101"), Some("102")).await;
        sqlx::query("UPDATE agents SET provider_channels = $1 WHERE id = $2")
            .bind(serde_json::json!({"claude":"101","codex":"102","antigravity":" 103 "}))
            .bind(agent)
            .execute(&pool)
            .await
            .unwrap();
        let bindings = load_agent_channel_bindings_pg(&pool, agent)
            .await
            .unwrap()
            .unwrap();
        let all = load_all_agent_channel_bindings_pg(&pool).await.unwrap();
        pool.close().await;
        db.drop().await;
        assert_eq!(bindings, all[agent]);
        let mut channels = bindings.all_channels();
        channels.sort();
        assert_eq!(channels, ["101", "102", "103"]);
        let agy = ProviderKind::Antigravity;
        assert_eq!(
            bindings.provider_specific_channel(&agy).as_deref(),
            Some("103")
        );
        assert_eq!(bindings.provider_for_channel(|id| id == "103"), Some(agy));
        assert_eq!(
            bindings
                .channel_for_provider(Some("antigravity"))
                .as_deref(),
            Some("103")
        );
    }
}

use crate::db::postgres::shared_config::Setting;

pub fn channel_switchable(owners: &[AgentChannelBindings]) -> Option<bool> {
    match owners {
        [] => None,
        [owner] => Some(owner.sole_channel().is_some()),
        _ => Some(false),
    }
}

pub async fn channel_owners_on<'e>(
    db: impl sqlx::PgExecutor<'e>,
    parent: u64,
) -> Result<Vec<AgentChannelBindings>> {
    let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT * FROM {CHANNEL_AGENTS_SQL}"
    )))
    .bind(parent.to_string())
    .fetch_all(db)
    .await?;
    Ok(rows
        .iter()
        .map(AgentChannelBindings::from_row)
        .collect::<Result<_, _>>()?)
}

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
    let owners = channel_owners_on(&mut *tx, parent).await?;
    let fixed = channel_switchable(&owners) == Some(false);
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
    let mut reset = false;
    if fixed {
        anyhow::ensure!(
            change.is_none(),
            "여러 채널을 쓰는 에이전트는 AI를 바꿀 수 없어요."
        );
        let key = parent.to_string();
        let provider = match owners.as_slice() {
            [owner] => owner.provider_for_channel(|id| id == key),
            _ => None,
        }
        .unwrap_or_else(|| initial.clone());
        reset = state["provider"] != provider.as_str() || !state["previous"].is_null();
        state["provider"] = provider.as_str().into();
        state["previous"] = Value::Null;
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
    if change.is_some() || missing || reset || remember_parent || earlier {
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

macro_rules! agent_ai_join {
    () => {
        " LEFT JOIN LATERAL (
            SELECT CASE WHEN k.setting_name='channel_ai' THEN k.value::jsonb->>'provider' END AS provider,
                   CASE WHEN k.setting_name='channel_ai' THEN k.value::jsonb->>'previous' END AS previous_provider
            FROM kv_meta k
            WHERE k.setting_name='channel_ai' AND k.scope_key=(
                SELECT min(id) FROM (
                    SELECT btrim(unnest(ARRAY[a.discord_channel_id, a.discord_channel_alt,
                                             a.discord_channel_cc, a.discord_channel_cdx])) AS id
                    UNION ALL
                    SELECT btrim(value) FROM jsonb_each_text(
                        CASE jsonb_typeof(a.provider_channels) WHEN 'object' THEN a.provider_channels END)
                    WHERE key IN ('claude','codex','antigravity')
                ) ids WHERE id <> '' HAVING count(DISTINCT id)=1
            )
        ) choice ON choice.provider IN ('claude','codex','antigravity') "
    };
}
pub(crate) use agent_ai_join;

macro_rules! agent_bindings_sql {
    () => {
        concat!(
            "SELECT a.id, a.execution_requirements, a.default_execution_node_id, a.preferred_intake_node_labels,
                    a.provider, a.provider_channels, a.discord_channel_id, a.discord_channel_alt,
                    a.discord_channel_cc, a.discord_channel_cdx, choice.provider AS selected, choice.previous_provider
               FROM agents a ",
            agent_ai_join!()
        )
    };
}

pub const CHANNEL_AGENTS_SQL: &str = concat!("(SELECT agents.*, COALESCE(selected, mapped.provider) AS mapped_provider,
            COALESCE(selected, mapped.provider,
                     CASE WHEN $1 IN (discord_channel_cc, discord_channel_id) THEN 'claude'
                          WHEN $1 IN (discord_channel_cdx, discord_channel_alt) THEN 'codex'
                     END) AS channel_provider
       FROM (", agent_bindings_sql!(), ") agents
      CROSS JOIN LATERAL (
            SELECT count(*) > 0 AS bound, CASE WHEN count(*) = 1 THEN min(key) END AS provider
              FROM jsonb_each_text(CASE jsonb_typeof(provider_channels) WHEN 'object' THEN provider_channels END)
             WHERE btrim(value) = $1
            ) mapped
      WHERE mapped.bound
         OR $1 IN (discord_channel_id, discord_channel_alt, discord_channel_cc, discord_channel_cdx)
     ) channel_agents");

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
    let row = sqlx::query(concat!(agent_bindings_sql!(), " WHERE a.id = $1"))
        .bind(agent_id)
        .fetch_optional(executor)
        .await?;

    row.as_ref().map(AgentChannelBindings::from_row).transpose()
}

pub async fn load_all_agent_channel_bindings_pg(
    pool: &PgPool,
) -> Result<BTreeMap<String, AgentChannelBindings>, sqlx::Error> {
    let rows = sqlx::query(agent_bindings_sql!()).fetch_all(pool).await?;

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
        .and_then(|bindings| bindings.channel_for_provider(provider)))
}

#[cfg(any(test, feature = "test-support"))]
pub async fn insert_agent_channels_for_tests(
    pool: &PgPool,
    agent_id: &str,
    cc: Option<&str>,
    cdx: Option<&str>,
) {
    sqlx::query(
        "INSERT INTO agents (id, name, provider, discord_channel_cc, discord_channel_cdx)
         VALUES ($1, $1, 'claude', $2, $3)",
    )
    .bind(agent_id)
    .bind(cc)
    .bind(cdx)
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
