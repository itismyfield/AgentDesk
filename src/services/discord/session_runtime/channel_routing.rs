use super::*;
use crate::logging::intake_stage::Span;

type ChannelReads = std::cell::RefCell<Vec<(Arc<serenity::Http>, serenity::Channel)>>;

tokio::task_local! {
    static INTAKE_READS: Option<ChannelReads>;
}

pub fn scope_intake_reads<F: Future>(enabled: bool, handler: F) -> impl Future<Output = F::Output> {
    INTAKE_READS.scope(enabled.then(ChannelReads::default), handler)
}

async fn fresh_channel_read(
    http: &Arc<serenity::Http>,
    channel: ChannelId,
    stage: &'static str,
) -> Result<serenity::Channel, serenity::Error> {
    scope_intake_reads(false, timed_channel_read(http, channel, stage)).await
}

pub(super) async fn timed_channel_read(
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
    let response = channel.to_channel(http).await;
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

/// Resolve the channel name and parent category name for a Discord channel.
///
/// `cache` is an optional optimization: when present (leader-side), category
/// names are looked up via the in-memory guild cache and avoid an extra REST
/// hop. Worker-side callers without a live shard pass `None` and pay the
/// REST fallback at line ~978 instead. Correctness is identical either way.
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

/// Queue execution needs current channel policy, not a Gateway shard. Keep
/// the same thread inheritance, DM and bot allowlist checks on REST workers.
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
    let channel = fresh_channel_read(http, channel_id, "policy_http_validation_target")
        .await
        .ok();
    let is_dm = resolve_is_dm_channel(
        is_dm_hint,
        matches!(channel, Some(serenity::model::channel::Channel::Private(_))),
    );
    let (channel_name, parent) = match channel {
        Some(serenity::model::channel::Channel::Guild(gc)) if !is_dm => (
            Some(gc.name),
            gc.parent_id.filter(|_| is_actual_thread_kind(gc.kind)),
        ),
        _ => (None, None),
    };
    if crate::config::remote_agents::blocks_local(channel_id.get(), parent.map(|id| id.get())) {
        return Err(settings::BotChannelRoutingGuardFailure::ChannelNotAllowed);
    }
    // Cached category names never affected routing; keep the policy's parent name live.
    let parent_name = if let Some(parent_id) = parent {
        match fresh_channel_read(http, parent_id, "policy_http_validation_parent").await {
            Ok(serenity::model::channel::Channel::Guild(gc)) => Some(gc.name),
            _ => None,
        }
    } else {
        None
    };
    IntakeRouteFacts {
        channel_name,
        parent_name,
        is_dm,
    }
    .validate(settings, provider, parent.unwrap_or(channel_id), None)?;
    Ok(parent)
}

struct IntakeRouteFacts {
    channel_name: Option<String>,
    parent_name: Option<String>,
    is_dm: bool,
}

impl IntakeRouteFacts {
    fn validate(
        &self,
        settings: &DiscordBotSettings,
        provider: &ProviderKind,
        channel: ChannelId,
        is_dm_hint: Option<bool>,
    ) -> Result<(), settings::BotChannelRoutingGuardFailure> {
        validate_bot_channel_routing_with_provider_channel(
            settings,
            provider,
            channel,
            self.channel_name.as_deref(),
            self.parent_name.as_deref().or(self.channel_name.as_deref()),
            resolve_is_dm_channel(is_dm_hint, self.is_dm),
        )
    }
}

pub struct IntakeChannelObservation {
    channel_id: ChannelId,
    parent: Option<ChannelId>,
    facts: Option<IntakeRouteFacts>,
    read_error: Option<serenity::Error>,
}

impl IntakeChannelObservation {
    pub fn effective_channel_id(&self) -> ChannelId {
        self.parent.unwrap_or(self.channel_id)
    }

    pub async fn validate_or_read(
        &self,
        http: &Arc<serenity::Http>,
        provider: &ProviderKind,
        settings: &DiscordBotSettings,
        is_dm_hint: Option<bool>,
    ) -> Result<(), settings::BotChannelRoutingGuardFailure> {
        match &self.facts {
            Some(facts) => {
                facts.validate(settings, provider, self.effective_channel_id(), is_dm_hint)
            }
            None => validate_rest_channel_routing_with_parent(
                http,
                provider,
                settings,
                self.channel_id,
                is_dm_hint,
            )
            .await
            .map(|_| ()),
        }
    }
}

pub async fn observe_intake_channel(
    http: &Arc<serenity::Http>,
    channel_id: ChannelId,
) -> IntakeChannelObservation {
    use poise::serenity_prelude::ChannelType;
    let mut observed = IntakeChannelObservation {
        channel_id,
        parent: None,
        facts: None,
        read_error: None,
    };
    let (channel_name, is_dm, parent_lookup) =
        match timed_channel_read(http, channel_id, "policy_http_target").await {
            Ok(serenity::Channel::Private(channel)) if channel.id == channel_id => {
                (None, true, None)
            }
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
                observed.read_error = Some(error);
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
                observed.read_error = Some(error);
                return observed;
            }
            _ => return observed,
        }
    } else {
        None
    };
    observed.facts = Some(IntakeRouteFacts {
        channel_name,
        parent_name,
        is_dm,
    });
    observed
}

