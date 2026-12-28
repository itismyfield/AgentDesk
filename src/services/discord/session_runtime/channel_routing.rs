use super::*;
use crate::domain::channel::ChannelKind;
pub use crate::services::channel_roles::config_projection::known_thread_parent;
use crate::services::channel_roles::config_projection::{
    remember_channel_identity, remember_thread_parent,
};
use crate::services::discord::outbound::channel::{read_deadline, scope_intake_reads};
use crate::services::discord::shared_state::channel::{ChannelRead, ReadFailure, ReadMode};
use crate::services::discord::shared_state::{ChannelCache, TurnIo};
use tokio::time::Instant;

pub fn synthetic_thread_channel_name(parent_name: &str, channel_id: ChannelId) -> String {
    format!("{parent_name}-t{}", channel_id.get())
}

pub(super) fn is_synthetic_thread_channel_name(channel_name: &str, channel_id: ChannelId) -> bool {
    channel_name.ends_with(&format!("-t{}", channel_id.get()))
}

pub(super) fn choose_restore_channel_name(
    existing_channel_name: Option<&str>,
    live_channel_name: Option<&str>,
    thread_parent: Option<(ChannelId, Option<String>)>,
    channel_id: ChannelId,
) -> Option<String> {
    if let Some(existing_name) = existing_channel_name
        && is_synthetic_thread_channel_name(existing_name, channel_id)
    {
        return Some(existing_name.to_string());
    }

    if let Some((parent_id, parent_name)) = thread_parent {
        let parent_name = parent_name.unwrap_or_else(|| parent_id.get().to_string());
        return Some(synthetic_thread_channel_name(&parent_name, channel_id));
    }

    live_channel_name
        .or(existing_channel_name)
        .map(ToOwned::to_owned)
}

pub fn resolve_is_dm_channel(dm_hint: Option<bool>, live_channel_lookup_says_dm: bool) -> bool {
    dm_hint == Some(true) || live_channel_lookup_says_dm
}

pub async fn resolve_channel_category(
    io: &TurnIo,
    cache: Option<&ChannelCache>,
    channel_id: crate::domain::ids::ChannelId,
) -> (Option<String>, Option<String>) {
    let Ok(channel) = (io.read)(channel_id, ReadMode::Timed("restore_http_channel")).await else {
        return (None, None);
    };
    let ChannelRead::Guild(gc, _) = channel else {
        return (None, None);
    };
    let ch_name = Some(gc.name.clone());
    let cat_name = if let Some(parent_id) = gc.parent_id {
        let cached_cat_name = cache.and_then(|c| (c.category)(gc.guild_id, parent_id));

        if let Some(cat_name) = cached_cat_name {
            Some(cat_name)
        } else if let Ok(parent_ch) =
            (io.read)(parent_id, ReadMode::Timed("restore_http_category")).await
        {
            match parent_ch {
                ChannelRead::Guild(cat, _) => Some(cat.name.clone()),
                _ => {
                    let ts = chrono::Local::now().format("%H:%M:%S");
                    tracing::info!(
                        "  [{ts}] ⚠ Category channel {parent_id} is not a Guild channel for #{}",
                        gc.name
                    );
                    None
                }
            }
        } else {
            let ts = chrono::Local::now().format("%H:%M:%S");
            tracing::info!(
                "  [{ts}] ⚠ Failed to resolve category {parent_id} for #{}",
                gc.name
            );
            None
        }
    } else {
        let ts = chrono::Local::now().format("%H:%M:%S");
        tracing::info!("  [{ts}] ⚠ No parent_id for #{}", gc.name);
        None
    };
    (ch_name, cat_name)
}

pub async fn validate_rest_channel_routing_with_parent(
    io: &TurnIo,
    provider: &ProviderKind,
    settings: &DiscordBotSettings,
    channel_id: ChannelId,
    is_dm_hint: Option<bool>,
) -> Result<Option<ChannelId>, settings::BotChannelRoutingGuardFailure> {
    rest_route(io, provider, settings, channel_id, is_dm_hint)
        .await
        .0
}

type RouteDecision = Result<Option<ChannelId>, settings::BotChannelRoutingGuardFailure>;

pub async fn validate_queued_channel_routing(
    io: &TurnIo,
    provider: &ProviderKind,
    settings: &DiscordBotSettings,
    channel_id: ChannelId,
) -> Result<RouteDecision, ReadFailure> {
    let (decision, error) = rest_route(io, provider, settings, channel_id, None).await;
    match error {
        Some(ref failure)
            if failure
                .status
                .is_some_and(|status| (400..500).contains(&status) && status != 429) =>
        {
            Ok(decision)
        }
        Some(error) => Err(error),
        None => Ok(decision),
    }
}

