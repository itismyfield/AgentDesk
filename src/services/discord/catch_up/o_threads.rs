use std::collections::BTreeSet;

use crate::services::discord::id_bridge::{channel_info, prompt_origin};
use adk_runtime::services::discord_http::admitted;
use poise::serenity_prelude::{GuildId, GuildPagination, Message};

use super::*;
use crate::services::agent_protocol::RuntimeHandoffKind;
use crate::services::session_host::surface_policy::VerifiedSurface;
use crate::services::tui_o::cutover::{self, intake_route};
use crate::services::turn_orchestrator::retry_prompt_codec::RetryPromptContext;
use crate::services::turn_orchestrator::{ClaimObservation, Intervention};

pub(super) async fn discovery_guilds(
    http: &Arc<serenity::Http>,
    cached_guilds: Vec<GuildId>,
) -> BTreeSet<GuildId> {
    if !cached_guilds.is_empty() {
        return cached_guilds.into_iter().collect();
    }
    let mut guilds = BTreeSet::new();
    let mut after = None;
    loop {
        let limit = after.map(|_| 200);
        let page = match admitted(http.get_guilds(after.map(GuildPagination::After), limit)).await {
            Ok(page) => page,
            Err(error) => {
                tracing::debug!(%error, "catch-up could not list guilds for O threads");
                break;
            }
        };
        let page_len = page.len();
        let next = page.iter().map(|guild| guild.id).max();
        guilds.extend(page.into_iter().map(|guild| guild.id));
        if page_len < 200 || next <= after {
            break;
        }
        after = next;
    }
    guilds
}

pub(super) async fn collect<A: CatchUpDiscordApi + ?Sized>(
    api: &A,
    shared: &SharedData,
    provider: &ProviderKind,
    foreign_channels: &HashSet<u64>,
    candidates: &mut BTreeMap<u64, CatchUpChannelCandidate>,
) {
    let Some(boot) = cutover::boot_snapshot() else {
        return;
    };
    let kind = match provider {
        ProviderKind::Claude => Some(RuntimeHandoffKind::ClaudeTui),
        ProviderKind::Codex => Some(RuntimeHandoffKind::CodexTui),
        ProviderKind::Antigravity if boot.agy_acp_enabled() && boot.agy_home() => None,
        _ => return,
    };
    let Some(http) = api.discord_http() else {
        return;
    };
    let settings = shared.settings.read().await.clone();
    let parents = candidates
        .values()
        .filter(|candidate| {
            let id = candidate.channel_id.get();
            let selected = match kind {
                Some(kind) => boot.channels().contains(&id) && boot.kind(id) == Some(kind),
                None => boot.agy_channels().contains(&id),
            };
            selected && candidate_allowed(&settings, provider, candidate, foreign_channels)
        })
        .map(|candidate| candidate.channel_id.get())
        .collect::<HashSet<_>>();
    if parents.is_empty() {
        return;
    }
    let cached_guilds = shared
        .http
        .cached_serenity_ctx
        .get()
        .map(|ctx| ctx.cache.guilds())
        .unwrap_or_default();
    for guild in discovery_guilds(http, cached_guilds).await {
        for thread in super::super::thread_api::active_threads(http, guild).await {
            let info = channel_info(&thread);
            if thread.guild_id == guild
                && VerifiedSurface::checked_parent(&info).is_some_and(|id| parents.contains(&id))
                && !has_foreign_owner(foreign_channels, id_bridge::channel_id(thread.id))
                && match kind {
                    Some(_) => cutover::record_thread_child(&info),
                    None => boot.record_agy_thread(&info),
                }
            {
                insert_configured_catch_up_candidate(
                    candidates,
                    provider,
                    provider,
                    thread.id.get(),
                    None,
                );
                if let Some(candidate) = candidates.get_mut(&thread.id.get()) {
                    candidate.thread_created_at = info.thread_created;
                }
            }
        }
    }
}

pub(super) fn has_foreign_owner(foreign_channels: &HashSet<u64>, channel_id: ChannelId) -> bool {
    let channel = channel_id.get();
    foreign_channels.contains(&channel)
        || foreign_channels.contains(&cutover::writer_policy_channel(channel))
        || super::super::session_runtime::known_thread_parent(channel_id)
            .is_some_and(|parent| foreign_channels.contains(&parent))
}

pub(super) use intake_route::agy_parent;

