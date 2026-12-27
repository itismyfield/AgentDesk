use super::*;
use crate::logging::intake_stage::Span;
pub use crate::services::channel_roles::config_projection::known_thread_parent;
use crate::services::channel_roles::config_projection::{
    remember_channel_identity, remember_thread_parent,
};
use adk_runtime::services::discord_http::{REQUEST_LIMIT, channel as fetch_channel};
use tokio::time::Instant;

type ChannelReads = std::cell::RefCell<Vec<(Arc<serenity::Http>, serenity::Channel)>>;

tokio::task_local! {
    static INTAKE_READS: Option<ChannelReads>;
    static INTAKE_DEADLINE: std::cell::Cell<Option<Instant>>;
}

pub fn scope_intake_reads<F: Future>(enabled: bool, handler: F) -> impl Future<Output = F::Output> {
    scope_read_deadline(enabled.then(|| Instant::now() + REQUEST_LIMIT), handler)
}

pub fn scope_read_deadline<F: Future>(
    deadline: Option<Instant>,
    handler: F,
) -> impl Future<Output = F::Output> {
    INTAKE_DEADLINE.scope(
        deadline.into(),
        INTAKE_READS.scope(deadline.map(|_| ChannelReads::default()), handler),
    )
}

pub fn read_deadline() -> Option<Instant> {
    INTAKE_DEADLINE
        .try_with(std::cell::Cell::get)
        .ok()
        .flatten()
}

pub fn restart_intake_reads() {
    let _ = INTAKE_READS.try_with(|reads| reads.as_ref().map(|cache| cache.borrow_mut().clear()));
    if read_deadline().is_some_and(|deadline| deadline <= Instant::now()) {
        let _ =
            INTAKE_DEADLINE.try_with(|deadline| deadline.set(Some(Instant::now() + REQUEST_LIMIT)));
    }
}

async fn fresh_channel_read(
    http: &Arc<serenity::Http>,
    channel: ChannelId,
    stage: &'static str,
) -> Result<serenity::Channel, serenity::Error> {
    INTAKE_READS
        .scope(None, timed_channel_read(http, channel, stage))
        .await
}

