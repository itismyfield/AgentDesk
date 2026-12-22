use std::collections::BTreeMap;

use anyhow::Result;
use sqlx::{PgPool, Row as SqlxRow};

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

    /// A configured provider that was removed; it must not fall back to the default provider.
    pub(crate) fn retired_provider(&self) -> Option<&'static str> {
        self.provider
            .as_deref()
            .and_then(crate::domain::provider::retired_provider_id)
    }

    pub(crate) fn resolved_primary_provider_kind_with_provider(
        &self,
        primary: Option<ProviderKind>,
    ) -> Option<ProviderKind> {
        let configured_provider = primary?;
        if self
            .provider_specific_channel(&configured_provider)
            .is_some()
        {
            return Some(configured_provider);
        }

        configured_provider
            .preferred_counterparts()
            .into_iter()
            .find(|provider| self.provider_specific_channel(provider).is_some())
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
                let primary = self.legacy_primary_channel()?;
                let explicit_claude = normalized_channel(self.discord_channel_cc.clone());
                if explicit_claude.as_deref() == Some(primary.as_str()) {
                    None
                } else {
                    Some(primary)
                }
            }
            _ => None,
        }
    }

    pub(crate) fn primary_channel_with_provider(
        &self,
        primary: Option<ProviderKind>,
    ) -> Option<String> {
        if let Some(primary_provider) = self.resolved_primary_provider_kind_with_provider(primary) {
            if let Some(channel) = self.provider_specific_channel(&primary_provider) {
                return Some(channel);
            }
        }
        self.legacy_primary_channel()
            .or_else(|| self.codex_channel())
            .or_else(|| self.claude_channel())
    }

    pub(crate) fn counter_model_channel_with_provider(
        &self,
        primary: Option<ProviderKind>,
    ) -> Option<String> {
        self.resolved_primary_provider_kind_with_provider(primary)
            .and_then(|provider| {
                let primary_channel = self.provider_specific_channel(&provider)?;
                provider
                    .preferred_counterparts()
                    .into_iter()
                    .find_map(|counterpart| self.provider_specific_channel(&counterpart))
                    .filter(|channel| channel != &primary_channel)
            })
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
        normalized_channel(self.discord_channel_cc.clone())
            .or_else(|| normalized_channel(self.discord_channel_id.clone()))
    }

    fn codex_channel(&self) -> Option<String> {
        normalized_channel(self.discord_channel_cdx.clone())
            .or_else(|| normalized_channel(self.discord_channel_alt.clone()))
            // A Codex agent may be bound only via the legacy primary channel
            // (discord_channel_id) without an explicit cdx/alt mailbox. Treat
            // that primary channel as Codex-owned so provider resolution keeps
            // Codex instead of falling back to the Claude counterpart, which
            // would reserve a Claude turn on a Codex mailbox (P1, #3556).
            .or_else(|| {
                (self.configured_provider_kind() == Some(ProviderKind::Codex)
                    && normalized_channel(self.discord_channel_cc.clone()).is_none())
                .then(|| self.legacy_primary_channel())
                .flatten()
            })
    }

    fn legacy_primary_channel(&self) -> Option<String> {
        normalized_channel(self.discord_channel_id.clone())
            .or_else(|| normalized_channel(self.discord_channel_cc.clone()))
    }
}

impl AgentChannelBindings {
    fn primary_provider_kind(&self) -> Option<ProviderKind> {
        if self.retired_provider().is_some() {
            return None;
        }
        self.configured_provider_kind()
            .or_else(ProviderKind::default_channel_provider)
    }

    pub fn resolved_primary_provider_kind(&self) -> Option<ProviderKind> {
        self.resolved_primary_provider_kind_with_provider(self.primary_provider_kind())
    }

    pub fn primary_channel(&self) -> Option<String> {
        self.primary_channel_with_provider(self.primary_provider_kind())
    }

    pub fn counter_model_channel(&self) -> Option<String> {
        self.counter_model_channel_with_provider(self.primary_provider_kind())
    }

    /// Explicit provider columns win over the legacy primary channel.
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

#[cfg(test)]
mod tests {
    use super::*;

    impl AgentChannelBindings {
        /// The provider a claimed run launches with; a retired provider is refused with its reason.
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
        // A Codex agent bound only via discord_channel_id (no cdx/alt) must
        // resolve to Codex, not slide to the Claude counterpart aliasing the
        // same primary channel (#3556 P1 handoff fallback bug).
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
        // Config import can mirror channels.claude into both the legacy primary
        // and explicit cc column for a Codex-configured row with no Codex
        // mailbox. That explicit cc-only shape must remain Claude-owned.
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

fn normalized_channel(value: Option<String>) -> Option<String> {
    value
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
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

/// Seeds a Claude-primary agent row with the given cc/cdx channel bindings.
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

pub async fn resolve_agent_id_from_channel_id_with_pg(
    pool: &PgPool,
    channel_id: &str,
) -> Option<String> {
    sqlx::query(
        "SELECT id FROM agents
         WHERE discord_channel_id = $1
            OR discord_channel_alt = $1
            OR discord_channel_cc = $1
            OR discord_channel_cdx = $1
         LIMIT 1",
    )
    .bind(channel_id)
    .fetch_optional(pool)
    .await
    .ok()
    .flatten()
    .and_then(|row| row.try_get::<String, _>("id").ok())
}

pub async fn resolve_existing_agent_id_with_pg(pool: &PgPool, agent_id: &str) -> Option<String> {
    sqlx::query("SELECT id FROM agents WHERE id = $1 LIMIT 1")
        .bind(agent_id)
        .fetch_optional(pool)
        .await
        .ok()
        .flatten()
        .and_then(|row| row.try_get::<String, _>("id").ok())
}