pub(super) fn candidate_allowed(
    settings: &DiscordBotSettings,
    provider: &ProviderKind,
    candidate: &CatchUpChannelCandidate,
    foreign_channels: &HashSet<u64>,
) -> bool {
    if has_foreign_owner(foreign_channels, candidate.channel_id) {
        return false;
    }
    let channel = candidate.channel_id.get();
    let parent = policy_channel(provider, channel);
    if !settings::receives(
        ChannelId::new(parent),
        candidate.fallback_name.as_deref(),
        provider,
    ) || crate::config::remote_agents::binding(channel).is_some()
        || crate::config::remote_agents::binding(parent).is_some()
        || super::super::session_runtime::known_thread_parent(candidate.channel_id)
            .is_some_and(|id| crate::config::remote_agents::binding(id).is_some())
        || intake_route::unread_writer(provider.as_str(), channel).is_some()
    {
        return false;
    }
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
        return settings::bot_settings_allow_channel(settings, candidate.channel_id);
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

pub(super) fn policy_channel(provider: &ProviderKind, channel: u64) -> u64 {
    match provider {
        ProviderKind::Antigravity => agy_parent(channel).unwrap_or(channel),
        _ => cutover::writer_policy_channel(channel),
    }
}

pub(super) fn has_attachments(message: &Message) -> bool {
    !message.attachments.is_empty()
        && (router::intake_gate::is_forwarded(message)
            || agy_parent(message.channel_id.get()).is_some()
            || cutover::with_boot_channels(|boot| {
                boot.is_some_and(|b| b.kind(message.channel_id.get()).is_some())
            }))
}

pub(super) fn classification_text(text: &str, message: &Message) -> String {
    if text.is_empty() && has_attachments(message) {
        return message.attachments[0].filename.clone();
    }
    text.to_owned()
}

pub(super) async fn enqueue_recovered_message<A: CatchUpDiscordApi + ?Sized>(
    context: &SweepContext<'_, A>,
    (channel_id, observed): (ChannelId, ClaimObservation),
    msg: &Message,
    intervention_text: &str,
    already_noticed: bool,
    consumed: &consumed_commands::ConsumedCommands,
) -> MailboxEnqueueOutcome {
    let CatchUpDeps {
        api,
        shared,
        provider,
        ..
    } = context.deps;
    let queued_generation = crate::services::discord::runtime_store::process_generation();
    let message_id = id_bridge::message_id(msg.id);
    let source_generation = SourceMessageQueuedGeneration::new(message_id, queued_generation);
    let reply_context = match api.discord_http() {
        Some(http) => router::intake_gate::build_reply_context(http, channel_id, msg).await,
        None => None,
    };
    let mut intervention = Intervention {
        author_id: id_bridge::user_id(msg.author.id),
        author_is_bot: msg.author.bot,
        message_id,
        queued_generation,
        source_message_ids: vec![message_id],
        source_message_queued_generations: vec![source_generation],
        source_text_segments: Vec::new(),
        text: intervention_text.to_owned(),
        mode: InterventionMode::Soft,
        created_at: catch_up_intervention_created_at(
            context.scan_wall_time,
            context.scan_instant,
            message_id,
        ),
        reply_context: reply_context.and_then(|raw| RetryPromptContext::raw(Some(raw)).encode()),
        has_reply_boundary: msg.message_reference.is_some(),
        merge_consecutive: false,
        pending_uploads: Vec::new(),
    }
    .with_verified_human_origin(
        id_bridge::channel_id(msg.channel_id) == channel_id && prompt_origin(msg).verified_human(),
    );
    let enqueue = async move {
        let select = async {
            let Some(pool) = shared.pg_pool.as_ref() else {
                return Ok(None);
            };
            let Some((p, _)) = crate::db::agents::channel_selection(pool, channel_id.get()).await?
            else {
                return Ok(None);
            };
            if p == *provider {
                return Ok(None);
            }
            let target = shared.channel_runtime(channel_id, &p).await?;
            let auth = target.shared.settings.read().await;
            if !(if msg.author.bot {
                auth.allowed_bot_ids.contains(&msg.author.id.get())
            } else {
                super::super::settings::user_is_authorized(&auth, msg.author.id.get())
            }) {
                return Err("선택한 AI에 대한 권한이 없습니다.".into());
            }
            drop(auth);
            let claim = target
                .shared
                .mailbox(channel_id)
                .try_snapshot()
                .await
                .map_err(|_| "대기열을 확인하지 못했어요.")?
                .claim_observation;
            Ok::<_, super::super::Error>(Some((target, claim)))
        }
        .await;
        let (shared, provider, observed) = match &select {
            Ok(Some((target, claim))) => (&target.shared, &target.provider, *claim),
            Ok(None) => (shared, provider, observed),
            Err(error) => {
                return MailboxEnqueueOutcome {
                    persistence_error: Some(error.to_string()),
                    ..Default::default()
                };
            }
        };
        if has_attachments(msg) {
            match router::intake_dispatch::prepare_catch_up_uploads(shared, provider, msg).await {
                Ok(uploads) => intervention.pending_uploads = uploads,
                Err(error) => {
                    return MailboxEnqueueOutcome {
                        persistence_error: Some(error),
                        ..Default::default()
                    };
                }
            }
        }
        if intake_route::unread_writer(provider.as_str(), channel_id.get()).is_some() {
            return MailboxEnqueueOutcome {
                persistence_error: Some("O execution moved to another node".into()),
                ..Default::default()
            };
        }
        api.enqueue_intervention(shared, provider, channel_id, intervention, observed)
            .await
    };
    let enqueue = queue_io::input_owner::ingress::notice_claimed(already_noticed, enqueue);
    consumed.guard(enqueue, message_id, intervention_text).await
}
