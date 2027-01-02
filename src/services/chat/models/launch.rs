use super::{
    SOURCE_PROVIDER_DEFAULT, SOURCE_ROLE_MAP, SOURCE_RUNTIME_OVERRIDE, effort::LEVELS,
    effort_capability::for_model, is_default_picker_value,
};
use crate::domain::ids::ChannelId;
use crate::domain::provider::ProviderKind;
use crate::services::channel_roles::config_projection::inherited_settings_parent;
use crate::services::chat::{
    SharedData,
    actions::session_owner::remote_clear_owner,
    e2e_channels::is_e2e_channel,
    settings::{RoleBinding, SettingsChannel, resolve_role_binding},
    status::ChannelSettingsView,
};
use crate::services::routines::discord_port::forward_receipt;
use std::sync::Arc;

pub fn same_model_override(current: Option<&str>, next: Option<&str>) -> bool {
    match (current, next) {
        (None, None) => true,
        (Some(lhs), Some(rhs)) => lhs.eq_ignore_ascii_case(rhs),
        _ => false,
    }
}

fn model_grade<'a>(provider: &ProviderKind, model: Option<&'a str>) -> Option<&'a str> {
    model
        .filter(|_| *provider == ProviderKind::Antigravity)
        .and_then(crate::services::agy_acp::effort_suffix)
}

