use super::super::queue_reactions;
use super::super::*;
use super::queue_commit::{
    IntakeQueueCommitOutcome, IntakeQueueCommitSource, IntakeQueuePendingReactionPolicy,
    SoftInterventionCommitRequest, commit_soft_intervention_transaction,
};
use crate::db::dispatched_sessions::hosted_execution::external;
use crate::logging::intake_stage::{self, Span};
use crate::services::chat::outbound::channel::turn_io;
use crate::services::turn_summary_line::UNCONFIRMED_TITLE;
use poise::serenity_prelude as serenity;

#[path = "../chat/input/busy_send.rs"]
pub mod busy_inject;
#[path = "../chat/input/busy_queue.rs"]
pub mod busy_queue;
#[path = "receive/component_events.rs"]
mod component_events;
#[path = "receive/gate.rs"]
mod gate;
#[cfg(all(test, unix))]
#[path = "receive/live_entry_tests.rs"]
mod live_entry_tests;
#[path = "receive/queue_effects.rs"]
mod queue_effects;
#[path = "receive/remote_agent.rs"]
pub mod remote_agent;
#[path = "receive/reply_context.rs"]
mod reply_context;

pub(in crate::services::chat) use gate::{
    TurnBotIds, TurnMessageRejection, forwarded_message, is_forwarded,
    should_skip_for_missing_required_mention, turn_message_rejection,
};

use super::super::session_runtime::scope_intake_reads;
use gate::{
    should_admit_turn_message, should_start_attachment_only_turn, strip_leading_bot_mention,
};
use queue_effects::IntakeGateQueueEffects;
pub(in crate::services::chat) use reply_context::{build_reply_context, thread_starter};

impl Data {
    pub(super) fn checkpoint(&self, channel: ChannelId, message: MessageId) -> u64 {
        super::super::advance_last_message_checkpoint(
            &self.shared,
            &self.provider,
            channel,
            message,
        )
    }
}

async fn report_queue_save_failure(
    ctx: &serenity::Context,
    data: &Data,
    commit: &IntakeQueueCommitOutcome,
) -> Result<(), Error> {
    if !commit.failed() {
        return Ok(());
    }
    super::super::discord_io::rate_limit_wait(&data.shared.api_timestamps, commit.channel_id).await;
    let _ = super::super::http::send_notice(
        &ctx.http,
        commit.channel_id,
        "접수 여부를 확인하지 못했어요. 잠시 뒤에도 답이 없으면 다시 보내 주세요.",
        UNCONFIRMED_TITLE,
        None,
    )
    .await;
    Err(format!(
        "message queue save failed in channel {} for message {}",
        commit.channel_id, commit.message_id
    )
    .into())
}

async fn append_pending_uploads(
    shared: &std::sync::Arc<SharedData>,
    channel_id: ChannelId,
    upload_records: &[crate::services::cluster::attachment_transfer::uploads::Upload],
) -> bool {
    if upload_records.is_empty() {
        return true;
    }
    let mut data = shared.core.lock().await;
    if let Some(session) = data.sessions.get_mut(&channel_id) {
        session
            .pending_uploads
            .extend(upload_records.iter().cloned());
        true
    } else {
        false
    }
}

fn session_has_usable_path(session: Option<&DiscordSession>) -> bool {
    session
        .and_then(|session| session.current_path.as_deref())
        .is_some_and(|path| !path.trim().is_empty())
}

async fn has_direct_runtime_session(
    data: &Data,
    channel_id: ChannelId,
    effective_channel_id: ChannelId,
) -> bool {
    let core = data.shared.core.lock().await;
    session_has_usable_path(core.sessions.get(&channel_id))
        || (effective_channel_id != channel_id
            && session_has_usable_path(core.sessions.get(&effective_channel_id)))
}

