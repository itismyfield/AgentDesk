//! #4002 — shared TUI-direct synthetic turn-start relay-ownership wiring.
//!
//! #4082: neutral session notes such as SystemContinuation / compact-resume are
//! explicitly gated out here too, so a future accidental call cannot claim the
//! mailbox or mint a phantom synthetic turn.
//!
//! [`relay_observed_prompt`]: super::relay_observed_prompt

use super::*;

/// Post the neutral session note for an injection that does NOT claim the
/// active-turn lifecycle, and nothing else — no anchor, no `⏳`, no external turn
/// owner, no synthetic inflight.
///
/// #4082 gated neutral notes out of the synthetic-start wiring; this is the
/// other half of that gate, moved here from [`relay_observed_prompt`]'s inline
/// block so the parent stays under its hot-file LOC ratchet.
///
/// Two classes reach it. `SystemContinuation` (compact/resume banners) always
/// did. Since #5188 a SESSION-RESETTING `SlashCommandControl` (`/clear`) does
/// too: it produces no assistant output and rotates Claude onto a new transcript,
/// so the inflight the active-turn path used to create was pinned to a file that
/// would never grow again and could never be finalized.
///
/// The `/clear` note reports the detected context reset command and keeps
/// the "시스템 주입 (활성 턴 아님)" marker.
///
/// [`relay_observed_prompt`]: super::relay_observed_prompt
pub(super) async fn post_suppressed_injection_note(
    notify_http: &Arc<serenity::Http>,
    channel_id: ChannelId,
    prompt: &ObservedTuiPrompt,
    injected_class: InjectedPromptClass,
    slash_command_kind: Option<&str>,
) {
    let session_resetting_slash_control =
        matches!(injected_class, InjectedPromptClass::SlashCommandControl);
    let note = if session_resetting_slash_control {
        let kind = slash_command_kind.expect("slash command control decisions carry a kind");
        format_slash_command_control_note(&prompt.tmux_session_name, kind, &prompt.prompt)
    } else {
        format_system_continuation_note(&prompt.tmux_session_name, &prompt.prompt)
    };
    match super::super::http::dispatch_channel_message(
        notify_http,
        channel_id,
        serenity::CreateMessage::new().content(note),
    )
    .await
    {
        Ok(message) => {
            record_prompt_id_after_post(prompt, None);
            tracing::info!(
                provider = %prompt.provider,
                channel_id = channel_id.get(),
                tmux_session_name = %prompt.tmux_session_name,
                note_message_id = message.id.get(),
                session_resetting_slash_control,
                slash_command_kind = slash_command_kind.unwrap_or(""),
                "rendered system/compact continuation injection as neutral session note; no active-turn lifecycle, no external turn owner, no synthetic inflight"
            )
        }
        Err(error) => {
            record_prompt_id_after_post(prompt, Some(&error));
            tracing::warn!(
                provider = %prompt.provider,
                channel_id = channel_id.get(),
                tmux_session_name = %prompt.tmux_session_name,
                error = %error,
                "failed to send system/compact continuation session note"
            )
        }
    }
}

pub(super) async fn post_passive_prompt_notice(
    shared: &Arc<SharedData>,
    prompt: &ObservedTuiPrompt,
    channel: ChannelId,
    decision: &RelayObservedPromptInjectionDecision,
    observation: task_notification_prompt::TaskPromptObservation,
) {
    let status_only = matches!(
        decision.injected_class,
        InjectedPromptClass::TaskNotificationEvent
    );
    if !status_only {
        // A confirmed direct turn owns no Legacy lease; release the one its observation recorded.
        crate::services::tui_prompt_dedupe::clear_external_input_relay_lease_if_generation_matches(
            &prompt.provider,
            &prompt.tmux_session_name,
            channel.get(),
            prompt.external_input_lease_generation,
        );
    }
    let lease = ExternalInputRelayLease::unassigned(Some(channel.get()));
    let Some(gate) = task_notification_prompt::resolve_gate(
        shared,
        prompt,
        channel,
        decision.injected_class,
        &lease,
        observation,
    )
    .await
    else {
        return;
    };
    if status_only || gate.card_anchor.is_some() {
        return;
    }
    if injected_prompt_suppresses_user_turn_lifecycle(
        decision.injected_class,
        decision.slash_command_kind.as_deref(),
    ) {
        post_suppressed_injection_note(
            &gate.notify_http,
            channel,
            prompt,
            decision.injected_class,
            decision.slash_command_kind.as_deref(),
        )
        .await;
        return;
    }
    if writer_posts_input_notice(prompt, channel, decision) {
        // The tui_o writer derives this notice from the durable native row, so the hook stays silent.
        record_prompt_id_after_post(prompt, None);
        tracing::info!(
            channel_id = channel.get(),
            tmux_session_name = %prompt.tmux_session_name,
            "[tui_o] terminal input notice left to the writer"
        );
        return;
    }
    let content = match decision.slash_command_kind.as_deref() {
        Some(kind) => {
            format_slash_command_control_note(&prompt.tmux_session_name, kind, &prompt.prompt)
        }
        None => super::scheduled_prompt::direct_prompt_notice(prompt).await,
    };
    let posted = super::super::http::dispatch_channel_message(
        &gate.notify_http,
        channel,
        serenity::CreateMessage::new().content(content),
    )
    .await;
    record_prompt_id_after_post(prompt, posted.as_ref().err());
}

