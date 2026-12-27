use super::super::*;
use super::intake_queue_transaction::{
    IntakeQueueCommitSource, commit_soft_intervention_transaction,
};
use crate::logging::intake_stage::{self, Span};

pub(super) mod busy_inject;
mod component_events;
#[cfg(all(test, unix))]
mod decision_guard_tests;
mod gate;
#[cfg(all(test, unix))]
mod live_entry_tests;
pub(super) mod queue_effects;
mod remote_agent;
mod reply_context;

pub(in crate::services::discord) use gate::{
    TurnBotIds, TurnMessageRejection, forwarded_message, is_forwarded,
    should_skip_for_missing_required_mention, turn_message_rejection,
};

use super::super::session_runtime::scope_intake_reads;
use gate::{
    should_admit_turn_message, should_start_attachment_only_turn, strip_leading_bot_mention,
};
pub(in crate::services::discord) use reply_context::build_reply_context;
pub(in crate::services::discord::router) use reply_context::thread_starter_context;

async fn append_pending_uploads(
    shared: &std::sync::Arc<SharedData>,
    channel_id: serenity::ChannelId,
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
    channel_id: serenity::ChannelId,
    effective_channel_id: serenity::ChannelId,
) -> bool {
    let core = data.shared.core.lock().await;
    session_has_usable_path(core.sessions.get(&channel_id))
        || (effective_channel_id != channel_id
            && session_has_usable_path(core.sessions.get(&effective_channel_id)))
}

async fn can_route_unbound_direct_session(
    data: &Data,
    ctx: &serenity::Context,
    channel_id: serenity::ChannelId,
    effective_channel_id: serenity::ChannelId,
) -> bool {
    if has_direct_runtime_session(data, channel_id, effective_channel_id).await {
        return true;
    }

    auto_restore_session_force(&data.shared, channel_id, ctx).await;
    if effective_channel_id != channel_id {
        auto_restore_session_force(&data.shared, effective_channel_id, ctx).await;
    }

    has_direct_runtime_session(data, channel_id, effective_channel_id).await
}

pub(in crate::services::discord) async fn handle_command_panel(
    ctx: &serenity::Context,
    component: &serenity::ComponentInteraction,
    data: &Data,
    name: &str,
) -> Result<(), Error> {
    match name {
        "node" => commands::handle_node_picker_interaction(ctx, component, data).await,
        "sidecar" => sidecar_interaction::handle_sidecar_interaction(ctx, component, data).await,
        "model" => component_events::apply_model_picker(ctx, component, data).await,
        _ => Ok(()),
    }
}

