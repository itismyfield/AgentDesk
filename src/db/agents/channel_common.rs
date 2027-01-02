use std::collections::BTreeMap;

use anyhow::Result;
use serde_json::Value;
use sqlx::{PgPool, Row};

use crate::db::{normalized_opt, postgres::shared_config::Setting};
use crate::domain::provider::ProviderKind;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AgentChannelBindings {
    pub agent_id: String,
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
    pub fn configured_provider_kind(&self) -> Option<ProviderKind> {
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

    pub fn switchable_channel(&self) -> Option<&str> {
        (channel_switchable(std::slice::from_ref(self), None) == Some(true))
            .then(|| self.channel_values().next())?
    }

    pub fn bound_parent_channel(&self, provider: &ProviderKind) -> Option<String> {
        if provider.is_supported()
            && let Some(channel) = self.switchable_channel()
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

    pub(in crate::db) fn channel_values(&self) -> impl Iterator<Item = &str> {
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
        if self.selected.is_some()
            && let Some(channel) = self.switchable_channel()
        {
            return Some(channel.to_owned());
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
            && self.switchable_channel().is_some_and(&matches)
        {
            return Some(requested.clone());
        }
        self.provider_for_channel(matches)
    }

    pub fn provider_for_channel(&self, matches: impl Fn(&str) -> bool) -> Option<ProviderKind> {
        if let Some(selected) = self.previous.as_ref().or(self.selected.as_ref())
            && self.switchable_channel().is_some_and(&matches)
        {
            return Some(selected.clone());
        }
        self.configured_provider_for_channel(matches)
    }

    pub fn configured_provider_for_channel(
        &self,
        matches: impl Fn(&str) -> bool,
    ) -> Option<ProviderKind> {
        self.provider_for_binding(matches, || self.primary_provider_kind())
    }

    fn provider_for_binding(
        &self,
        matches: impl Fn(&str) -> bool,
        default: impl FnOnce() -> Option<ProviderKind>,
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
                .and_then(|_| default())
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
            agent_id: row.try_get("id")?,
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

pub fn channel_switchable(
    owners: &[AgentChannelBindings],
    config: Option<&crate::config::Config>,
) -> Option<bool> {
    let live = crate::config_live_reload::current();
    let enabled = config
        .or(live.as_deref())
        .map_or(&[][..], |c| c.discord.channel_ai_switch.as_slice());
    match owners {
        [] => enabled.is_empty().then_some(false),
        [owner] if enabled.contains(&owner.agent_id) => {
            let mut channels = owner.channel_values();
            Some(
                channels
                    .next()
                    .is_some_and(|first| channels.all(|id| id == first)),
            )
        }
        _ => Some(false),
    }
}

pub(super) fn fixed_channel_provider(
    owners: &[AgentChannelBindings],
    parent: u64,
    initial: &ProviderKind,
) -> Option<ProviderKind> {
    (channel_switchable(owners, None) == Some(false))
        .then(|| bound_provider(owners, parent).unwrap_or_else(|| initial.clone()))
}

pub(super) fn bound_provider(owners: &[AgentChannelBindings], parent: u64) -> Option<ProviderKind> {
    let key = parent.to_string();
    match owners {
        [owner] => owner.provider_for_binding(|id| id == key, || None),
        _ => None,
    }
}

pub async fn channel_owners_on<'e>(
    db: impl sqlx::PgExecutor<'e>,
    parent: u64,
) -> Result<Vec<AgentChannelBindings>> {
    Ok(channel_owner_rows(db, parent)
        .await?
        .iter()
        .map(AgentChannelBindings::from_row)
        .collect::<Result<_, _>>()?)
}

pub(super) async fn channel_owner_rows<'e>(
    db: impl sqlx::PgExecutor<'e>,
    parent: u64,
) -> sqlx::Result<Vec<sqlx::postgres::PgRow>> {
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT * FROM {CHANNEL_AGENTS_SQL}"
    )))
    .bind(parent.to_string())
    .fetch_all(db)
    .await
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

pub(super) fn preserve_stored_floor(state: &Value, requested: u64) -> u64 {
    if state["floor_from_input"] == true {
        requested
    } else {
        requested.max(channel_history_floor(state).unwrap_or_default())
    }
}

pub(super) async fn open_channel_session(
    db: impl sqlx::PgExecutor<'_>,
    id: u64,
    provider: Option<&str>,
) -> sqlx::Result<bool> {
    sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM sessions WHERE ($2::text IS NULL OR provider=$2) AND COALESCE(NULLIF(thread_channel_id,''),channel_id)=$1 AND closed_at IS NULL
        AND (NULLIF(BTRIM(claude_session_id),'') IS NOT NULL OR NULLIF(BTRIM(raw_provider_session_id),'') IS NOT NULL
        OR status IN ('working','turn_active','awaiting_bg')
        OR (hosted_execution IS NOT NULL AND hosted_execution->>'state' IS DISTINCT FROM 'retired')))")
        .bind(id.to_string()).bind(provider).fetch_one(db).await
}

pub async fn channel_snapshot(pool: &PgPool, channel: u64) -> Result<Value> {
    let raw = Setting("channel_ai", &channel.to_string())
        .read(pool)
        .await?;
    Ok(serde_json::from_str(raw.as_deref().unwrap_or("{}"))?)
}

pub(super) fn choose_channel_ai(state: &mut Value, current: &ProviderKind, target: &ProviderKind) {
    if target != current {
        if let Some(reader) = state["read"].get_mut(current.as_str()) {
            reader["pending"] = Value::Null;
        }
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

pub(super) fn channel_provider(state: &Value, key: &str) -> Option<ProviderKind> {
    state[key]
        .as_str()
        .and_then(ProviderKind::from_str)
        .filter(ProviderKind::is_supported)
}