async fn rest_route(
    io: &TurnIo,
    provider: &ProviderKind,
    settings: &DiscordBotSettings,
    channel_id: ChannelId,
    is_dm_hint: Option<bool>,
) -> (RouteDecision, Option<ReadFailure>) {
    let (target, mut error) =
        match (io.read)(channel_id, ReadMode::Fresh("policy_http_validation_target")).await {
            Ok(channel) => (Some(channel), None),
            Err(error) => (None, Some(error)),
        };
    let is_dm = resolve_is_dm_channel(is_dm_hint, matches!(target, Some(ChannelRead::Private(_))));
    let (channel_name, parent) = match target {
        Some(ChannelRead::Guild(gc, _)) if !is_dm => (
            Some(gc.name),
            gc.parent_id.filter(|_| gc.kind == ChannelKind::Thread),
        ),
        _ => (None, None),
    };
    if crate::config::remote_agents::blocks_local(channel_id.get(), parent.map(|id| id.get())) {
        return (
            Err(settings::BotChannelRoutingGuardFailure::ChannelNotAllowed),
            error,
        );
    }
    let parent_name = if let Some(parent_id) = parent {
        match (io.read)(parent_id, ReadMode::Fresh("policy_http_validation_parent")).await {
            Ok(ChannelRead::Guild(gc, _)) => Some(gc.name),
            Ok(_) => None,
            Err(failure) => {
                error = Some(failure);
                None
            }
        }
    } else {
        None
    };
    let decision = validate_bot_channel_routing_with_provider_channel(
        settings,
        provider,
        parent.unwrap_or(channel_id),
        channel_name.as_deref(),
        parent_name.as_deref().or(channel_name.as_deref()),
        is_dm,
    )
    .map(|_| parent);
    (decision, error)
}

struct IntakeRouteFacts {
    channel_name: Option<String>,
    parent_name: Option<String>,
    is_dm: bool,
}

pub struct IntakeChannelObservation {
    channel_id: ChannelId,
    parent: Option<ChannelId>,
    facts: Option<IntakeRouteFacts>,
    error: Option<ReadFailure>,
}

impl IntakeChannelObservation {
    pub fn read_completed(&self) -> Result<bool, &ReadFailure> {
        self.error.as_ref().map_or(Ok(self.facts.is_some()), Err)
    }
    pub fn effective_channel_id(&self) -> ChannelId {
        self.parent.unwrap_or(self.channel_id)
    }

    pub fn validate(
        &self,
        provider: &ProviderKind,
        settings: &DiscordBotSettings,
        is_dm_hint: Option<bool>,
    ) -> Result<(), settings::BotChannelRoutingGuardFailure> {
        let parent = self.parent.map(|id| id.get());
        if crate::config::remote_agents::blocks_local(self.channel_id.get(), parent) {
            return Err(settings::BotChannelRoutingGuardFailure::ChannelNotAllowed);
        }
        let facts = self.facts.as_ref();
        let channel_name = facts.and_then(|facts| facts.channel_name.as_deref());
        let parent_name = facts.and_then(|facts| facts.parent_name.as_deref());
        validate_bot_channel_routing_with_provider_channel(
            settings,
            provider,
            self.effective_channel_id(),
            channel_name,
            parent_name.or(channel_name),
            resolve_is_dm_channel(is_dm_hint, facts.is_some_and(|facts| facts.is_dm)),
        )
    }
}

pub async fn observe_intake_channel(
    io: &TurnIo,
    channel_id: ChannelId,
) -> IntakeChannelObservation {
    let mut observed = IntakeChannelObservation {
        channel_id,
        parent: known_thread_parent(channel_id).map(ChannelId::new),
        facts: None,
        error: None,
    };
    let read = (io.read)(
        channel_id,
        ReadMode::Timed("policy_http_thread_guard_target"),
    )
    .await;
    record_thread_parent_read(channel_id, read.as_ref().map_err(ToString::to_string));
    let (channel_name, is_dm, parent_lookup) = match read {
        Ok(ChannelRead::Private(id)) if id == channel_id => (None, true, None),
        Ok(ChannelRead::Guild(channel, _))
            if channel.id == channel_id && !matches!(channel.kind, ChannelKind::Unknown) =>
        {
            let parent_lookup = if channel.kind == ChannelKind::Thread {
                let Some(parent_id) = channel.parent_id.filter(|parent| *parent != channel_id)
                else {
                    return observed;
                };
                Some((parent_id, channel.guild_id))
            } else {
                None
            };
            (Some(channel.name), false, parent_lookup)
        }
        Err(error) => {
            observed.error = Some(error);
            return observed;
        }
        _ => return observed,
    };
    let parent_name = if let Some((parent_id, guild_id)) = parent_lookup {
        remember_thread_parent(channel_id, parent_id);
        observed.parent = Some(parent_id);
        match (io.read)(parent_id, ReadMode::Timed("policy_http_parent")).await {
            Ok(ChannelRead::Guild(parent, _))
                if parent.id == parent_id
                    && parent.guild_id == guild_id
                    && parent.kind != ChannelKind::Thread
                    && !matches!(parent.kind, ChannelKind::Unknown) =>
            {
                Some(parent.name)
            }
            Err(error) => {
                observed.error = Some(error);
                return observed;
            }
            _ => return observed,
        }
    } else {
        observed.parent = None;
        None
    };
    observed.facts = Some(IntakeRouteFacts {
        channel_name,
        parent_name,
        is_dm,
    });
    observed
}

