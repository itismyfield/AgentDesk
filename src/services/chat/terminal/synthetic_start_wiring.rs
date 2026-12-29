use super::*;

pub(super) async fn post_suppressed_injection_note(
    post: &NoticeSender,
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
    match post(channel_id, note).await {
        Ok(message_id) => {
            tracing::info!(
                provider = %prompt.provider,
                channel_id = channel_id.get(),
                tmux_session_name = %prompt.tmux_session_name,
                note_message_id = message_id.get(),
                session_resetting_slash_control,
                slash_command_kind = slash_command_kind.unwrap_or(""),
                "rendered system/compact continuation injection as neutral session note; no active-turn lifecycle, no external turn owner, no synthetic inflight"
            )
        }
        Err(error) => {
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

#[cfg(unix)]
async fn recorded_discord_input(
    shared: &SharedData,
    prompt: &ObservedTuiPrompt,
    channel: ChannelId,
) -> bool {
    use crate::services::tui_input::human_frame::history;
    use crate::services::tui_prompt_dedupe::take_discord_frame;
    let provider = prompt.provider.as_str();
    if provider != "claude" && provider != "codex" {
        return false;
    }
    let frame = history::transcript_frame(provider, &prompt.prompt);
    let hashes = history::v2::native::frame_hashes(&frame);
    if take_discord_frame(prompt, channel.get(), &hashes).is_some() {
        return true;
    }
    let Some(owners) = shared.restart.native_channel_owners.get() else {
        return false;
    };
    let owner = match owners.existing(channel.get()).await {
        Ok(Some(owner)) => owner,
        _ => return false,
    };
    let registrations = owner.lock().await.native_evidence_registrations();
    registrations.iter().any(|sent| {
        let key = &sent.ticket.key;
        !sent.not_sent
            && key.provider() == Some(provider)
            && key.owner() == Some(prompt.tmux_session_name.as_str())
            && prompt
                .hosted_source
                .as_ref()
                .is_none_or(|source| key.execution_nonce() == Some(source.execution_nonce.as_str()))
            && hashes.contains(&sent.frame_hash)
    })
}

pub(super) async fn post_passive_prompt_notice(
    shared: &Arc<SharedData>,
    prompt: &ObservedTuiPrompt,
    channel: ChannelId,
    decision: &RelayObservedPromptInjectionDecision,
    event: Option<&super::super::cards::TaskCardEvent>,
) {
    #[cfg(unix)]
    if recorded_discord_input(shared, prompt, channel).await {
        return;
    }
    if let Some(event) = event {
        return task_notification_prompt::deliver_notification(
            shared,
            prompt,
            channel,
            decision.injected_class,
            event,
        )
        .await;
    }
    let Some(post) = notify_sender(shared, prompt, channel).await else {
        return;
    };
    if injected_prompt_suppresses_user_turn_lifecycle(
        decision.injected_class,
        decision.slash_command_kind.as_deref(),
    ) {
        post_suppressed_injection_note(
            &post,
            channel,
            prompt,
            decision.injected_class,
            decision.slash_command_kind.as_deref(),
        )
        .await;
        return;
    }
    if writer_posts_input_notice(prompt, channel, decision) {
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
    let posted = post(channel, content).await;
    if let Err(error) = posted {
        tracing::warn!(
            provider = %prompt.provider,
            channel_id = channel.get(),
            tmux_session_name = %prompt.tmux_session_name,
            error = %error,
            "failed to send the direct prompt notice"
        );
    }
}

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

pub(super) struct UnownedNativeTurnGuard<'a>(pub(super) &'a ObservedTuiPrompt);

impl Drop for UnownedNativeTurnGuard<'_> {
    fn drop(&mut self) {
        crate::services::tui_prompt_dedupe::withdraw_unowned_native_turn(self.0);
    }
}

pub(super) async fn post_steer_echo(
    shared: &Arc<SharedData>,
    prompt: &ObservedTuiPrompt,
    channel_id: ChannelId,
) {
    #[cfg(unix)]
    if recorded_discord_input(shared, prompt, channel_id).await {
        return;
    }
    let Some(result) =
        (shared.runtime_ports.provider_sender)(shared, &prompt.provider, channel_id).await
    else {
        return;
    };
    let post = match result {
        Ok(post) => post,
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
    if let Err(error) = post(channel_id, content).await {
        tracing::warn!(channel_id = channel_id.get(), %error, "failed to send steer echo");
    }
}

async fn notify_sender(
    shared: &Arc<SharedData>,
    prompt: &ObservedTuiPrompt,
    channel_id: ChannelId,
) -> Option<NoticeSender> {
    let Some(result) =
        (shared.runtime_ports.provider_sender)(shared, &prompt.provider, channel_id).await
    else {
        tracing::warn!(
            provider = %prompt.provider,
            channel_id = channel_id.get(),
            "skipping SSH-direct TUI prompt notify; health registry unavailable"
        );
        return None;
    };
    match result {
        Ok(post) => Some(post),
        Err(error) => {
            tracing::warn!(provider = %prompt.provider, channel_id = channel_id.get(), %error,
                "skipping input status notice; channel provider unavailable");
            None
        }
    }
}