pub async fn timed_channel_read(
    http: &Arc<serenity::Http>,
    channel: ChannelId,
    stage: &'static str,
) -> Result<serenity::Channel, serenity::Error> {
    let timing = Span::current(stage);
    let cached = INTAKE_READS.try_with(|reads| {
        reads
            .as_ref()?
            .borrow()
            .iter()
            .find(|(client, value)| Arc::ptr_eq(client, http) && value.id() == channel)
            .map(|(_, value)| value.clone())
    });
    if let Ok(Some(value)) = cached {
        timing.finish("cached");
        return Ok(value);
    }
    let read = fetch_channel(http, channel, "read");
    let response = match read_deadline() {
        Some(deadline) if deadline <= Instant::now() => {
            Err(serenity::Error::Other("intake read deadline exceeded"))
        }
        Some(deadline) => tokio::time::timeout_at(deadline, read)
            .await
            .unwrap_or(Err(serenity::Error::Other("intake read deadline exceeded"))),
        None => read.await,
    };
    let result = match &response {
        Ok(_) => "read",
        Err(serenity::Error::Http(error)) => match error.status_code().map(|code| code.as_u16()) {
            Some(403) => "forbidden",
            Some(429) => "rate_limited",
            Some(_) => "http_error",
            None => "no_http_response",
        },
        Err(_) => "read_failed",
    };
    timing.finish(result);
    if let Ok(value) = &response
        && value.id() == channel
    {
        if let serenity::Channel::Guild(channel) = value {
            remember_channel_identity(channel);
        }
        let _ = INTAKE_READS.try_with(|reads| {
            if let Some(reads) = reads {
                reads.borrow_mut().push((http.clone(), value.clone()));
            }
        });
    }
    response
}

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
    http: &Arc<serenity::http::Http>,
    cache: Option<&Arc<serenity::cache::Cache>>,
    channel_id: serenity::model::id::ChannelId,
) -> (Option<String>, Option<String>) {
    let Ok(channel) = timed_channel_read(http, channel_id, "restore_http_channel").await else {
        return (None, None);
    };
    let serenity::model::channel::Channel::Guild(gc) = channel else {
        return (None, None);
    };
    let ch_name = Some(gc.name.clone());
    let cat_name = if let Some(parent_id) = gc.parent_id {
        let cached_cat_name = cache.and_then(|c| {
            c.guild(gc.guild_id).and_then(|guild| {
                guild
                    .channels
                    .get(&parent_id)
                    .map(|parent_ch| parent_ch.name.clone())
            })
        });

        if let Some(cat_name) = cached_cat_name {
            Some(cat_name)
        } else if let Ok(parent_ch) =
            timed_channel_read(http, parent_id, "restore_http_category").await
        {
            match parent_ch {
                serenity::model::channel::Channel::Guild(cat) => Some(cat.name.clone()),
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

pub async fn validate_live_channel_routing_with_dm_hint(
    ctx: &serenity::prelude::Context,
    provider: &ProviderKind,
    settings: &DiscordBotSettings,
    channel_id: serenity::model::id::ChannelId,
    is_dm_hint: Option<bool>,
) -> Result<(), settings::BotChannelRoutingGuardFailure> {
    validate_rest_channel_routing(
        &ctx.http,
        Some(&ctx.cache),
        provider,
        settings,
        channel_id,
        is_dm_hint,
    )
    .await
}

pub async fn validate_rest_channel_routing(
    http: &Arc<serenity::Http>,
    _cache: Option<&Arc<serenity::cache::Cache>>,
    provider: &ProviderKind,
    settings: &DiscordBotSettings,
    channel_id: ChannelId,
    is_dm_hint: Option<bool>,
) -> Result<(), settings::BotChannelRoutingGuardFailure> {
    validate_rest_channel_routing_with_parent(http, provider, settings, channel_id, is_dm_hint)
        .await
        .map(|_| ())
}

pub async fn validate_rest_channel_routing_with_parent(
    http: &Arc<serenity::Http>,
    provider: &ProviderKind,
    settings: &DiscordBotSettings,
    channel_id: ChannelId,
    is_dm_hint: Option<bool>,
) -> Result<Option<ChannelId>, settings::BotChannelRoutingGuardFailure> {
    rest_route(http, provider, settings, channel_id, is_dm_hint)
        .await
        .0
}

type RouteDecision = Result<Option<ChannelId>, settings::BotChannelRoutingGuardFailure>;

pub async fn validate_queued_channel_routing(
    http: &Arc<serenity::Http>,
    provider: &ProviderKind,
    settings: &DiscordBotSettings,
    channel_id: ChannelId,
) -> Result<RouteDecision, serenity::Error> {
    let (decision, error) = rest_route(http, provider, settings, channel_id, None).await;
    match error {
        Some(serenity::Error::Http(http))
            if http
                .status_code()
                .is_some_and(|status| status.is_client_error() && status.as_u16() != 429) =>
        {
            Ok(decision)
        }
        Some(error) => Err(error),
        None => Ok(decision),
    }
}

async fn rest_route(
    http: &Arc<serenity::Http>,
    provider: &ProviderKind,
    settings: &DiscordBotSettings,
    channel_id: ChannelId,
    is_dm_hint: Option<bool>,
) -> (RouteDecision, Option<serenity::Error>) {
    let (target, mut error) =
        match fresh_channel_read(http, channel_id, "policy_http_validation_target").await {
            Ok(channel) => (Some(channel), None),
            Err(error) => (None, Some(error)),
        };
    let is_dm = resolve_is_dm_channel(
        is_dm_hint,
        matches!(target, Some(serenity::model::channel::Channel::Private(_))),
    );
    let (channel_name, parent) = match target {
        Some(serenity::model::channel::Channel::Guild(gc)) if !is_dm => (
            Some(gc.name),
            gc.parent_id.filter(|_| is_actual_thread_kind(gc.kind)),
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
        match fresh_channel_read(http, parent_id, "policy_http_validation_parent").await {
            Ok(serenity::model::channel::Channel::Guild(gc)) => Some(gc.name),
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
    error: Option<serenity::Error>,
}

impl IntakeChannelObservation {
    pub fn read_completed(&self) -> Result<bool, &serenity::Error> {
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
    http: &Arc<serenity::Http>,
    channel_id: ChannelId,
) -> IntakeChannelObservation {
    use poise::serenity_prelude::ChannelType;
    let mut observed = IntakeChannelObservation {
        channel_id,
        parent: known_thread_parent(channel_id).map(ChannelId::new),
        facts: None,
        error: None,
    };
    let read = timed_channel_read(http, channel_id, "policy_http_thread_guard_target").await;
    record_thread_parent_read(channel_id, read.as_ref().map_err(ToString::to_string));
    let (channel_name, is_dm, parent_lookup) = match read {
        Ok(serenity::Channel::Private(channel)) if channel.id == channel_id => (None, true, None),
        Ok(serenity::Channel::Guild(channel))
            if channel.id == channel_id && !matches!(channel.kind, ChannelType::Unknown(_)) =>
        {
            let parent_lookup = if is_actual_thread_kind(channel.kind) {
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
        match timed_channel_read(http, parent_id, "policy_http_parent").await {
            Ok(serenity::Channel::Guild(parent))
                if parent.id == parent_id
                    && parent.guild_id == guild_id
                    && !is_actual_thread_kind(parent.kind)
                    && !matches!(parent.kind, ChannelType::Unknown(_)) =>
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

pub async fn validate_live_channel_routing(
    ctx: &serenity::prelude::Context,
    provider: &ProviderKind,
    settings: &DiscordBotSettings,
    channel_id: serenity::model::id::ChannelId,
) -> Result<(), settings::BotChannelRoutingGuardFailure> {
    validate_live_channel_routing_with_dm_hint(ctx, provider, settings, channel_id, None).await
}

pub async fn provider_handles_channel(
    ctx: &serenity::prelude::Context,
    provider: &ProviderKind,
    settings: &DiscordBotSettings,
    channel_id: serenity::model::id::ChannelId,
) -> bool {
    validate_live_channel_routing(ctx, provider, settings, channel_id)
        .await
        .is_ok()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RuntimeChannelBindingStatus {
    Owned,
    Unowned,
    Unknown,
}

pub fn is_actual_thread_kind(kind: poise::serenity_prelude::ChannelType) -> bool {
    use poise::serenity_prelude::ChannelType;
    matches!(
        kind,
        ChannelType::PublicThread | ChannelType::PrivateThread | ChannelType::NewsThread
    )
}

pub async fn resolve_runtime_channel_binding_status(
    http: &Arc<serenity::Http>,
    provider: &ProviderKind,
    channel_id: ChannelId,
) -> RuntimeChannelBindingStatus {
    resolve_channel_binding_status(http, provider, channel_id, true, None).await
}

pub async fn resolve_intake_channel_binding_status(
    http: &Arc<serenity::Http>,
    provider: &ProviderKind,
    observed: &IntakeChannelObservation,
) -> RuntimeChannelBindingStatus {
    resolve_channel_binding_status(
        http,
        provider,
        observed.effective_channel_id(),
        observed.facts.is_some(),
        observed.facts.as_ref().map(|facts| facts.is_dm),
    )
    .await
}

pub async fn resolve_queued_channel_binding_status(
    http: &Arc<serenity::Http>,
    provider: &ProviderKind,
    channel_id: ChannelId,
) -> RuntimeChannelBindingStatus {
    let resolve = resolve_channel_binding_status(http, provider, channel_id, false, None);
    scope_intake_reads(false, resolve).await
}

async fn resolve_channel_binding_status(
    http: &Arc<serenity::Http>,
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

    let read = timed_channel_read(http, channel_id, "policy_http_binding_fallback").await;
    if let Ok(channel @ serenity::Channel::Guild(guild)) = &read
        && is_actual_thread_kind(guild.kind)
        && provider == &ProviderKind::Antigravity
    {
        record_thread_parent_read(channel_id, Ok(channel));
    }
    match read {
        Ok(serenity::Channel::Guild(channel)) if is_actual_thread_kind(channel.kind) => {
            channel.parent_id.map_or(Unowned, |parent| {
                remember_thread_parent(channel_id, parent);
                configured(parent)
            })
        }
        Ok(serenity::Channel::Guild(_)) => direct,
        Ok(_) => Unowned,
        Err(_) if direct == Owned => Owned,
        Err(_) => Unknown,
    }
}

pub async fn resolve_channel_name(
    http: &Arc<serenity::Http>,
    channel_id: serenity::ChannelId,
) -> Result<Option<String>, serenity::Error> {
    Ok(
        match fresh_channel_read(http, channel_id, "policy_http_channel_name").await? {
            serenity::Channel::Guild(channel) => Some(channel.name),
            _ => None,
        },
    )
}

pub async fn fallback_channel_name(
    http: &Arc<serenity::Http>,
    channel_id: serenity::ChannelId,
) -> Option<String> {
    if let Some((parent_id, parent_name)) = resolve_thread_parent(http, channel_id).await {
        let parent_name = parent_name.unwrap_or_else(|| parent_id.get().to_string());
        return Some(synthetic_thread_channel_name(&parent_name, channel_id));
    }
    resolve_channel_name(http, channel_id).await.ok().flatten()
}

#[cfg(any(test, feature = "test-support"))]
pub fn remember_thread_parent_for_tests(
    thread: serenity::model::id::ChannelId,
    parent: serenity::model::id::ChannelId,
) {
    remember_thread_parent(thread, parent);
}

pub async fn resolve_thread_parent(
    http: &Arc<serenity::Http>,
    channel_id: serenity::model::id::ChannelId,
) -> Option<(serenity::model::id::ChannelId, Option<String>)> {
    resolve_parent(http, channel_id, false).await
}

pub async fn resolve_thread_parent_and_record(
    http: &Arc<serenity::Http>,
    channel_id: serenity::ChannelId,
) -> Option<(serenity::ChannelId, Option<String>)> {
    resolve_parent(http, channel_id, true).await
}

fn record_thread_parent_read(
    channel_id: serenity::ChannelId,
    checked: Result<&serenity::Channel, String>,
) {
    if let Err(detail) =
        crate::services::tui_o::cutover::record_discord_channel_read(channel_id.get(), checked)
    {
        tracing::debug!(
            channel_id = channel_id.get(),
            detail,
            "Discord thread relation unresolved"
        );
    }
}

pub async fn intake_parent_id(
    http: &Arc<serenity::Http>,
    channel_id: ChannelId,
    record: bool,
) -> Result<Option<ChannelId>, serenity::Error> {
    let stage = if record {
        "policy_http_thread_guard_target"
    } else {
        "policy_http_thread_target"
    };
    let read = timed_channel_read(http, channel_id, stage).await;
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
    let serenity::Channel::Guild(gc) = read? else {
        return Ok(None);
    };
    if gc.id != channel_id || !is_actual_thread_kind(gc.kind) {
        return Ok(None);
    }
    let parent =
        gc.parent_id
            .filter(|parent| *parent != channel_id)
            .ok_or(serenity::Error::Other(
                "Discord thread has no parent channel",
            ))?;
    remember_thread_parent(channel_id, parent);
    Ok(Some(parent))
}

async fn resolve_parent(
    http: &Arc<serenity::Http>,
    channel_id: ChannelId,
    record: bool,
) -> Option<(ChannelId, Option<String>)> {
    let parent_id = intake_parent_id(http, channel_id, record).await.ok()??;
    let parent_name = match timed_channel_read(http, parent_id, "policy_http_thread_parent").await {
        Ok(serenity::Channel::Guild(parent)) => Some(parent.name),
        _ => None,
    };
    Some((parent_id, parent_name))
}

pub async fn checked_thread_parent(
    http: &Arc<serenity::Http>,
    channel_id: serenity::model::id::ChannelId,
) -> Result<Option<serenity::model::id::ChannelId>, serenity::Error> {
    let serenity::model::channel::Channel::Guild(gc) =
        fetch_channel(http, channel_id, "thread").await?
    else {
        return Ok(None);
    };
    let parent = gc.parent_id.filter(|_| is_actual_thread_kind(gc.kind));
    if let Some(parent) = parent {
        remember_thread_parent(channel_id, parent);
    }
    Ok(parent)
}

pub async fn read_thread_parent(
    http: &serenity::Http,
    thread: ChannelId,
) -> Result<Option<ChannelId>, serenity::Error> {
    use adk_runtime::services::session_host::surface_policy::VerifiedSurface;
    match adk_runtime::services::discord_http::admitted(thread.to_channel(http)).await? {
        serenity::Channel::Guild(channel) if channel.id == thread => {
            remember_channel_identity(&channel);
            Ok(VerifiedSurface::checked_parent(&channel).map(ChannelId::new))
        }
        _ => Ok(None),
    }
}

pub fn interaction_binding(
    channel_id: serenity::ChannelId,
    payload: Option<&serenity::PartialChannel>,
) -> Option<serenity::ChannelId> {
    match payload.filter(|channel| channel.id == channel_id) {
        Some(channel) if !is_actual_thread_kind(channel.kind) => Some(channel_id),
        Some(channel) if channel.parent_id.is_some() => channel.parent_id,
        _ => known_thread_parent(channel_id).map(serenity::ChannelId::new),
    }
}

#[cfg(test)]
mod tests {
    use super::is_actual_thread_kind;
    use poise::serenity_prelude::ChannelType;

    #[test]
    fn actual_thread_classification_includes_news_threads() {
        assert!(is_actual_thread_kind(ChannelType::PublicThread));
        assert!(is_actual_thread_kind(ChannelType::PrivateThread));
        assert!(is_actual_thread_kind(ChannelType::NewsThread));
        assert!(!is_actual_thread_kind(ChannelType::Text));
    }
}