pub async fn provider_handles_channel(
    io: &TurnIo,
    provider: &ProviderKind,
    settings: &DiscordBotSettings,
    channel_id: crate::domain::ids::ChannelId,
) -> bool {
    validate_rest_channel_routing_with_parent(io, provider, settings, channel_id, None)
        .await
        .is_ok()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RuntimeChannelBindingStatus {
    Owned,
    Unowned,
    Unknown,
}

pub async fn resolve_runtime_channel_binding_status(
    io: &TurnIo,
    provider: &ProviderKind,
    channel_id: ChannelId,
) -> RuntimeChannelBindingStatus {
    resolve_channel_binding_status(io, provider, channel_id, true, None).await
}

pub async fn resolve_intake_channel_binding_status(
    io: &TurnIo,
    provider: &ProviderKind,
    observed: &IntakeChannelObservation,
) -> RuntimeChannelBindingStatus {
    resolve_channel_binding_status(
        io,
        provider,
        observed.effective_channel_id(),
        observed.facts.is_some(),
        observed.facts.as_ref().map(|facts| facts.is_dm),
    )
    .await
}

pub async fn resolve_queued_channel_binding_status(
    io: &TurnIo,
    provider: &ProviderKind,
    channel_id: ChannelId,
) -> RuntimeChannelBindingStatus {
    let resolve = resolve_channel_binding_status(io, provider, channel_id, false, None);
    scope_intake_reads(false, resolve).await
}

async fn resolve_channel_binding_status(
    io: &TurnIo,
    provider: &ProviderKind,
    channel_id: ChannelId,
    check_registered_thread_parent: bool,
    observed_is_dm: Option<bool>,
) -> RuntimeChannelBindingStatus {
    use RuntimeChannelBindingStatus::{Owned, Unknown, Unowned};

    let bindings = settings::list_registered_channel_bindings();
    let excluded = crate::services::channel_roles::channels_owned_by_other_providers(
        &bindings,
        provider.as_str(),
    );
    let policy_channel = crate::services::tui_o::cutover::writer_policy_channel(channel_id.get());
    if excluded.contains(&channel_id.get()) || excluded.contains(&policy_channel) {
        return Unowned;
    }
    let configured = |id: ChannelId| {
        if excluded.contains(&id.get()) {
            Unowned
        } else if bindings
            .iter()
            .any(|binding| binding.channel_id == id.get())
            || settings::has_configured_channel_binding(id, None)
        {
            Owned
        } else {
            Unowned
        }
    };

    if let Some(parent) = known_thread_parent(channel_id) {
        return configured(ChannelId::new(parent));
    }

    let direct = configured(channel_id);
    if direct == Owned && !check_registered_thread_parent {
        return Owned;
    }
    if let Some(is_dm) = observed_is_dm {
        return if is_dm { Unowned } else { direct };
    }

    let read = (io.read)(channel_id, ReadMode::Timed("policy_http_binding_fallback")).await;
    if let Ok(channel @ ChannelRead::Guild(guild, _)) = &read
        && guild.kind == ChannelKind::Thread
        && provider == &ProviderKind::Antigravity
    {
        record_thread_parent_read(channel_id, Ok(channel));
    }
    match read {
        Ok(ChannelRead::Guild(channel, _)) if channel.kind == ChannelKind::Thread => {
            channel.parent_id.map_or(Unowned, |parent| {
                remember_thread_parent(channel_id, parent);
                configured(parent)
            })
        }
        Ok(ChannelRead::Guild(_, _)) => direct,
        Ok(_) => Unowned,
        Err(_) if direct == Owned => Owned,
        Err(_) => Unknown,
    }
}

pub async fn resolve_channel_name(
    io: &TurnIo,
    channel_id: crate::domain::ids::ChannelId,
) -> Result<Option<String>, ReadFailure> {
    Ok(
        match (io.read)(channel_id, ReadMode::Fresh("policy_http_channel_name")).await? {
            ChannelRead::Guild(channel, _) => Some(channel.name),
            _ => None,
        },
    )
}

pub async fn fallback_channel_name(
    io: &TurnIo,
    channel_id: crate::domain::ids::ChannelId,
) -> Option<String> {
    if let Some((parent_id, parent_name)) = resolve_thread_parent(io, channel_id).await {
        let parent_name = parent_name.unwrap_or_else(|| parent_id.get().to_string());
        return Some(synthetic_thread_channel_name(&parent_name, channel_id));
    }
    resolve_channel_name(io, channel_id).await.ok().flatten()
}

#[cfg(any(test, feature = "test-support"))]
pub fn remember_thread_parent_for_tests(
    thread: crate::domain::ids::ChannelId,
    parent: crate::domain::ids::ChannelId,
) {
    remember_thread_parent(thread, parent);
}

pub async fn resolve_thread_parent(
    io: &TurnIo,
    channel_id: crate::domain::ids::ChannelId,
) -> Option<(crate::domain::ids::ChannelId, Option<String>)> {
    resolve_parent(io, channel_id, false).await
}

pub async fn resolve_thread_parent_and_record(
    io: &TurnIo,
    channel_id: crate::domain::ids::ChannelId,
) -> Option<(crate::domain::ids::ChannelId, Option<String>)> {
    resolve_parent(io, channel_id, true).await
}

fn record_thread_parent_read(
    channel_id: crate::domain::ids::ChannelId,
    checked: Result<&ChannelRead, String>,
) {
    if let Err(detail) = crate::services::tui_o::cutover::record_discord_channel_read(
        channel_id.get(),
        checked.and_then(|read| read.checked(channel_id)),
    ) {
        tracing::debug!(
            channel_id = channel_id.get(),
            detail,
            "Discord thread relation unresolved"
        );
    }
}

pub async fn intake_parent_id(
    io: &TurnIo,
    channel_id: ChannelId,
    record: bool,
) -> Result<Option<ChannelId>, ReadFailure> {
    let stage = if record {
        "policy_http_thread_guard_target"
    } else {
        "policy_http_thread_target"
    };
    let read = (io.read)(channel_id, ReadMode::Timed(stage)).await;
    if record {
        record_thread_parent_read(channel_id, read.as_ref().map_err(ToString::to_string));
    }
    if read.is_err()
        && read_deadline().is_some_and(|end| end <= Instant::now())
        && let Some(parent) = known_thread_parent(channel_id).map(ChannelId::new)
        && settings::has_configured_channel_binding(parent, None)
    {
        return Ok(Some(parent));
    }
    let ChannelRead::Guild(gc, _) = read? else {
        return Ok(None);
    };
    if gc.id != channel_id || gc.kind != ChannelKind::Thread {
        return Ok(None);
    }
    let parent = gc
        .parent_id
        .filter(|parent| *parent != channel_id)
        .ok_or(ReadFailure {
            status: None,
            missing: false,
            detail: "Discord thread has no parent channel".into(),
        })?;
    remember_thread_parent(channel_id, parent);
    Ok(Some(parent))
}

async fn resolve_parent(
    io: &TurnIo,
    channel_id: ChannelId,
    record: bool,
) -> Option<(ChannelId, Option<String>)> {
    let parent_id = intake_parent_id(io, channel_id, record).await.ok()??;
    let parent_name = match (io.read)(parent_id, ReadMode::Timed("policy_http_thread_parent")).await
    {
        Ok(ChannelRead::Guild(parent, _)) => Some(parent.name),
        _ => None,
    };
    Some((parent_id, parent_name))
}

pub async fn read_thread_parent(
    io: &TurnIo,
    thread: ChannelId,
) -> Result<Option<ChannelId>, ReadFailure> {
    use adk_runtime::services::session_host::surface_policy::VerifiedSurface;
    match (io.read)(thread, ReadMode::Direct).await? {
        ChannelRead::Guild(info, _) if info.id == thread => {
            remember_channel_identity(&info);
            Ok(VerifiedSurface::checked_parent(&info).map(ChannelId::new))
        }
        _ => Ok(None),
    }
}
pub async fn checked_thread_parent(
    io: &TurnIo,
    channel: ChannelId,
) -> Result<Option<ChannelId>, ReadFailure> {
    let ChannelRead::Guild(gc, _) = (io.read)(channel, ReadMode::Thread).await? else {
        return Ok(None);
    };
    let parent = gc.parent_id.filter(|_| gc.kind == ChannelKind::Thread);
    if let Some(parent) = parent {
        remember_thread_parent(channel, parent);
    }
    Ok(parent)
}