async fn can_route_unbound_direct_session(
    data: &Data,
    ctx: &serenity::Context,
    channel_id: ChannelId,
    effective_channel_id: ChannelId,
) -> bool {
    if has_direct_runtime_session(data, channel_id, effective_channel_id).await {
        return true;
    }

    auto_restore_session_force(&data.shared, channel_id, &turn_io(&ctx.http)).await;
    if effective_channel_id != channel_id {
        auto_restore_session_force(&data.shared, effective_channel_id, &turn_io(&ctx.http)).await;
    }

    has_direct_runtime_session(data, channel_id, effective_channel_id).await
}

pub async fn handle_command_panel(
    ctx: &serenity::Context,
    component: &serenity::ComponentInteraction,
    data: &Data,
    name: &str,
) -> Result<(), Error> {
    match name {
        _ if a2ui::command::route(&component.data.custom_id).is_some() => {
            a2ui::command::open(ctx, component, data).await
        }
        "node" => actions::node::handle_node_picker_interaction(ctx, component, data).await,
        "sidecar" => sidecar_interaction::handle_sidecar_interaction(ctx, component, data).await,
        "model" => component_events::apply_model_picker(ctx, component, data).await,
        _ => Ok(()),
    }
}

pub async fn handle_event(
    ctx: &serenity::Context,
    event: &serenity::FullEvent,
    data: &Data,
) -> Result<(), Error> {
    let event_started = std::time::Instant::now();
    let mut position = gate::IntakePosition::enter(ctx, data, event);
    match event {
        serenity::FullEvent::ThreadUpdate { new: thread, .. }
        | serenity::FullEvent::ThreadCreate { thread } => {
            if thread.thread_metadata.as_ref().is_some_and(|meta| !meta.archived && !meta.locked)
                && let Some(pool) = &data.shared.pg_pool
            {
                pg_wakeup::thread_opened(pool, thread.id.get()).await;
            }
            Ok(())
        }
        serenity::FullEvent::ThreadDelete { thread, .. } => {
            if let Some(pool) = &data.shared.pg_pool {
                external::request_release_on_delete(
                    pool,
                    &thread.id.to_string(),
                    &data.provider,
                    &data.shared.token_hash,
                )
                .await?;
            }
            Ok(())
        }
        serenity::FullEvent::InteractionCreate { interaction } => scope_intake_reads(false, async {
            if let Some(modal)=interaction.as_modal_submit().filter(|m|m.guild_id.is_some()){
                if !component_events::interaction_allowed(ctx, data, ids::channel_id(modal.channel_id), modal.channel.as_ref()).await {
                    return Ok(());
                }
                #[cfg(unix)]
                if super::super::session_choice::modal_submit(ctx, modal, data).await? {
                    return Ok(());
                }
                return super::super::button_cards::modal_submit(ctx,modal,data).await;
            }
            if let Some(component) = interaction.as_message_component()
                && super::super::user_pairing::component(ctx, component, data).await?
            {
                return Ok(());
            }
            if let Some(component) = interaction.as_message_component().filter(|c|c.guild_id.is_none())
                && super::super::decisions::discussion::owned(component,&data.shared).await
            {
                super::super::decisions::discussion::component(ctx,component,data).await?;
                return Ok(());
            }
            if let Some(component) = interaction
                .as_message_component()
                .filter(|component| component.guild_id.is_some())
            {
                if !component_events::interaction_allowed(ctx, data, ids::channel_id(component.channel_id), component.channel.as_ref()).await
                    && !super::super::decisions::discussion::owned(component, &data.shared).await
                {
                    return Ok(());
                }
                let refused = super::super::safety_refusal::component(ctx, component, data, async || {
                    actions::text_commands::clear_from_component(ctx, component, data).await
                });
                if refused.await?
                    || component_events::handle_component_if_applicable(ctx, component, data).await?
                {
                    return Ok(());
                }
                if a2ui::command::route(&component.data.custom_id).is_some() {
                    return a2ui::command::open(ctx, component, data).await;
                }
                if super::super::actions::node::is_node_picker_custom_id(&component.data.custom_id) {
                    let settings_snapshot = { data.shared.settings.read().await.clone() };
                    if !super::super::provider_handles_channel(
                        &turn_io(&ctx.http),
                        &data.provider,
                        &settings_snapshot,
                        ids::channel_id(component.channel_id),
                    )
                    .await
                    {
                        let ts = chrono::Local::now().format("%H:%M:%S");
                        tracing::info!(
                            "  [{ts}] ⏭ COMPONENT-GUARD: skipping node picker in channel {} for provider {}",
                            component.channel_id,
                            data.provider.as_str()
                        );
                        return Ok(());
                    }
                    return handle_command_panel(ctx, component, data, "node").await;
                }
                if super::super::sidecar_interaction::is_sidecar_custom_id(
                    &component.data.custom_id,
                ) {
                    return handle_command_panel(ctx, component, data, "sidecar").await;
                }
            }
            Ok(())
        }).await,
        serenity::FullEvent::Message { new_message } => scope_intake_reads(true, Box::pin(async {
            let route = async {
            intake_stage::mark(new_message.id.get(), "gate_enter", None);
            if new_message.guild_id.is_none() {
                return Ok(());
            }
            let channel_id = ids::channel_id(new_message.channel_id);
            #[cfg(unix)]
            if super::super::subagent_card::is_output_thread(channel_id) {
                return Ok(());
            }
            let message = new_message.id.get();
            let dedup = Span::start(message, "dedup");
            let thread_read = Span::start(message, "dedup_thread_http");
            let mut changes = data.shared.restart.grant_fence().changes();
            let mut observation = session_runtime::observe_intake_channel(&turn_io(&ctx.http), channel_id).await;
            loop {
                let owned = settings::has_configured_channel_binding(observation.effective_channel_id(), None);
                match observation.read_completed() {
                    Ok(true) => break,
                    _ if owned => break,
                    Err(_) if crate::config::remote_agents::binding(channel_id.get()).is_some() => break,
                    Err(error) if matches!(error.status, Some(403 | 404)) => return Ok(()),
                    Ok(false) => return Ok(()),
                    _ => {}
                }
                if data.shared.restart.shutting_down.load(std::sync::atomic::Ordering::Acquire) {
                    return Ok(());
                }
                drop(position);
                tokio::select! {
                    _ = changes.changed() => {}
                    next = async {
                        tokio::time::sleep(super::dispatch::boot_custody::RECHECK).await;
                        session_runtime::restart_intake_reads();
                        session_runtime::observe_intake_channel(&turn_io(&ctx.http), channel_id).await
                    } => observation = next
                }
                position = gate::IntakePosition::enter(ctx, data, event);
            }
            if !settings::receives(observation.effective_channel_id(),crate::services::channel_roles::config_projection::channel_name(observation.effective_channel_id().get()).as_deref(),&data.provider){return Ok(())}
            let forum = (observation.effective_channel_id() != channel_id).then_some(observation.effective_channel_id());
            thread_read.finish(if forum.is_some() { "thread" } else { "no_thread_proof" });
            if forum.is_some() && let Some(pool) = &data.shared.pg_pool {
                pg_wakeup::thread_opened(pool, channel_id.get()).await;
            }
            #[cfg(unix)]
            let bot = ctx.cache.current_user().id;
            #[cfg(unix)]
            if let Some(parent) = forum
                && super::super::subagent_card::has_output_starter(
                    &ctx.http,
                    data.shared.pg_pool.as_ref(),
                    bot,
                    parent,
                    channel_id,
                ).await
            {
                return Ok(());
            }
            let decision = Span::start(message, "decision_forum");
            let consumed = super::super::decisions::ingress::consumes(
                ctx,
                data.shared.pg_pool.as_ref(),
                new_message,
                forum,
            )
            .await;
            decision.finish(if consumed { "consumed" } else { "ordinary" });
            if consumed {
                dedup.finish("decision_forum");
                super::super::decisions::discussion::reply(new_message, data).await?;
                return Ok(());
            }
            let ids = Span::start(message, "sender_identity");
            let roles = gate::LiveBotRoles::resolve(&data.shared).await;
            ids.finish("checked");
            let handoff = http::original_handoff(data.shared.pg_pool.as_ref(), new_message, roles.with_allowed(&[]).command).await?;
            let new_message = match &handoff {
                http::Handoff::Ordinary => new_message,
                http::Handoff::Received(message) => message.as_ref(),
                http::Handoff::Duplicate => return Ok(()),
            };
            if remote_agent::consumes(ctx, data, new_message, &observation).await? {
                dedup.finish("remote_mailbox");
                return Ok(());
            }
            let receiver_data=data;
            let receiver=&data.provider;
            if data.shared.receiver_gate.current() == crate::services::tui_o::ownership::GatewayOwnership::Lost {
                return Ok(());
            }
            if observation.validate(receiver,&*data.shared.settings.read().await,Some(false)).is_err(){return Ok(())}
            let stop = actions::text_command_match::is_stop_command(new_message.content.trim());
            let mut selected = data.selected(channel_id, observation.effective_channel_id(), stop, Some(new_message.id.get())).await?;
            if matches!(&handoff, http::Handoff::Ordinary) && !stop {
                let route = gate::resolve_automatic_input(
                    receiver_data, selected.as_ref().unwrap_or(receiver_data), ctx,
                    &observation, &roles, new_message, position.as_ref(),
                ).await?;
                if let Some(route) = route {
                    use crate::services::chat::models::auto::ConversationRoute;
                    if matches!(route, ConversationRoute::Stale) { return Ok(()); }
                    selected = receiver_data.selected(channel_id, observation.effective_channel_id(), false, Some(new_message.id.get())).await?;
                    if let ConversationRoute::Assigned(assignment) = route {
                        let chosen = selected.as_ref().unwrap_or(receiver_data);
                        if chosen.provider != assignment.provider { return Ok(()); }
                    }
                }
            }
            let data=selected.as_ref().unwrap_or(data);
            let mut dispatch_ctx;
            let (ctx,current_bot_id)=if selected.is_some(){
                if let Some(target)=crate::services::chat::outbound::bot_http::context(&data.shared.http){(target,target.cache.current_user().id)}else{
                    dispatch_ctx=ctx.clone();
                    dispatch_ctx.http=crate::services::chat::outbound::bot_http::owner_bot(&data.shared.http)?;
                    let id=adk_runtime::services::discord_http::admitted(dispatch_ctx.http.get_current_user()).await?.id;
                    (&dispatch_ctx,id)
                }
            }else{(ctx,ctx.cache.current_user().id)};
            let now = std::time::Instant::now();
            let entries = &data.shared.dispatch.intake_dedup;
            gate::sweep_message_ids(entries, now);
            let original = ids::message_id(new_message.id);
            let arrival = gate::admit_message_id(
                entries,
                &data.provider,
                original,
                forum,
                now,
                gate::parent_owns_message(&data.shared, forum, original),
            )
            .await;
            use gate::Arrival;
            dedup.finish(match arrival {
                Arrival::First => "first",
                Arrival::Promoted => "promoted",
                Arrival::ParentOwns => "parent_owned",
                Arrival::Duplicate => "duplicate",
                Arrival::Changed => "stamp_changed",
            });
            if !matches!(arrival, Arrival::First | Arrival::Promoted) {
                let ts = chrono::Local::now().format("%H:%M:%S");
                tracing::info!(
                    "  [{ts}] ⏭ MSG-DEDUP: skipping message {} in channel {} ({arrival:?})",
                    original,
                    new_message.channel_id
                );
                return Ok(());
            }

            let policy = Span::start(message, "message_policy");
            let settings_snapshot = {
                intake_stage::lock_wait("gate_settings_lock", data.shared.settings.read())
                    .await
                    .clone()
            };
            let bot_ids = roles.with_allowed(&settings_snapshot.allowed_bot_ids);
            let user_id = ids::user_id(new_message.author.id);
            let is_allowed_bot_sender = bot_ids.is_known_sender(user_id.get());
            if let Some(reason) = turn_message_rejection(
                new_message,
                Some(current_bot_id.get()),
                data.shared.known_slash_commands.get(),
                bot_ids,
            ) {
                policy.finish("rejected");
                tracing::info!(
                    ?reason,
                    message_id = new_message.id.get(),
                    channel_id = new_message.channel_id.get(),
                    "skipping Discord message before turn intake"
                );
                return Ok(());
            }
            policy.finish("accepted");
            intake_stage::mark(message, "intake", None);

            if !is_allowed_bot_sender && (new_message.author.bot || bot_ids.notify == Some(user_id.get())) {
                return Ok(());
            }

            let user_name = &new_message.author.name;
            let policy = Span::start(message, "policy_http");
            let effective_channel_id = observation.effective_channel_id();
            let allowed = observation
                .validate(&data.provider, &settings_snapshot, Some(false))
                .is_ok();
            policy.finish(if allowed { "accepted" } else { "rejected" });
            if !allowed {
                return Ok(());
            }
            if should_skip_for_missing_required_mention(
                &settings_snapshot,
                effective_channel_id,
                &new_message.content,
                current_bot_id,
            ) {
                let ts = chrono::Local::now().format("%H:%M:%S");
                tracing::info!(
                    "  [{ts}] ⏭ MENTION-GUARD: skipping message {} in channel {} (effective {}) because bot mention is required",
                    original,
                    channel_id,
                    effective_channel_id,
                );
                return Ok(());
            }
            let parent = (effective_channel_id != channel_id).then_some(effective_channel_id);
            let source = Span::start(message, "source_proof");
            let taken =
                busy_inject::already_taken(&data.provider, channel_id, parent, original);
            source.finish(if taken { "already_taken" } else { "available" });
            if taken || match &data.shared.pg_pool {
                Some(pool) if !stop => crate::db::turns::discord_input_recorded(pool, channel_id.get(), original.get()).await?,
                _ => false,
            } {
                return Ok(());
            }
            let forwarded = forwarded_message(new_message);
            let new_message = forwarded.as_deref().unwrap_or(new_message);
            let mut deferred_attachment_unbound_check = false;
            let binding = Span::start(message, "policy_binding");
            let status = session_runtime::resolve_intake_channel_binding_status(
                &turn_io(&ctx.http),
                receiver,
                &observation,
            )
            .await;
            binding.finish(match status {
                RuntimeChannelBindingStatus::Owned => "owned",
                RuntimeChannelBindingStatus::Unowned => "unowned",
                RuntimeChannelBindingStatus::Unknown => "unknown",
            });
            match status {
                RuntimeChannelBindingStatus::Owned => {}
                RuntimeChannelBindingStatus::Unowned => {
                    if !new_message.attachments.is_empty() {
                        deferred_attachment_unbound_check = true;
                    } else if can_route_unbound_direct_session(
                        data,
                        ctx,
                        channel_id,
                        effective_channel_id,
                    )
                    .await
                    {
                        let ts = chrono::Local::now().format("%H:%M:%S");
                        tracing::info!(
                            "  [{ts}] ↪ BINDING-GUARD: allowing unbound channel {} (effective {}) because a direct session exists",
                            channel_id,
                            effective_channel_id
                        );
                    } else {
                        let ts = chrono::Local::now().format("%H:%M:%S");
                        tracing::info!(
                            "  [{ts}] ⏭ BINDING-GUARD: skipping message {} in unbound channel {} (effective {})",
                            original,
                            channel_id,
                            effective_channel_id
                        );
                        return Ok(());
                    }
                }
                RuntimeChannelBindingStatus::Unknown => {
                    let ts = chrono::Local::now().format("%H:%M:%S");
                    tracing::warn!(
                        "  [{ts}] ⏭ BINDING-GUARD: skipping message {} because channel binding lookup failed for {} (effective {})",
                        original,
                        channel_id,
                        effective_channel_id
                    );
                    return Ok(());
                }
            }

            let raw_text = new_message.content.trim();
            let (without_operational_alert_origin, _has_operational_alert_origin) =
                crate::domain::outbound::alert_origin::strip_operational_alert_origin(raw_text);
            let (sanitized_text, has_monitor_auto_turn_origin) =
                crate::services::chat::turn_admission::strip_monitor_auto_turn_origin(
                    without_operational_alert_origin.as_ref(),
                );
            let text = sanitized_text.trim();
            if super::super::actions::is_text_command(text) {
                drop(position.take());
            }

            if is_allowed_bot_sender && !should_admit_turn_message(bot_ids, new_message) {
                let ts = chrono::Local::now().format("%H:%M:%S");
                tracing::info!(
                    "  [{ts}] ⏭ BOT-INTAKE: skipping non-turn bot message {} in channel {}",
                    original,
                    channel_id
                );
                return Ok(());
            }

            let is_allowed_bot = is_allowed_bot_sender;
            let auth = Span::start(message, "auth");
            let authorized =
                is_allowed_bot || check_auth(user_id, user_name, &data.shared, &data.token).await;
            auth.finish(if is_allowed_bot {
                "allowed_automation"
            } else if authorized {
                "authorized"
            } else {
                "rejected"
            });
            if !authorized {
                return Ok(());
            }
            if !is_allowed_bot {
                crate::services::chat::button_cards::auto::received(data.shared.pg_pool.as_ref(), channel_id, original).await;
            }
            use crate::services::cluster::intake_turn::IntakePromptOrigin;
            let prompt_origin = if is_allowed_bot_sender {
                IntakePromptOrigin::Unknown
            } else {
                crate::services::chat::ids::prompt_origin(new_message)
            };
            if gate::left_for_remote_writer(data, channel_id.get()) {
                return Ok(());
            }

            let deps = crate::services::chat::queue::transport::IntakeDeps {
                io: turn_io(&ctx.http),
                cache: Some(crate::services::chat::outbound::bot_http::channel_cache(&ctx.cache)),
                ctx_for_chained_dispatch: Some(turn_io(&ctx.http)),
                shared: &data.shared,
                token: &data.token,
            };
            let attachments = super::start::attachments::describe_attachments(new_message);
            let has_reply_boundary = new_message.message_reference.is_some();
            let merge_consecutive = false;
            let new_submission = |origin, text: &str, reply_context, attachments, preloaded_uploads| {
                crate::services::chat::input::IntakeSubmission {
                    provider: data.provider.clone(),
                    request: crate::services::chat::input::IntakeRequest {
                        intake_outbox_id: None,
                        channel_id,
                        user_msg_id: original,
                        source_message_ids: Vec::new(),
                        request_owner: user_id,
                        request_owner_name: user_name.to_string(),
                        user_text: text.to_string(),
                        reply_to_user_message: false,
                        defer_watcher_resume: false,
                        wait_for_completion: false,
                        merge_consecutive,
                        reply_context,
                        has_reply_boundary,
                        dm_hint: Some(false),
                        turn_kind: crate::services::chat::input::TurnKind::Foreground,
                        prompt_origin,
                        preserve_on_cancel: false,
                    },
                    origin,
                    has_nonportable_uploads: false,
                    attachments,
                    preloaded_uploads,
                    owner: None,
                }
            };
            let mut attachment_local_permit = None;
            let mut admitted_attachment_submission = None;
            if !attachments.is_empty() {
                let reply_context = build_reply_context(&ctx.http, data.shared.pg_pool.as_ref(), channel_id, new_message).await;
                let submission = new_submission(
                    crate::services::chat::input::IntakeOrigin::RawAttachment,
                    text,
                    reply_context,
                    attachments,
                    Vec::new(),
                );
                let attachments = Span::start(message, "attachments_route");
                if let Some(position) = &position {
                    position.wait().await;
                }
                let admission = super::dispatch::admit_text_intake(&deps, &submission).await;
                let placement = super::dispatch::attachment::resolve_attachment_admission(admission);
                attachments.finish(if placement.is_ok() {
                    "local"
                } else {
                    "nonlocal"
                });
                match placement {
                    Ok(permit) => {
                        attachment_local_permit = Some(permit);
                        admitted_attachment_submission = Some(submission);
                    }
                    Err(nonlocal) => {
                        let finish = crate::services::chat::input::finish_nonlocal_attachment_admission;
                        return finish(&deps, nonlocal, submission, receiver_data).await;
                    }
                }

                if deferred_attachment_unbound_check
                    && !can_route_unbound_direct_session(
                        data,
                        ctx,
                        channel_id,
                        effective_channel_id,
                    )
                    .await
                {
                    let ts = chrono::Local::now().format("%H:%M:%S");
                    tracing::info!(
                        "  [{ts}] ⏭ BINDING-GUARD: skipping message {} in unbound channel {} (effective {})",
                        original,
                        channel_id,
                        effective_channel_id
                    );
                    return Ok(());
                }
            }

            let upload_records = if let Some(permit) = attachment_local_permit.as_ref() {
                let ts = chrono::Local::now().format("%H:%M:%S");
                tracing::info!(
                    "  [{ts}] ◀ [{user_name}] Upload: {} file(s)",
                    new_message.attachments.len()
                );
                crate::logging::intake_stage::mark(new_message.id.get(), "recv", None);
                let attachments = Span::start(message, "attachments");
                let prepared = super::dispatch::attachment::prepare_admitted_live_attachments(
                    &deps,
                    permit,
                    channel_id,
                    effective_channel_id,
                    &admitted_attachment_submission
                        .as_ref()
                        .expect("local attachment admission keeps its submission")
                        .attachments,
                )
                .await;
                attachments.finish(if prepared.is_ok() {
                    "prepared"
                } else {
                    "failed"
                });
                prepared?
            } else {
                Vec::new()
            };
            let mut upload_records_appended_to_session = false;

            let attachment_only_turn =
                should_start_attachment_only_turn(text, upload_records.len());
            let text = if attachment_only_turn { "" } else { text };
            if text.is_empty() && !attachment_only_turn {
                return Ok(());
            }

            if has_monitor_auto_turn_origin {
                let ts = chrono::Local::now().format("%H:%M:%S");
                tracing::info!(
                    "  [{ts}] ⏭ MONITOR-AUTO-TURN: dropping bot-authored monitor relay {} in channel {}",
                    original,
                    channel_id
                );
                return Ok(());
            }

            let cmd_text = strip_leading_bot_mention(text);
            if super::super::actions::is_text_command(&cmd_text) {
                super::super::catch_up::consumed_commands::record(
                    receiver,
                    channel_id,
                    original,
                )
                .await;
                upload_records_appended_to_session =
                    append_pending_uploads(&data.shared, channel_id, &upload_records).await;
                let command = actions::text_commands::handle_text_command(
                    ctx, new_message, data, channel_id, &cmd_text,
                );
                let handled = scope_intake_reads(false, command).await?;
                if handled {
                    receiver_data.checkpoint(channel_id, original);
                    return Ok(());
                }
            }

            let restore = Span::start(message, "restore");
            super::dispatch::attachment::restore_thread_session(&deps, &turn_io(&ctx.http), channel_id, effective_channel_id).await;

            restore.finish("checked");

            let reply_context = match admitted_attachment_submission {
                Some(admitted) => admitted.request.reply_context,
                None => build_reply_context(&ctx.http, data.shared.pg_pool.as_ref(), channel_id, new_message).await,
            };
            let author = &new_message.author;
            let nick = new_message.member.as_ref().and_then(|member| member.nick.as_deref());
            let live = busy_inject::LiveText {
                channel_id,
                message_id: original,
                author_id: user_id,
                author_is_bot: author.bot,
                author_name: crate::services::tui_input::human_frame::display_name(
                    nick,
                    author.global_name.as_deref(),
                    &author.name,
                ),
                attachments: new_message.attachments.len(),
                verified_human_origin: prompt_origin.verified_human(),
                text,
                reply_context: reply_context.as_deref(),
                has_reply_boundary,
                uploads: &upload_records,
                merge_consecutive,
            };
            let actor = Span::start(message, "owner_actor");
            let adoption =
                queue::input_owner::ingress::adopt(&data.shared, &data.provider, channel_id)
                    .await;
            actor.finish(match adoption {
                Ok(true) => "owned",
                Ok(false) => "not_owned",
                Err(_) => "unreadable",
            });
            let ordered = data.provider == crate::domain::provider::ProviderKind::Antigravity;
            let preceding = position.as_ref().filter(|_| attachment_local_permit.is_none());
            if ordered && let Some(position) = preceding {
                position.wait().await;
            }
            if busy_inject::offered((receiver_data, data), &live).await {
                return Ok(());
            }
            if !ordered && let Some(position) = preceding {
                position.wait().await;
            }

            let direct = adoption == Ok(true)
                && crate::services::tui_o::cutover::owns_output(channel_id.get());
            if data.shared.channel_restart_recovery_pending(channel_id) || !data.shared.ready_for_input(channel_id, false).await {
                let mut queue_effects = IntakeGateQueueEffects { receiver: receiver_data, data };
                let commit = commit_soft_intervention_transaction(
                    &mut queue_effects,
                    SoftInterventionCommitRequest {
                        source: IntakeQueueCommitSource::ReconcileGate,
                        intervention: busy_queue::spec(&live),
                        pending_reaction: IntakeQueuePendingReactionPolicy::Static(
                            queue_reactions::QUEUE_RECONCILE_PENDING_REACTION,
                        ),
                    },
                )
                .await;
                drop(position);
                report_queue_save_failure(ctx, data, &commit).await?;
                return Ok(());
            }

            if data
                .shared
                .restart
                .restart_pending
                .load(std::sync::atomic::Ordering::Relaxed)
                || (!direct && data.shared.restart.input_grants.stopped())
            {
                let is_shutting_down = data
                    .shared
                    .restart
                    .shutting_down
                    .load(std::sync::atomic::Ordering::Relaxed);

                let mut queue_effects = IntakeGateQueueEffects { receiver: receiver_data, data };
                let commit = commit_soft_intervention_transaction(
                    &mut queue_effects,
                    SoftInterventionCommitRequest {
                        source: IntakeQueueCommitSource::DrainMode,
                        intervention: busy_queue::spec(&live),
                        pending_reaction: IntakeQueuePendingReactionPolicy::QueueState,
                    },
                )
                .await;
                drop(position);

                if !commit.accepted() {
                    crate::services::chat::input::lost_notice::notify_if_lost(
                        &data.shared,
                        (channel_id, original),
                        &commit.mailbox_outcome,
                        "drain_mode",
                    )
                    .await;
                    return Ok(());
                }
                tracing::info!(
                    channel_id = channel_id.get(),
                    message_id = new_message.id.get(),
                    shutting_down = is_shutting_down,
                    global_stop = data.shared.restart.input_grants.stopped(),
                    "restart drain retained queued input"
                );

                if is_shutting_down && commit.checkpoint_advanced() {
                    bot_runtime::persist_last_message_checkpoints(&receiver_data.shared, receiver);
                }
                return Ok(());
            }

            let ts = chrono::Local::now().format("%H:%M:%S");
            let preview = truncate_str(text, 60);
            tracing::info!("  [{ts}] ◀ [{user_name}] {preview}");
            if attachment_local_permit.is_none() {
                crate::logging::intake_stage::mark(new_message.id.get(), "recv", None);
            }
            let trace = crate::logging::intake_timing::begin(new_message.id.get(), event_started);

            let checkpoint = move || {
                drop(position);
                receiver_data.checkpoint(channel_id, original);
            };
            let preloaded_uploads = if upload_records_appended_to_session {
                Vec::new()
            } else {
                upload_records.clone()
            };
            let submission = new_submission(
                crate::services::chat::input::IntakeOrigin::LiveMessage,
                text,
                reply_context,
                Vec::new(),
                preloaded_uploads,
            );
            use tracing::Instrument as _;
            if let Some(permit) = attachment_local_permit {
                super::dispatch::finish_admitted_local(&deps, permit, submission)
                    .instrument(trace)
                    .await?;
                checkpoint();
            } else {
                crate::services::chat::input::dispatch_live_text_intake(&deps, submission, Box::new(checkpoint))
                    .instrument(trace)
                    .await?;
            }
            Ok::<_, Error>(())
            };
            Box::pin(route).await?;
            Ok(())
        })).await,
        _ => Ok(()),
    }
}