pub fn replaces_own_effort(
    provider: &ProviderKind,
    next_override: Option<&str>,
    has_own_effort: bool,
) -> bool {
    has_own_effort && model_grade(provider, next_override).is_some()
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EffectiveModelSnapshot {
    pub override_model: Option<String>,
    pub effective: String,
    pub source: &'static str,
    pub default_model: String,
    pub default_source: &'static str,
    has_own_effort: bool,
}

impl EffectiveModelSnapshot {
    pub fn replaces_own_effort(
        &self,
        provider: &ProviderKind,
        pending_model: Option<&str>,
    ) -> bool {
        replaces_own_effort(provider, pending_model, self.has_own_effort)
    }

    pub fn can_save(&self, provider: &ProviderKind, pending_model: Option<&str>) -> bool {
        model_picker_pending_to_override(pending_model).is_some_and(|next| {
            self.replaces_own_effort(provider, next.as_deref())
                || !same_model_override(self.override_model.as_deref(), next.as_deref())
        })
    }
}

pub async fn inherited_overrides(
    shared: &SharedData,
    channel: ChannelId,
) -> (Option<String>, Option<String>) {
    let provider = &shared.provider;
    let read = async {
        let parent = inherited_settings_parent(channel).map(|(parent, _)| parent);
        let Some(parent) = parent.filter(|parent| !is_e2e_channel(*parent)) else {
            return Ok((None, None));
        };
        if let Some(pool) = &shared.pg_pool
            && let Some(node) = remote_clear_owner(shared, pool, provider, parent).await?
        {
            let path = format!("/api/channels/{parent}/settings");
            let view: ChannelSettingsView = forward_receipt(pool, &node, &path).await?;
            anyhow::ensure!(
                view.provider == provider.as_str(),
                "parent provider differs"
            );
            return Ok((view.model, view.effort));
        }
        shared.check_settings_owner(provider, parent).await?;
        Ok(channel_overrides(shared, parent).await)
    };
    read.await.unwrap_or_else(|error: anyhow::Error| {
        tracing::warn!(%channel, %error, "parent settings unread");
        (None, None)
    })
}

pub fn model_for_write(
    provider: &ProviderKind,
    channel: ChannelId,
    channel_name: Option<&str>,
    saved: Option<&str>,
) -> Option<String> {
    let role = resolve_role_binding(&SettingsChannel::of(channel, channel_name))
        .filter(|binding| binding.provider.as_ref().is_none_or(|p| p == provider))
        .and_then(|binding| binding.model);
    let (model, source) = resolve_effective_model(saved, role.as_deref());
    runtime_model_for_turn(provider, &model, source)
}

fn resolve_effective_model(
    override_model: Option<&str>,
    role_model: Option<&str>,
) -> (String, &'static str) {
    if let Some(model) = override_model {
        (model.to_string(), SOURCE_RUNTIME_OVERRIDE)
    } else if let Some(model) = role_model {
        (model.to_string(), SOURCE_ROLE_MAP)
    } else {
        ("default".to_string(), SOURCE_PROVIDER_DEFAULT)
    }
}

pub async fn effective_model_snapshot(
    shared: &Arc<SharedData>,
    channel_id: ChannelId,
) -> EffectiveModelSnapshot {
    channel_launch_settings(shared, channel_id).await.model
}

pub struct ChannelLaunchSettings {
    channel: ChannelId,
    model: EffectiveModelSnapshot,
    saved_effort: Option<String>,
    yaml_effort: Option<String>,
    model_outranks_effort: bool,
}

impl ChannelLaunchSettings {
    pub fn model_for_turn(&self, provider: &ProviderKind) -> Option<String> {
        runtime_model_for_turn(provider, &self.model.effective, self.model.source)
    }

    fn model_grade_wins(&self, provider: &ProviderKind, model: Option<&str>) -> bool {
        self.model_outranks_effort && model_grade(provider, model).is_some()
    }

    pub async fn model_and_effort(
        self,
        provider: &ProviderKind,
    ) -> (Option<String>, Option<String>) {
        let model = self.model_for_turn(provider);
        let effort = channel_effort_level(self, provider, model.as_deref()).await;
        (model, effort)
    }
}

pub async fn channel_launch_settings(
    shared: &Arc<SharedData>,
    channel: ChannelId,
) -> ChannelLaunchSettings {
    let (name, _) = session_facts(shared, channel).await;
    let binding = resolve_role_binding(&SettingsChannel::of(channel, name.as_deref()));
    turn_launch_settings(shared, channel, binding.as_ref()).await
}

pub async fn model_grade_replaces_configured_effort(
    shared: &Arc<SharedData>,
    channel: ChannelId,
    provider: &ProviderKind,
) -> bool {
    let launch = channel_launch_settings(shared, channel).await;
    let configured = launch.saved_effort.is_some() || launch.yaml_effort.is_some();
    configured && launch.model_grade_wins(provider, launch.model_for_turn(provider).as_deref())
}

pub async fn channel_overrides(
    shared: &SharedData,
    channel: ChannelId,
) -> (Option<String>, Option<String>) {
    if is_e2e_channel(channel) {
        return (None, None);
    }
    let efforts = &shared.settings.read().await.channel_effort_levels;
    let model = shared.overrides.model_overrides.get(&channel);
    (
        model.map(|model| model.clone()),
        efforts.get(&channel.to_string()).cloned(),
    )
}

pub async fn turn_launch_settings(
    shared: &Arc<SharedData>,
    channel: ChannelId,
    binding: Option<&RoleBinding>,
) -> ChannelLaunchSettings {
    let binding = binding.filter(|r| r.provider.as_ref().is_none_or(|p| p == &shared.provider));
    let role_model = binding.and_then(|role| role.model.as_deref());
    let yaml_effort = binding.and_then(|role| role.reasoning_effort.clone());
    let (inherited_model, inherited_effort) = inherited_overrides(shared, channel).await;
    let (override_model, own_effort) = channel_overrides(shared, channel).await;
    let resolve = |saved: Option<&str>| resolve_effective_model(saved, role_model);
    let (effective, source) = resolve(override_model.as_deref().or(inherited_model.as_deref()));
    let (default_model, default_source) = resolve(inherited_model.as_deref());

    let model_outranks_effort = own_effort.is_none()
        && (override_model.is_some() || inherited_model.is_some() && inherited_effort.is_none());
    let model = EffectiveModelSnapshot {
        override_model,
        effective,
        source,
        default_model,
        default_source,
        has_own_effort: own_effort.is_some(),
    };
    ChannelLaunchSettings {
        model,
        saved_effort: own_effort.or(inherited_effort),
        yaml_effort,
        model_outranks_effort,
        channel,
    }
}

fn runtime_model_for_turn(
    provider: &ProviderKind,
    effective_model: &str,
    source: &'static str,
) -> Option<String> {
    if source == SOURCE_PROVIDER_DEFAULT && effective_model.eq_ignore_ascii_case("default") {
        provider
            .default_model_behavior()
            .runtime_model
            .map(ToString::to_string)
    } else {
        Some(effective_model.to_string())
    }
}

pub async fn auto_assignment_defaults(
    pool: Option<&sqlx::PgPool>,
    channel_id: ChannelId,
    provider: &ProviderKind,
    discord_human: bool,
) -> anyhow::Result<Option<(Option<String>, Option<String>)>> {
    let Some(pool) = pool.filter(|_| discord_human) else {
        return Ok(None);
    };
    let Some(assignment) =
        crate::db::agents::auto_channel_assignment(pool, channel_id.get()).await?
    else {
        return Ok(None);
    };
    anyhow::ensure!(
        &assignment.provider == provider,
        "automatic channel assignment belongs to another provider"
    );
    let specified = |value: String| {
        (!value.is_empty() && !value.eq_ignore_ascii_case("default")).then_some(value)
    };
    Ok(Some((
        specified(assignment.model),
        specified(assignment.effort),
    )))
}

pub async fn routine_launch_settings(
    pool: Option<&sqlx::PgPool>,
    turn_id: &str,
    provider: &ProviderKind,
    channel: ChannelLaunchSettings,
) -> anyhow::Result<(Option<String>, Option<String>)> {
    let ai = match pool {
        Some(pool) => crate::services::routines::store::run_ai_for_turn(pool, turn_id).await?,
        None => None,
    };
    match ai.filter(|ai| ai.provider == provider.as_str()) {
        Some(ai) if ai.model.is_some() => {
            let effort = match ai.effort {
                Some(effort) => Some(effort),
                None => channel_effort_level(channel, provider, ai.model.as_deref()).await,
            };
            Ok((ai.model, effort))
        }
        _ => Ok(channel.model_and_effort(provider).await),
    }
}

pub async fn resolve_model_for_turn(
    shared: &Arc<SharedData>,
    channel_id: ChannelId,
    provider: &ProviderKind,
) -> Option<String> {
    channel_launch_settings(shared, channel_id)
        .await
        .model_for_turn(provider)
}

pub fn model_picker_pending_to_override(pending_model: Option<&str>) -> Option<Option<String>> {
    pending_model.map(|value| (!is_default_picker_value(value)).then(|| value.to_owned()))
}

pub async fn session_facts(
    shared: &Arc<SharedData>,
    channel: ChannelId,
) -> (Option<String>, Option<std::path::PathBuf>) {
    let core = shared.core.lock().await;
    let session = core.sessions.get(&channel);
    (
        session.and_then(|session| session.channel_name.clone()),
        session.and_then(|session| session.current_path.as_deref().map(Into::into)),
    )
}

pub async fn channel_effort_level(
    settings: ChannelLaunchSettings,
    provider: &ProviderKind,
    model: Option<&str>,
) -> Option<String> {
    if settings.model_grade_wins(provider, model) {
        return None;
    }
    let channel = settings.channel;
    let mut levels = [settings.saved_effort, settings.yaml_effort]
        .into_iter()
        .flatten()
        .filter(|level| LEVELS.contains(&level.as_str()))
        .peekable();
    levels.peek()?;
    let model = model.map(str::to_owned);
    let provider = provider.clone();
    let capability =
        tokio::task::spawn_blocking(move || for_model(&provider, model.as_deref(), channel, None))
            .await
            .ok();
    levels.find(|level| {
        let lacks = capability.as_ref().is_some_and(|caps| caps.lacks(level));
        if lacks {
            tracing::warn!(channel_id = channel.get(), %level, "channel effort unsupported by launch model");
        }
        !lacks
    })
}
