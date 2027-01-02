use crate::ChannelId;
use crate::db::dispatched_sessions::hosted_execution::external;
use crate::logging::intake_stage::{self, Span};
use crate::services::chat::outbound::channel::turn_io;
use crate::services::chat::{
    self, Data, DiscordBotSettings, Error, SharedData, actions, http, ids, input, pg_wakeup,
    session_runtime, settings,
};
use crate::services::turn_summary_line::UNCONFIRMED_TITLE;
use chat::input::busy_send;
use chat::input::queue_effects;
use chat::session_runtime::scope_intake_reads;
use poise::serenity_prelude as serenity;

#[path = "receive/component_events.rs"]
mod component_events;
#[path = "receive/gate.rs"]
mod gate;
#[cfg(all(test, unix))]
#[path = "receive/live_entry_tests.rs"]
mod live_entry_tests;
#[path = "receive/remote_agent.rs"]
pub mod remote_agent;

use crate::inbound::{build_reply_context, receive, turn_message};
use crate::services::chat::turn_admission::{
    TurnMessage, should_admit_turn_message, turn_message_rejection,
};
use gate::{
    should_skip_for_missing_required_mention, should_start_attachment_only_turn,
    strip_leading_bot_mention,
};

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

pub async fn handle_command_panel(
    ctx: &serenity::Context,
    component: &serenity::ComponentInteraction,
    data: &Data,
    name: &str,
) -> Result<(), Error> {
    match name {
        _ if crate::a2ui::command::route(&component.data.custom_id).is_some() => {
            crate::a2ui::command::open(ctx, component, data).await
        }
        "node" => crate::commands::node::handle_node_picker_interaction(ctx, component, data).await,
        "sidecar" => {
            chat::sidecar_interaction::handle_sidecar_interaction(ctx, component, data).await
        }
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
    let mut position = gate::enter(data, event);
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
                if chat::session_choice::modal_submit(ctx, modal, data).await? {
                    return Ok(());
                }
                return chat::button_cards::modal_submit(ctx,modal,data).await;
            }
            if let Some(component) = interaction.as_message_component()
                && chat::user_pairing::component(ctx, component, data).await?
            {
                return Ok(());
            }
            if let Some(component) = interaction.as_message_component().filter(|c|c.guild_id.is_none())
                && chat::decisions::discussion::owned(component,&data.shared).await
            {
                chat::decisions::discussion::component(ctx,component,data).await?;
                return Ok(());
            }
            if let Some(component) = interaction
                .as_message_component()
                .filter(|component| component.guild_id.is_some())
            {
                if !component_events::interaction_allowed(ctx, data, ids::channel_id(component.channel_id), component.channel.as_ref()).await
                    && !chat::decisions::discussion::owned(component, &data.shared).await
                {
                    return Ok(());
                }
                let refused = chat::safety_refusal::component(ctx, component, data, async || {
                    crate::commands::text_commands::clear_from_component(ctx, component, data).await
                });
                if refused.await?
                    || component_events::handle_component_if_applicable(ctx, component, data).await?
                {
                    return Ok(());
                }
                if crate::a2ui::command::route(&component.data.custom_id).is_some() {
                    return crate::a2ui::command::open(ctx, component, data).await;
                }
                if crate::commands::node::is_node_picker_custom_id(&component.data.custom_id) {
                    let settings_snapshot = { data.shared.settings.read().await.clone() };
                    if !session_runtime::provider_handles_channel(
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
                if chat::sidecar_interaction::is_sidecar_custom_id(
                    &component.data.custom_id,
                ) {
                    return handle_command_panel(ctx, component, data, "sidecar").await;
                }
            }
            Ok(())
        }).await,
        serenity::FullEvent::Message { new_message } => scope_intake_reads(true, Box::pin(async {
            let mut routed = data.shared.clone();
            let route = async {
            intake_stage::mark(new_message.id.get(), "gate_enter", None);
            if new_message.guild_id.is_none() {
                return Ok(());
            }
            let channel_id = ids::channel_id(new_message.channel_id);
            #[cfg(unix)]
            if chat::subagent_card::is_output_thread(channel_id) {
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
                drop(position.take());
                tokio::select! {
                    _ = changes.changed() => {}
                    next = async {
                        tokio::time::sleep(input::dispatch::boot_custody::RECHECK).await;
                        session_runtime::restart_intake_reads();
                        session_runtime::observe_intake_channel(&turn_io(&ctx.http), channel_id).await
                    } => observation = next
                }
                position = gate::enter(data, event);
            }
            let effective = observation.effective_channel_id();
            let name = crate::services::channel_roles::config_projection::channel_name(effective.get());
            let receives = position.as_ref().map_or_else(
                || settings::receives(effective, name.as_deref(), &data.provider),
                |position| position.receives(effective, name.as_deref(), &data.provider),
            );
            if !receives { return Ok(()); }
            let forum = (observation.effective_channel_id() != channel_id).then_some(observation.effective_channel_id());
            thread_read.finish(if forum.is_some() { "thread" } else { "no_thread_proof" });
            if forum.is_some() && let Some(pool) = &data.shared.pg_pool {
                pg_wakeup::thread_opened(pool, channel_id.get()).await;
            }
            #[cfg(unix)]
            let bot = ctx.cache.current_user().id;
            #[cfg(unix)]
            if let Some(parent) = forum
                && chat::subagent_card::has_output_starter(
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
            let consumed = chat::decisions::ingress::consumes(
                ctx,
                data.shared.pg_pool.as_ref(),
                new_message,
                forum,
            )
            .await;
            decision.finish(if consumed { "consumed" } else { "ordinary" });
            if consumed {
                dedup.finish("decision_forum");
                chat::decisions::discussion::reply(new_message, data).await?;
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
            if let Some(position) = position.as_mut() { position.route().await; }
            let mut selected = data.selected(channel_id, observation.effective_channel_id(), stop, Some(new_message.id.get())).await?;
            if matches!(&handoff, http::Handoff::Ordinary) && !stop {
                let route = gate::resolve_automatic_input(
                    receiver_data, selected.as_ref().unwrap_or(receiver_data), ctx,
                    &observation, &roles, new_message, position.as_mut(),
                ).await?;
                if let Some(route) = route {
                    use crate::services::chat::models::auto::ConversationRoute;
                    if matches!(route, ConversationRoute::Stale) { return Ok(()); }
                    if let Some(position) = position.as_mut() { position.route().await; }
                    selected = receiver_data.selected(channel_id, observation.effective_channel_id(), false, Some(new_message.id.get())).await?;
                }
            }
            let data=selected.as_ref().unwrap_or(data);
            routed = data.shared.clone();
            let mut dispatch_ctx;
            let (ctx,current_bot_id)=if selected.is_some(){
                if let Some(target)=crate::services::chat::outbound::bot_http::context(&data.shared.http){(target,target.cache.current_user().id)}else{
                    dispatch_ctx=ctx.clone();
                    dispatch_ctx.http=crate::services::chat::outbound::bot_http::owner_bot(&data.shared.http)?;
                    let id=adk_runtime::services::discord_http::admitted(dispatch_ctx.http.get_current_user()).await?.id;
                    (&dispatch_ctx,id)
                }
            }else{(ctx,ctx.cache.current_user().id)};
            let received = receive(new_message);
            let turn_message = received.turn;
            let original = turn_message.message;
            if !queue_effects::try_begin_arrival(
                data,
                turn_message.channel,
                original,
                forum,
                dedup,
            )
            .await
            {
                return Ok(());
            }
            let Some((settings_snapshot, is_allowed_bot_sender)) = queue_effects::permits_sender(
                data,
                message,
                &turn_message,
                current_bot_id.get(),
                &roles,
            )
            .await else {
                return Ok(());
            };
            let user_id = turn_message.author;
            let bot_ids = roles.with_allowed(&settings_snapshot.allowed_bot_ids);

            let user_name = &new_message.author.name;
            let policy = Span::start(message, "policy_http");
            let effective_channel_id = observation.effective_channel_id();
            let allowed = selected.is_some()
                || observation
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
            if !queue_effects::available_source(data, channel_id, effective_channel_id, original, message, stop).await? {return Ok(());}
            let attachments = received.attachments;
            let Some(deferred_attachment_unbound_check) = queue_effects::requires_attachment_binding_check(
                data, &turn_io(&ctx.http), receiver, &observation, channel_id, original, !attachments.is_empty(),
            ).await else { return Ok(()); };

            let raw_text = received.text.trim();
            let (without_operational_alert_origin, _has_operational_alert_origin) =
                crate::domain::outbound::alert_origin::strip_operational_alert_origin(raw_text);
            let (sanitized_text, has_monitor_auto_turn_origin) =
                crate::services::chat::turn_admission::strip_monitor_auto_turn_origin(
                    without_operational_alert_origin.as_ref(),
                );
            let text = sanitized_text.trim();
            if actions::text_command_match::is_text_command(text) {
                drop(position.take());
            }

            if is_allowed_bot_sender && !should_admit_turn_message(
                bot_ids, &TurnMessage { content: &received.text, ..turn_message },
            ) {
                let ts = chrono::Local::now().format("%H:%M:%S");
                tracing::info!(
                    "  [{ts}] ⏭ BOT-INTAKE: skipping non-turn bot message {} in channel {}",
                    original,
                    channel_id
                );
                return Ok(());
            }

            if !queue_effects::authorize_live(data, channel_id, original, message, user_id, user_name, is_allowed_bot_sender).await {return Ok(());}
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
            let attachment_count = attachments.len();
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
                let reply_context = build_reply_context(&ctx.http, channel_id, new_message).await;
                let submission = new_submission(
                    crate::services::chat::input::IntakeOrigin::RawAttachment,
                    text,
                    reply_context,
                    attachments,
                    Vec::new(),
                );
                let attachments = Span::start(message, "attachments_route");
                let admission = input::dispatch::admit_text_intake(&deps, &submission).await;
                let placement = input::dispatch::attachment::resolve_attachment_admission(admission);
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
                    && !queue_effects::can_route_unbound_direct_session(
                        data,
                        &turn_io(&ctx.http),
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
                    attachment_count
                );
                crate::logging::intake_stage::mark(new_message.id.get(), "recv", None);
                let attachments = Span::start(message, "attachments");
                let prepared = input::dispatch::attachment::prepare_admitted_live_attachments(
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
            if actions::text_command_match::is_text_command(&cmd_text) {
                chat::record_consumed_command(
                    receiver,
                    channel_id,
                    original,
                )
                .await;
                upload_records_appended_to_session =
                    append_pending_uploads(&data.shared, channel_id, &upload_records).await;
                let command = crate::commands::text_commands::handle_text_command(
                    ctx, new_message, data, channel_id, &cmd_text,
                );
                let handled = scope_intake_reads(false, command).await?;
                if handled {
                    receiver_data.checkpoint(channel_id, original);
                    return Ok(());
                }
            }

            let restore = Span::start(message, "restore");
            input::dispatch::attachment::restore_thread_session(&deps, &turn_io(&ctx.http), channel_id, effective_channel_id).await;

            restore.finish("checked");

            let reply_context = match admitted_attachment_submission {
                Some(admitted) => admitted.request.reply_context,
                None => build_reply_context(&ctx.http, channel_id, new_message).await,
            };
            let author = &new_message.author;
            let nick = new_message.member.as_ref().and_then(|member| member.nick.as_deref());
            let live = busy_send::LiveText {
                channel_id,
                message_id: original,
                author_id: user_id,
                author_is_bot: author.bot,
                author_name: crate::services::tui_input::human_frame::display_name(
                    nick,
                    author.global_name.as_deref(),
                    &author.name,
                ),
                attachments: attachment_count,
                verified_human_origin: prompt_origin.verified_human(),
                text,
                reply_context: reply_context.as_deref(),
                has_reply_boundary,
                uploads: &upload_records,
                merge_consecutive,
            };
            input::queue_effects::finish_live_message(input::queue_effects::LiveDelivery {
                deps: &deps,
                receiver: receiver_data,
                data,
                live: &live,
                attachment_local_permit,
                event_started,
                event_message: message,
                user_name,
                submission: Box::new(|| {
                    let uploads = if upload_records_appended_to_session { Vec::new() } else { upload_records.clone() };
                    new_submission(input::IntakeOrigin::LiveMessage, text, reply_context.clone(), Vec::new(), uploads)
                }),
            }).await
            };
            let result = Box::pin(route).await;
            if position.as_mut().is_some_and(gate::IntakePosition::release_route) {
                let handoff = routed.transfer_waiting(ids::channel_id(new_message.channel_id)).await;
                result?;
                handoff?;
                return Ok(());
            }
            result
        })).await,
        _ => Ok(()),
    }
}
