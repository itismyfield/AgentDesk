use std::collections::BTreeMap;

use anyhow::Result;
use sqlx::{PgConnection, PgPool, Row as SqlxRow};

use crate::db::normalized_opt;
use crate::domain::provider::ProviderKind;
use crate::services::provider::ProviderRuntimeExt;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AgentChannelBindings {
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

    pub fn bound_parent_channel(&self, provider: &ProviderKind) -> Option<String> {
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

    pub fn all_channels(&self) -> Vec<String> {
        let mut channels = Vec::new();
        for channel in [
            self.discord_channel_id.as_deref(),
            self.discord_channel_alt.as_deref(),
            self.discord_channel_cc.as_deref(),
            self.discord_channel_cdx.as_deref(),
        ]
        .into_iter()
        .flatten()
        .map(str::trim)
        .chain(self.mapped_channels().map(|(_, channel)| channel))
        {
            if !channel.is_empty() && !channels.iter().any(|prior| prior == channel) {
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
            .or_else(ProviderKind::default_channel_provider)
    }

    pub fn resolved_primary_provider_kind(&self) -> Option<ProviderKind> {
        let configured = self.primary_provider_kind()?;
        let counterparts = configured.preferred_counterparts();
        std::iter::once(configured)
            .chain(counterparts)
            .find(|provider| self.provider_specific_channel(provider).is_some())
    }

    pub fn primary_channel(&self) -> Option<String> {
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

    pub fn provider_for_channel(&self, matches: impl Fn(&str) -> bool) -> Option<ProviderKind> {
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

    pub(crate) fn from_row(row: &sqlx::postgres::PgRow) -> Result<Self, sqlx::Error> {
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
        Ok(Self {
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

fn non_blank(value: Option<String>) -> Option<String> {
    value
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

impl AgentChannelColumns {
    pub fn mirrored(
        id: Option<String>,
        alt: Option<String>,
        cc: Option<String>,
        cdx: Option<String>,
    ) -> Self {
        let cc = non_blank(cc).or_else(|| non_blank(id));
        let cdx = non_blank(cdx).or_else(|| non_blank(alt));
        Self {
            id: cc.clone(),
            alt: cdx.clone(),
            cc,
            cdx,
        }
    }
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

pub(crate) async fn store_agent_definition_pg(
    connection: &mut PgConnection,
    agent: &AgentDefinition<'_>,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO agents (
            id, name, name_ko, provider, avatar_emoji,
            discord_channel_id, discord_channel_alt, discord_channel_cc, discord_channel_cdx,
            preferred_intake_node_labels, provider_channels
         )
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, COALESCE($10, '[]'::JSONB), $11)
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
                 COALESCE($10, agents.preferred_intake_node_labels)",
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
    .execute(connection)
    .await
    .map(drop)
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct AgentPatch {
    pub name: Option<String>,
    pub name_ko: Option<String>,
    pub provider: Option<String>,
    pub avatar_emoji: Option<String>,
    pub sprite_number: Option<i64>,
    pub status: Option<String>,
    pub description: Option<String>,
    pub system_prompt: Option<String>,
    pub channels: Option<AgentChannelColumns>,
}

pub async fn patch_agent_pg(
    connection: &mut PgConnection,
    id: &str,
    patch: &AgentPatch,
) -> Result<bool, sqlx::Error> {
    let channels = patch.channels.as_ref();
    let column = |pick: fn(&AgentChannelColumns) -> &Option<String>| {
        channels.and_then(|c| pick(c).as_deref())
    };
    let updated = sqlx::query(
        "UPDATE agents SET
             name = COALESCE($2, name),
             name_ko = COALESCE($3, name_ko),
             provider = COALESCE($4, provider),
             avatar_emoji = COALESCE($5, avatar_emoji),
             sprite_number = COALESCE($6::BIGINT, sprite_number),
             status = COALESCE($7, status),
             description = COALESCE($8, description),
             system_prompt = COALESCE($9, system_prompt),
             discord_channel_id = CASE WHEN $10::BOOLEAN THEN $11 ELSE discord_channel_id END,
             discord_channel_alt = CASE WHEN $10::BOOLEAN THEN $12 ELSE discord_channel_alt END,
             discord_channel_cc = CASE WHEN $10::BOOLEAN THEN $13 ELSE discord_channel_cc END,
             discord_channel_cdx = CASE WHEN $10::BOOLEAN THEN $14 ELSE discord_channel_cdx END,
             updated_at = NOW()
          WHERE id = $1",
    )
    .bind(id)
    .bind(&patch.name)
    .bind(&patch.name_ko)
    .bind(&patch.provider)
    .bind(&patch.avatar_emoji)
    .bind(patch.sprite_number)
    .bind(&patch.status)
    .bind(&patch.description)
    .bind(&patch.system_prompt)
    .bind(channels.is_some())
    .bind(column(|c| &c.id))
    .bind(column(|c| &c.alt))
    .bind(column(|c| &c.cc))
    .bind(column(|c| &c.cdx))
    .execute(connection)
    .await?;
    Ok(updated.rows_affected() > 0)
}

pub struct OnboardedAgent<'a> {
    pub id: &'a str,
    pub provider: &'a str,
    pub channel_id: &'a str,
    pub description: Option<&'a str>,
    pub system_prompt: Option<&'a str>,
    pub new_status: &'a str,
}

pub async fn store_onboarded_agent_pg(
    connection: &mut PgConnection,
    agent: &OnboardedAgent<'_>,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO agents (id, name, provider, discord_channel_id, description, system_prompt, status)
         VALUES ($1, $1, $2, $3, $4, $5, $6)
         ON CONFLICT (id) DO UPDATE SET
           provider = EXCLUDED.provider,
           discord_channel_id = EXCLUDED.discord_channel_id,
           description = COALESCE(EXCLUDED.description, agents.description),
           system_prompt = COALESCE(EXCLUDED.system_prompt, agents.system_prompt),
           updated_at = NOW()",
    )
    .bind(agent.id)
    .bind(agent.provider)
    .bind(agent.channel_id)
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

    impl AgentChannelBindings {
        fn require_primary_provider(&self, agent_id: &str) -> anyhow::Result<ProviderKind> {
            self.resolved_primary_provider_kind()
                .ok_or_else(|| match self.retired_provider() {
                    Some(retired) => anyhow::anyhow!(
                        "agent {agent_id} provider '{retired}' is retired; its binding does not run"
                    ),
                    None => anyhow::anyhow!("agent {agent_id} primary provider is not configured"),
                })
        }
    }

    fn binding(provider: &str, primary_channel: &str) -> AgentChannelBindings {
        AgentChannelBindings {
            provider: Some(provider.to_string()),
            discord_channel_id: Some(primary_channel.to_string()),
            ..AgentChannelBindings::default()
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

    #[test]
    fn retired_gemini_binding_is_refused_with_reason_instead_of_default_provider() {
        for id in ["gemini", "grok", "opencode", "qwen"] {
            let bindings = binding(id, "1470000000000000001");

            assert_eq!(bindings.resolved_primary_provider_kind(), None);
            let error = bindings.require_primary_provider("old-agent").unwrap_err();
            assert_eq!(
                error.to_string(),
                format!("agent old-agent provider '{id}' is retired; its binding does not run")
            );
        }
    }

    #[test]
    fn resolved_primary_provider_keeps_codex_for_primary_only_binding() {
        let bindings = binding("codex", "1470000000000000005");

        assert_eq!(
            bindings.resolved_primary_provider_kind(),
            Some(ProviderKind::Codex)
        );
        assert_eq!(
            bindings.primary_channel().as_deref(),
            Some("1470000000000000005")
        );
    }

    #[test]
    fn resolved_primary_provider_keeps_codex_cc_only_binding_on_claude() {
        let bindings = AgentChannelBindings {
            provider: Some("codex".to_string()),
            discord_channel_id: Some("1470000000000000006".to_string()),
            discord_channel_cc: Some("1470000000000000006".to_string()),
            ..AgentChannelBindings::default()
        };

        assert_eq!(
            bindings.resolved_primary_provider_kind(),
            Some(ProviderKind::Claude)
        );
        assert_eq!(
            bindings.primary_channel().as_deref(),
            Some("1470000000000000006")
        );
    }

    #[test]
    fn retired_gemini_binding_does_not_fall_back_to_its_claude_counterpart() {
        let bindings = AgentChannelBindings {
            provider: Some("gemini".to_string()),
            discord_channel_id: Some("1470000000000000003".to_string()),
            discord_channel_cc: Some("1470000000000000003".to_string()),
            ..AgentChannelBindings::default()
        };

        assert_eq!(bindings.resolved_primary_provider_kind(), None);
    }
}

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
        "SELECT provider, provider_channels, discord_channel_id, discord_channel_alt, discord_channel_cc, discord_channel_cdx
         FROM agents
         WHERE id = $1",
    )
    .bind(agent_id)
    .fetch_optional(executor)
    .await?;

    row.as_ref().map(AgentChannelBindings::from_row).transpose()
}

pub async fn load_all_agent_channel_bindings_pg(
    pool: &PgPool,
) -> Result<BTreeMap<String, AgentChannelBindings>, sqlx::Error> {
    let rows = sqlx::query(
        "SELECT id, provider, provider_channels, discord_channel_id, discord_channel_alt, discord_channel_cc, discord_channel_cdx
         FROM agents",
    )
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
    sqlx::query_scalar("SELECT id FROM agents WHERE id = $1 LIMIT 1")
        .bind(agent_id)
        .fetch_optional(pool)
        .await
        .ok()
        .flatten()
}