pub async fn validate_queued_channel_routing(
    http: &Arc<serenity::Http>,
    provider: &ProviderKind,
    settings: &DiscordBotSettings,
    channel_id: ChannelId,
) -> Result<Result<Option<ChannelId>, settings::BotChannelRoutingGuardFailure>, serenity::Error> {
    let observed = scope_intake_reads(false, observe_intake_channel(http, channel_id)).await;
    let Some(facts) = &observed.facts else {
        if let Some(error) = observed.read_error.filter(retryable_parent_read) {
            return Err(error);
        }
        return Ok(validate_rest_channel_routing_with_parent(
            http, provider, settings, channel_id, None,
        )
        .await);
    };
    if crate::config::remote_agents::blocks_local(
        channel_id.get(),
        observed.parent.map(ChannelId::get),
    ) {
        return Ok(Err(
            settings::BotChannelRoutingGuardFailure::ChannelNotAllowed,
        ));
    }
    Ok(facts
        .validate(settings, provider, observed.effective_channel_id(), None)
        .map(|_| observed.parent))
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
    match crate::services::agent_recovery::channel_recovery_intake(
        provider,
        &channel_id.get().to_string(),
    )
    .await
    {
        Some(crate::services::agent_recovery::RecoveryIntake::Skip) => return false,
        Some(crate::services::agent_recovery::RecoveryIntake::Allow) => {
            return matches!(
                fresh_channel_read(&ctx.http, channel_id, "policy_http_validation_target").await,
                Ok(serenity::Channel::Guild(channel)) if channel.id == channel_id
            );
        }
        None => {}
    }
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

fn is_actual_thread_kind(kind: poise::serenity_prelude::ChannelType) -> bool {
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
        true,
        observed.facts.as_ref().map(|facts| facts.is_dm),
    )
    .await
}

/// An explicit binding can restore queued work before Discord is reachable.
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

    match timed_channel_read(http, channel_id, "policy_http_binding_fallback").await {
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
    Ok(match channel_id.to_channel(http).await? {
        serenity::Channel::Guild(channel) => Some(channel.name),
        _ => None,
    })
}

/// Parent channel of each thread whose parent a Discord read confirmed in this process.
static KNOWN_THREAD_PARENTS: std::sync::LazyLock<
    std::sync::Mutex<std::collections::HashMap<u64, u64>>,
> = std::sync::LazyLock::new(Default::default);

fn remember_thread_parent(
    thread: serenity::model::id::ChannelId,
    parent: serenity::model::id::ChannelId,
) {
    let mut known = KNOWN_THREAD_PARENTS
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    known.insert(thread.get(), parent.get());
}

#[cfg(any(test, feature = "test-support"))]
pub fn remember_thread_parent_for_tests(
    thread: serenity::model::id::ChannelId,
    parent: serenity::model::id::ChannelId,
) {
    remember_thread_parent(thread, parent);
}

/// The confirmed parent channel of `thread`, if this process has read it.
pub fn known_thread_parent(thread: serenity::model::id::ChannelId) -> Option<u64> {
    let known = KNOWN_THREAD_PARENTS
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    known.get(&thread.get()).copied()
}

/// If `channel_id` is a Discord thread, return the parent channel ID and name.
/// For non-thread channels, returns `None`.
pub async fn resolve_thread_parent(
    http: &Arc<serenity::Http>,
    channel_id: serenity::model::id::ChannelId,
) -> Option<(serenity::model::id::ChannelId, Option<String>)> {
    let read = timed_channel_read(http, channel_id, "policy_http_thread_target")
        .await
        .ok()?;
    thread_parent_from_read(http, channel_id, read).await
}

/// Reuses the routing read from this provider's Discord client to record the relationship.
pub async fn resolve_thread_parent_and_record(
    http: &Arc<serenity::Http>,
    channel_id: serenity::ChannelId,
) -> Option<(serenity::ChannelId, Option<String>)> {
    let read = timed_channel_read(http, channel_id, "policy_http_thread_guard_target").await;
    record_thread_parent_read(channel_id, read.as_ref().map_err(ToString::to_string));
    thread_parent_from_read(http, channel_id, read.ok()?).await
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

async fn thread_parent_from_read(
    http: &Arc<serenity::Http>,
    channel_id: serenity::ChannelId,
    read: serenity::Channel,
) -> Option<(serenity::ChannelId, Option<String>)> {
    let serenity::Channel::Guild(gc) = read else {
        return None;
    };
    if gc.id != channel_id || !is_actual_thread_kind(gc.kind) {
        return None;
    }
    let parent_id = gc.parent_id.filter(|parent| *parent != channel_id)?;
    remember_thread_parent(channel_id, parent_id);
    let parent_name = match timed_channel_read(http, parent_id, "policy_http_thread_parent").await {
        Ok(serenity::Channel::Guild(parent)) => Some(parent.name),
        _ => None,
    };
    Some((parent_id, parent_name))
}

/// The thread's parent as an automatic check needs it: a channel that is no thread reads `None`,
/// and a failed read stays an error rather than passing for a channel with no parent.
pub async fn checked_thread_parent(
    http: &Arc<serenity::Http>,
    channel_id: serenity::model::id::ChannelId,
) -> Result<Option<serenity::model::id::ChannelId>, serenity::Error> {
    let serenity::model::channel::Channel::Guild(gc) = channel_id.to_channel(http).await? else {
        return Ok(None);
    };
    let parent = gc.parent_id.filter(|_| is_actual_thread_kind(gc.kind));
    if let Some(parent) = parent {
        remember_thread_parent(channel_id, parent);
    }
    Ok(parent)
}

fn retryable_parent_read(error: &serenity::Error) -> bool {
    matches!(error, serenity::Error::Http(http)
        if http.status_code().is_some_and(|status| status.is_server_error())
            || matches!(http, serenity::http::HttpError::Request(request)
                if request.is_connect() || request.is_timeout()))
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
