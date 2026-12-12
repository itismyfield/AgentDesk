//! Resolve saved targets before choosing the launch provider; persist a new thread before use.
use super::*;
use crate::services::routines::discord_port::resolve_routine_thread_http;
use crate::services::routines::provider_choice::{
    AgentProviderChannels, ProviderChoice, ProviderRoute, parse_provider, read_thread_parent,
};
use poise::serenity_prelude::ChannelId;

pub(super) struct RoutineThreadTarget {
    pub(super) channel_id: ChannelId,
    pub(super) discord_thread_id: Option<String>,
    pub(super) delivery_bot: String,
}

pub(super) async fn saved_route(
    bot_http: &dyn RoutineBotHttpPort,
    agent_id: &str,
    channels: &AgentProviderChannels,
    choice: &ProviderChoice,
    saved: &str,
    fallback: bool,
) -> Result<(ProviderRoute, ChannelId, RoutineThreadTarget)> {
    let thread_id = saved
        .trim()
        .parse::<u64>()
        .ok()
        .filter(|id| *id != 0)
        .map(ChannelId::new)
        .ok_or_else(|| unusable(format!("invalid saved routine thread {saved}")))?;
    // This bot only reads the thread. Its provider has no bearing on where input goes.
    let chosen = choice
        .provider
        .as_deref()
        .map(parse_provider)
        .transpose()
        .map_err(refused)?;
    let reader = chosen.clone().or_else(|| channels.primary_provider());
    let resolved = resolve_routine_thread_http(
        bot_http,
        reader.as_ref().map_or("", ProviderKind::as_str),
        agent_id,
    )
    .await
    .map_err(start_deferral::thread_runtime_error)?;
    let parent = read_thread_parent(&resolved.http, thread_id)
        .await
        .map_err(|error| {
            let failure = start_deferral::thread_error(
                format!("fetch saved routine thread {thread_id}: {error}"),
                &error,
                true,
            );
            let gone = matches!(&error, poise::serenity_prelude::Error::Http(http)
                if http.status_code().map(|status| status.as_u16()) == Some(404));
            if start_deferral::is_transient(&failure) {
                failure
            } else if gone || !channels.splits_providers() {
                unusable(failure.to_string())
            } else {
                // Another provider's bot may own what this one cannot read.
                refused(failure.to_string())
            }
        })?
        .ok_or_else(|| {
            unusable(format!(
                "saved routine thread {thread_id} has no Discord thread parent"
            ))
        })?;
    // A readable thread under a parent this agent does not own is never replaced, except by a
    // fallback agent: the parent then belongs to the agent it stands in for.
    let (provider, channel) = channels
        .registered_parent(parent.get(), reader.as_ref())
        .ok_or_else(|| {
            let message = format!("agent {agent_id} does not own a unique provider for routine thread {thread_id} parent {parent}");
            if fallback { unusable(message) } else { refused(message) }
        })?;
    if let Some(chosen) = chosen.filter(|chosen| chosen != &provider) {
        return Err(refused(format!(
            "routine thread {thread_id} provider mismatch: chosen={chosen} parent={provider}",
            chosen = chosen.as_str(),
            provider = provider.as_str(),
        )));
    }
    let delivery_bot = if reader.as_ref() == Some(&provider) {
        resolved.bot
    } else {
        resolve_routine_thread_http(bot_http, provider.as_str(), agent_id)
            .await
            .map_or(resolved.bot, |delivery| delivery.bot)
    };
    Ok((
        ProviderRoute {
            provider,
            channel,
            model: choice.model.clone(),
        },
        parent,
        RoutineThreadTarget {
            channel_id: thread_id,
            discord_thread_id: Some(thread_id.to_string()),
            delivery_bot,
        },
    ))
}

/// A saved thread this run cannot use and no other provider of the agent could own: gone, not a
/// thread, or unreadable for a single-provider agent. The run replaces it on its own route.
#[derive(Debug)]
pub(super) struct UnusableSavedThread(String);

impl std::fmt::Display for UnusableSavedThread {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for UnusableSavedThread {}

pub(super) fn is_unusable(error: &anyhow::Error) -> bool {
    error.downcast_ref::<UnusableSavedThread>().is_some()
}

fn unusable(message: String) -> anyhow::Error {
    UnusableSavedThread(message).into()
}

fn refused(message: String) -> anyhow::Error {
    start_deferral::ThreadSetupError {
        create_unconfirmed: false,
        message,
    }
    .into()
}

pub(super) async fn create(
    store: &RoutineStore,
    bot_http: &dyn RoutineBotHttpPort,
    claimed: &ClaimedRoutineRun,
    agent_id: &str,
    provider_name: &str,
    parent_channel_id: ChannelId,
) -> Result<RoutineThreadTarget> {
    let title = routine_agent_session_name(&claimed.name, agent_id);
    let (thread_id, delivery_bot) =
        create_routine_thread(bot_http, provider_name, agent_id, parent_channel_id, &title).await?;
    let thread_id_string = thread_id.get().to_string();
    let saved = store
        .update_run_discord_thread_id(&claimed.run_id, &thread_id_string, agent_id)
        .await;
    if !matches!(saved, Ok(true)) {
        let message = format!("routine discord thread {thread_id} not saved: {saved:?}");
        let unsaved = poise::serenity_prelude::Error::Other("routine thread not saved");
        return Err(start_deferral::thread_error(message, &unsaved, false));
    }
    Ok(RoutineThreadTarget {
        channel_id: thread_id,
        discord_thread_id: Some(thread_id_string),
        delivery_bot,
    })
}

async fn create_routine_thread(
    bot_http: &dyn RoutineBotHttpPort,
    provider_name: &str,
    agent_id: &str,
    parent_channel_id: poise::serenity_prelude::ChannelId,
    title: &str,
) -> Result<(poise::serenity_prelude::ChannelId, String)> {
    let resolved = resolve_routine_thread_http(bot_http, provider_name, agent_id)
        .await
        .map_err(start_deferral::thread_runtime_error)?;
    let thread = parent_channel_id
        .create_thread(
            &*resolved.http,
            poise::serenity_prelude::builder::CreateThread::new(title)
                .kind(poise::serenity_prelude::ChannelType::PublicThread)
                .auto_archive_duration(poise::serenity_prelude::AutoArchiveDuration::OneDay),
        )
        .await
        .map_err(|error| {
            let parent = parent_channel_id.get();
            let message = format!("create routine discord thread in {parent}: {error}");
            start_deferral::thread_error(message, &error, false)
        })?;
    Ok((thread.id, resolved.bot))
}