pub(in crate::services::discord) async fn handle_event(
    ctx: &serenity::Context,
    event: &serenity::FullEvent,
    data: &Data,
) -> Result<(), Error> {
    let event_started = std::time::Instant::now();
    let _order = if let serenity::FullEvent::Message { new_message } = event {
        intake_stage::mark(new_message.id.get(), "gate_enter", None);
        let channel = new_message.channel_id;
        if new_message.guild_id.is_some()
            && !settings::has_configured_channel_binding(channel, None)
        {
            let lock = data.shared.dispatch.cold_intake.lock(channel);
            match lock.clone().try_lock_owned() {
                Ok(guard) => session_runtime::known_thread_parent(channel)
                    .is_none()
                    .then_some(guard),
                Err(_) => Some(lock.lock_owned().await),
            }
        } else {
            None
        }
    } else {
        None
    };
    match event {
        serenity::FullEvent::InteractionCreate { interaction } => scope_intake_reads(false, async {
            if let Some(modal)=interaction.as_modal_submit().filter(|m|m.guild_id.is_some()){
                if !component_events::interaction_allowed(ctx, data, modal.channel_id, modal.channel.as_ref()).await {
                    return Ok(());
                }
                return super::super::chat_cards::modal_submit(ctx,modal,data).await;
            }
            if let Some(component) = interaction.as_message_component()
                && super::super::user_pairing::component(ctx, component, data).await?
            {
                return Ok(());
            }
            if let Some(component) = interaction
                .as_message_component()
                .filter(|component| component.guild_id.is_some())
            {
                if !component_events::interaction_allowed(ctx, data, component.channel_id, component.channel.as_ref()).await
                    && !super::super::decisions::discussion::owned(component, &data.shared).await
                {
                    return Ok(());
                }
                if super::message_handler::handle_refusal_choice(ctx, component, data).await?
                    || component_events::handle_component_if_applicable(ctx, component, data).await?
                {
                    return Ok(());
                }
                if super::super::commands::is_node_picker_custom_id(&component.data.custom_id) {
                    let settings_snapshot = { data.shared.settings.read().await.clone() };
                    if !super::super::provider_handles_channel(
                        ctx,
                        &data.provider,
                        &settings_snapshot,
                        component.channel_id,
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
            if new_message.guild_id.is_none() {
                return Ok(());
            }
            #[cfg(unix)]
            if super::super::subagent_card::is_output_thread(new_message.channel_id) {
                return Ok(());
            }
            let message = new_message.id.get();
            let dedup = Span::start(message, "dedup");
            let thread_read = Span::start(message, "dedup_thread_http");
            let channel_id = new_message.channel_id;
            let mut changes = data.shared.restart.grant_fence().changes();
            let mut observation = session_runtime::observe_intake_channel(&ctx.http, channel_id).await;
            loop {
                let owned = settings::has_configured_channel_binding(observation.effective_channel_id(), None);
                match observation.read_completed() {
                    Ok(true) => break,
                    _ if owned => break,
                    Err(_) if crate::config::remote_agents::binding(channel_id.get()).is_some() => break,
                    Err(serenity::Error::Http(error)) if error.status_code().is_some_and(|status| matches!(status.as_u16(), 403 | 404)) => return Ok(()),
                    Ok(false) => return Ok(()),
                    _ => {}
                }
                if data.shared.restart.shutting_down.load(std::sync::atomic::Ordering::Acquire) {
                    return Ok(());
                }
                tokio::select! {
                    _ = changes.changed() => {}
                    next = async {
                        tokio::time::sleep(super::intake_dispatch::boot_custody::RECHECK).await;
                        session_runtime::restart_intake_reads();
                        session_runtime::observe_intake_channel(&ctx.http, channel_id).await
                    } => observation = next
                }
            }
            let forum = (observation.effective_channel_id() != channel_id).then_some(observation.effective_channel_id());
            thread_read.finish(if forum.is_some() { "thread" } else { "no_thread_proof" });
            #[cfg(unix)]
            let bot = ctx.cache.current_user().id;
            #[cfg(unix)]
            if let Some(parent) = forum
                && super::super::subagent_card::has_output_starter(&ctx.http, bot, parent, new_message.channel_id).await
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
            if remote_agent::consumes(ctx, data, new_message, &observation).await? {
                dedup.finish("remote_mailbox");
                return Ok(());
            }
            let now = std::time::Instant::now();
            let entries = &data.shared.dispatch.intake_dedup;
            gate::sweep_message_ids(entries, now);
            let original = new_message.id;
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
                    new_message.id,
                    new_message.channel_id
                );
                return Ok(());
            }

            let ids = Span::start(message, "sender_identity");
            let current_bot_id = ctx.cache.current_user().id;
            let roles = gate::LiveBotRoles::resolve(&data.shared).await;
            ids.finish("checked");
            let policy = Span::start(message, "message_policy");
            let settings_snapshot = {
                intake_stage::lock_wait("gate_settings_lock", data.shared.settings.read())
                    .await
                    .clone()
            };
            let bot_ids = roles.with_allowed(&settings_snapshot.allowed_bot_ids);
            let user_id = new_message.author.id;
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
            let channel_id = new_message.channel_id;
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
                ctx.cache.current_user().id,
            ) {
                let ts = chrono::Local::now().format("%H:%M:%S");
                tracing::info!(
                    "  [{ts}] ⏭ MENTION-GUARD: skipping message {} in channel {} (effective {}) because bot mention is required",
                    new_message.id,
                    channel_id,
                    effective_channel_id,
                );
                return Ok(());
            }
            let parent = (effective_channel_id != channel_id).then_some(effective_channel_id);
            let source = Span::start(message, "source_proof");
            let taken =
                busy_inject::already_taken(&data.provider, channel_id, parent, new_message.id);
            source.finish(if taken { "already_taken" } else { "available" });
            if taken {
                return Ok(());
            }
            let forwarded = forwarded_message(new_message);
            let new_message = forwarded.as_deref().unwrap_or(new_message);
            let mut deferred_attachment_unbound_check = false;
            let binding = Span::start(message, "policy_binding");
            let status = session_runtime::resolve_intake_channel_binding_status(
                &ctx.http,
                &data.provider,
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
                            new_message.id,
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
                        new_message.id,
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
                super::super::strip_monitor_auto_turn_origin(
                    without_operational_alert_origin.as_ref(),
                );
            let text = sanitized_text.trim();

            if is_allowed_bot_sender && !should_admit_turn_message(bot_ids, new_message) {
                let ts = chrono::Local::now().format("%H:%M:%S");
                tracing::info!(
                    "  [{ts}] ⏭ BOT-INTAKE: skipping non-turn bot message {} in channel {}",
                    new_message.id,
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
            use crate::services::cluster::intake_turn::IntakePromptOrigin;
            let prompt_origin = if is_allowed_bot_sender {
                IntakePromptOrigin::Unknown
            } else {
                IntakePromptOrigin::from_discord_message(new_message)
            };
            if gate::left_for_remote_writer(data, channel_id.get()) {
                return Ok(());
            }

            let deps = super::message_handler::IntakeDeps {
                http: &ctx.http,
                cache: Some(&ctx.cache),
                ctx_for_chained_dispatch: Some(ctx),
                shared: &data.shared,
                token: &data.token,
            };
            let mut submission = super::IntakeSubmission {
                provider: data.provider.clone(),
                request: super::IntakeRequest {
                    intake_outbox_id: None,
                    channel_id,
                    user_msg_id: new_message.id,
                    source_message_ids: Vec::new(),
                    request_owner: user_id,
                    request_owner_name: user_name.to_string(),
                    user_text: text.to_string(),
                    reply_to_user_message: false,
                    defer_watcher_resume: false,
                    wait_for_completion: false,
                    merge_consecutive: false,
                    reply_context: None,
                    has_reply_boundary: new_message.message_reference.is_some(),
                    dm_hint: Some(false),
                    turn_kind: super::TurnKind::Foreground,
                    prompt_origin,
                    preserve_on_cancel: false,
                },
                origin: super::IntakeOrigin::LiveMessage,
                has_nonportable_uploads: false,
                attachments: super::message_handler::describe_attachments(new_message),
                preloaded_uploads: Vec::new(),
                owner: None,
            };
            let reply_context = || build_reply_context(&ctx.http, channel_id, new_message);
            let attachment_local_permit = if submission.attachments.is_empty() {
                None
            } else {
                submission.origin = super::IntakeOrigin::RawAttachment;
                submission.request.reply_context = reply_context().await;
                let attachments = Span::start(message, "attachments_route");
                let admission = super::admit_text_intake(&deps, &submission).await;
                let placement = super::resolve_attachment_admission(admission);
                attachments.finish(if placement.is_ok() {
                    "local"
                } else {
                    "nonlocal"
                });
                let permit = match placement {
                    Ok(permit) => permit,
                    Err(nonlocal) => {
                        return super::finish_nonlocal_attachment_admission(
                            &deps, nonlocal, submission,
                        )
                        .await;
                    }
                };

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
                        new_message.id,
                        channel_id,
                        effective_channel_id
                    );
                    return Ok(());
                }

                let ts = chrono::Local::now().format("%H:%M:%S");
                tracing::info!(
                    "  [{ts}] ◀ [{user_name}] Upload: {} file(s)",
                    new_message.attachments.len()
                );
                crate::logging::intake_stage::mark(new_message.id.get(), "recv", None);
                let attachments = Span::start(message, "attachments");
                let prepared = super::prepare_admitted_live_attachments(
                    &deps,
                    &permit,
                    channel_id,
                    effective_channel_id,
                    &submission.attachments,
                )
                .await;
                attachments.finish(if prepared.is_ok() {
                    "prepared"
                } else {
                    "failed"
                });
                submission.preloaded_uploads = prepared?;
                submission.attachments.clear();
                submission.origin = super::IntakeOrigin::LiveMessage;
                Some(permit)
            };
            let uploads = &submission.preloaded_uploads;
            if should_start_attachment_only_turn(text, uploads.len()) {
                submission.request.user_text.clear();
            } else if text.is_empty() {
                return Ok(());
            }
            let text = submission.request.user_text.as_str();

            if has_monitor_auto_turn_origin {
                let ts = chrono::Local::now().format("%H:%M:%S");
                tracing::info!(
                    "  [{ts}] ⏭ MONITOR-AUTO-TURN: dropping bot-authored monitor relay {} in channel {}",
                    new_message.id,
                    channel_id
                );
                return Ok(());
            }

            let mut upload_records_appended_to_session = false;
            let cmd_text = strip_leading_bot_mention(text);
            if super::super::catch_up::handled_command::is_text_command(&cmd_text) {
                super::super::catch_up::consumed_commands::record(
                    &data.provider,
                    channel_id,
                    new_message.id,
                )
                .await;
                upload_records_appended_to_session =
                    append_pending_uploads(&data.shared, channel_id, uploads).await;
                let command = super::message_handler::handle_text_command(
                    ctx, new_message, data, channel_id, &cmd_text,
                );
                let handled = scope_intake_reads(false, command).await?;
                if handled {
                    return Ok(());
                }
            }

            let restore = Span::start(message, "restore");
            super::intake_dispatch::restore_thread_session(&deps, ctx, channel_id, effective_channel_id).await;

            restore.finish("checked");

            if attachment_local_permit.is_none() {
                submission.request.reply_context = reply_context().await;
            }
            let live = busy_inject::LiveText {
                channel_id,
                message: new_message,
                text,
                reply_context: submission.request.reply_context.as_deref(),
                uploads,
            };
            let actor = Span::start(message, "owner_actor");
            let adoption =
                queue_io::input_owner::ingress::adopt(&data.shared, &data.provider, channel_id)
                    .await;
            actor.finish(match adoption {
                Ok(true) => "owned",
                Ok(false) => "not_owned",
                Err(_) => "unreadable",
            });
            if busy_inject::offered(ctx, data, &live).await {
                return Ok(());
            }

            let direct = adoption == Ok(true)
                && crate::services::tui_o::cutover::owns_output(channel_id.get());
            let restart = &data.shared.restart;
            let source = if data.shared.channel_restart_recovery_pending(channel_id) {
                Some(IntakeQueueCommitSource::ReconcileGate)
            } else if restart.restart_pending.load(std::sync::atomic::Ordering::Relaxed)
                || (!direct && restart.input_grants.stopped())
            {
                Some(IntakeQueueCommitSource::DrainMode)
            } else {
                None
            };
            if let Some(source) = source {
                let original = super::input_payload::owned_original(
                    &submission.request,
                    new_message.author.bot,
                    submission.preloaded_uploads,
                    false,
                );
                return commit_soft_intervention_transaction(
                    &ctx.http, data, channel_id, original, source,
                )
                .await;
            }

            let ts = chrono::Local::now().format("%H:%M:%S");
            let preview = truncate_str(text, 60);
            tracing::info!("  [{ts}] ◀ [{user_name}] {preview}");
            if attachment_local_permit.is_none() {
                crate::logging::intake_stage::mark(new_message.id.get(), "recv", None);
            }
            let trace = crate::logging::intake_timing::begin(new_message.id.get(), event_started);

            let checkpoint = || {
                super::super::advance_last_message_checkpoint(
                    &data.shared,
                    &data.provider,
                    channel_id,
                    new_message.id,
                );
            };
            if upload_records_appended_to_session {
                submission.preloaded_uploads.clear();
            }
            use tracing::Instrument as _;
            if let Some(permit) = attachment_local_permit {
                super::finish_admitted_text_intake(&deps, permit, submission)
                    .instrument(trace)
                    .await?;
                checkpoint();
            } else {
                super::dispatch_live_text_intake(&deps, submission, Box::new(checkpoint))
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
