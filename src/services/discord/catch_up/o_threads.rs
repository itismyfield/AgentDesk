//! Recover O threads through the same Discord parent proof used by live intake.
use poise::serenity_prelude::{Channel, GuildChannel, GuildId, Message};

use super::*;
use crate::services::agent_protocol::RuntimeHandoffKind;
use crate::services::session_host::surface_policy::VerifiedSurface;
use crate::services::tui_o::cutover::{self, intake_route};
use crate::services::turn_orchestrator::Intervention;

/// A registered O channel has a sweep candidate. A dynamic child needs a Discord
/// discovery path that also works on a home which has never seen the thread.
pub(in crate::services::discord) async fn recoverable_remote_source(
    http: &Arc<serenity::Http>,
    channel: ChannelId,
) -> bool {
    let Some(boot) = cutover::boot_snapshot() else {
        return false;
    };
    if boot.channels().contains(&channel.get()) {
        return true;
    }
    let Ok(Channel::Guild(thread)) = channel.to_channel(http).await else {
        return false;
    };
    let Some(parent) = VerifiedSurface::checked_parent(&thread) else {
        return false;
    };
    if parent != cutover::policy_channel(channel.get()) || !boot.channels().contains(&parent) {
        return false;
    }
    active_threads(http, thread.guild_id)
        .await
        .into_iter()
        .any(|listed| {
            listed.id == channel && VerifiedSurface::checked_parent(&listed) == Some(parent)
        })
}

async fn active_threads(http: &Arc<serenity::Http>, guild: GuildId) -> Vec<GuildChannel> {
    match guild.get_active_threads(http).await {
        Ok(result) => result.threads,
        Err(error) => {
            tracing::debug!(%guild, %error, "catch-up could not list active O threads");
            Vec::new()
        }
    }
}

pub(super) async fn collect<A: CatchUpDiscordApi + ?Sized>(
    api: &A,
    shared: &SharedData,
    provider: &ProviderKind,
    candidates: &mut BTreeMap<u64, CatchUpChannelCandidate>,
) {
    let Some(boot) = cutover::boot_snapshot() else {
        return;
    };
    let kind = match provider {
        ProviderKind::Claude => RuntimeHandoffKind::ClaudeTui,
        ProviderKind::Codex => RuntimeHandoffKind::CodexTui,
        _ => return,
    };
    if let Some(http) = api.discord_http() {
        let settings = shared.settings.read().await.clone();
        let mut parents = BTreeMap::<GuildId, HashSet<u64>>::new();
        for candidate in candidates.values() {
            let parent = candidate.channel_id;
            if !boot.channels().contains(&parent.get()) || boot.kind(parent.get()) != Some(kind) {
                continue;
            }
            if !candidate_allowed(&settings, provider, candidate) {
                continue;
            }
            if let Ok(Channel::Guild(channel)) = parent.to_channel(http).await {
                parents
                    .entry(channel.guild_id)
                    .or_default()
                    .insert(parent.get());
            }
        }
        for (guild, parents) in parents {
            for thread in active_threads(http, guild).await {
                if VerifiedSurface::checked_parent(&thread).is_some_and(|id| parents.contains(&id))
                    && cutover::record_thread_child(&thread, false)
                {
                    insert_configured_catch_up_candidate(
                        candidates,
                        provider,
                        provider,
                        thread.id.get(),
                        None,
                    );
                }
            }
        }
    }
    // Apply this to checkpoint, retry and newly discovered candidates alike.
    candidates
        .retain(|&channel, _| intake_route::remote_writer(provider.as_str(), channel).is_none());
}

pub(super) fn candidate_allowed(
    settings: &DiscordBotSettings,
    provider: &ProviderKind,
    candidate: &CatchUpChannelCandidate,
) -> bool {
    let channel = candidate.channel_id.get();
    if intake_route::remote_writer(provider.as_str(), channel).is_some() {
        return false;
    }
    let parent = cutover::policy_channel(channel);
    if parent != channel {
        return settings::validate_bot_channel_routing(
            settings,
            provider,
            ChannelId::new(parent),
            None,
            false,
        )
        .is_ok();
    }
    if candidate.disk_checkpoint.is_some()
        || scan_progress::has_file(provider, candidate.channel_id)
    {
        return settings::bot_settings_allow_channel(settings, candidate.channel_id, false);
    }
    settings::validate_bot_channel_routing(
        settings,
        provider,
        candidate.channel_id,
        candidate.fallback_name.as_deref(),
        false,
    )
    .is_ok()
}

pub(super) fn has_attachments(message: &Message) -> bool {
    !message.attachments.is_empty()
        && cutover::boot_snapshot()
            .is_some_and(|boot| boot.kind(message.channel_id.get()).is_some())
}

/// Classification needs a nonempty surface for attachment-only human messages.
pub(super) fn classification_text(text: &str, message: &Message) -> String {
    if text.is_empty() && !message.author.bot && has_attachments(message) {
        return message.attachments[0].filename.clone();
    }
    text.to_owned()
}

pub(super) async fn enqueue<A: CatchUpDiscordApi + ?Sized>(
    api: &A,
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel: ChannelId,
    message: &Message,
    mut intervention: Intervention,
    observed: crate::services::turn_orchestrator::ClaimObservation,
) -> MailboxEnqueueOutcome {
    // Ownership may have changed since the sweep began.
    if intake_route::remote_writer(provider.as_str(), channel.get()).is_some() {
        return MailboxEnqueueOutcome {
            persistence_error: Some("O execution moved to another node".into()),
            ..Default::default()
        };
    }
    if has_attachments(message) {
        match router::prepare_catch_up_uploads(shared, provider, message).await {
            Ok(uploads) => {
                intervention.pending_uploads = uploads;
                intervention.merge_consecutive = false;
            }
            Err(error) => {
                return MailboxEnqueueOutcome {
                    persistence_error: Some(error),
                    ..Default::default()
                };
            }
        }
    }
    api.enqueue_intervention(shared, provider, channel, intervention, observed)
        .await
}