/// The same input class `input_notice_content` admits, once the channel's writer took notices over.
fn writer_posts_input_notice(
    prompt: &ObservedTuiPrompt,
    channel: ChannelId,
    decision: &RelayObservedPromptInjectionDecision,
) -> bool {
    prompt.provider == "claude"
        && decision.injected_class.is_human_active_turn()
        && !decision.local_only_slash
        && crate::services::tui_o::writer::input_notices::writer_posts(
            channel.get(),
            crate::services::tui_o::shadow::ShadowProvider::Claude,
        )
}

/// True only when the POST certainly created no message: rejected before dispatch,
/// refused by Discord (4xx), or never connected. Timeouts and 5xx stay unknown.
pub(super) fn discord_post_certainly_unsent(error: &serenity::Error) -> bool {
    match error {
        serenity::Error::Model(_) => true,
        serenity::Error::Http(serenity::http::HttpError::UnsuccessfulRequest(response)) => {
            response.status_code.is_client_error()
        }
        serenity::Error::Http(serenity::http::HttpError::Request(error)) => {
            error.is_connect() || error.is_builder()
        }
        _ => false,
    }
}

/// Lets the hook prompt_id suppress once its announcement POST was sent or may have
/// been; a POST that certainly created nothing withdraws it for the idle scanner.
pub(super) fn record_prompt_id_after_post(
    prompt: &ObservedTuiPrompt,
    error: Option<&serenity::Error>,
) {
    if error.is_some_and(discord_post_certainly_unsent) {
        crate::services::tui_prompt_dedupe::withdraw_unannounced_prompt_id(prompt);
        return;
    }
    crate::services::tui_prompt_dedupe::record_announced_prompt_id(prompt);
}

/// Withdraws the hook prompt_id on every relay return that no POST result settled.
pub(super) struct UnannouncedPromptIdGuard<'a>(pub(super) &'a ObservedTuiPrompt);

impl Drop for UnannouncedPromptIdGuard<'_> {
    fn drop(&mut self) {
        crate::services::tui_prompt_dedupe::withdraw_unannounced_prompt_id(self.0);
    }
}

/// Withdraws the native turn the prompt reserved when its relay ends with no row or deferred worker,
/// so a later steer of that turn is relayed as its own input instead of joining nothing.
pub(super) struct UnownedNativeTurnGuard<'a>(pub(super) &'a ObservedTuiPrompt);

impl Drop for UnownedNativeTurnGuard<'_> {
    fn drop(&mut self) {
        crate::services::tui_prompt_dedupe::withdraw_unowned_native_turn(self.0);
    }
}

/// Shows a steering input's text in the channel: the running turn's anchor keeps the answer, so
/// this records no lease, anchor or turn.
pub(super) async fn post_steer_echo(
    shared: &Arc<SharedData>,
    prompt: &ObservedTuiPrompt,
    channel_id: ChannelId,
) {
    let Some(registry) = crate::services::discord::health::registry_for(shared) else {
        return;
    };
    let provider = ProviderKind::from_str_or_unsupported(&prompt.provider);
    let http = match super::super::session_notice::provider_http(
        registry.as_ref(),
        &provider,
        channel_id,
    )
    .await
    {
        Ok(http) => http,
        Err(error) => {
            tracing::warn!(channel_id = channel_id.get(), %error, "steer echo: channel provider unavailable");
            return;
        }
    };
    let content = format_ssh_direct_prompt_notification(
        &prompt.provider,
        &prompt.tmux_session_name,
        &prompt.prompt,
    );
    if let Err(error) = super::super::http::dispatch_channel_message(
        &http,
        channel_id,
        serenity::CreateMessage::new().content(content),
    )
    .await
    {
        tracing::warn!(channel_id = channel_id.get(), %error, "failed to send steer echo");
    }
}
