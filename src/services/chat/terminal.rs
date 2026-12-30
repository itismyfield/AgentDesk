use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

use crate::domain::ids::ChannelId;

use super::SharedData;
use crate::domain::provider::ProviderKind;
use crate::services::agent_protocol::RuntimeHandoffKind;
use crate::services::claude_tui::hook_server::subscribe_hook_events;
use crate::services::tui_prompt_dedupe::{ObservedTuiPrompt, hosted_source as adoption};
use tracing::Instrument;

use self::injected_prompt_policy::{
    InjectedPromptClass, format_slash_command_control_note, format_ssh_direct_prompt_notification,
    format_system_continuation_note, injected_prompt_suppresses_user_turn_lifecycle,
};
use super::session_notice::injected_prompt_policy;
pub mod hook_observer;
#[path = "../discord/notice_gateway.rs"]
pub(super) mod notice_gateway;
mod task_notification_prompt;
use self::hook_observer::spawn_tui_prompt_relay_observer;

use self::observed_prompt_decision::{
    RelayObservedPromptInjectionDecision, relay_observed_prompt_injected_prompt_decision,
};
use super::session_notice::observed_prompt_decision;
pub mod scheduled_prompt;
pub mod slash_command_output;

pub(super) fn install_observer_publication() {
    #[cfg(unix)]
    crate::services::tui_prompt_dedupe::observer_publication::install(
        rehydration::observer_binding_published,
    );
}

#[cfg(unix)]
pub(in crate::services::chat) mod rehydration;

#[cfg(all(test, unix))]
mod hosted_source;
#[cfg(all(test, unix))]
mod launch_script;

#[cfg(unix)]
mod codex_idle_rollout;
#[cfg(unix)]
use self::codex_idle_rollout::spawn_codex_idle_rollout_relay;

mod synthetic_start_wiring;

pub use super::shared_state::NoticeSender;
#[cfg(unix)]
mod claude_idle_runtime;
#[cfg(unix)]
pub mod session_rotation_settle;
#[cfg(unix)]
mod source_tick;
#[cfg(unix)]
pub(super) use self::claude_idle_runtime::spawn_claude_idle_transcript_relay;
#[cfg(unix)]
use self::session_rotation_settle::settle_claude_session_rotations;

const CODEX_IDLE_ROLLOUT_POLL_INTERVAL: Duration = Duration::from_millis(500);
const CLAUDE_IDLE_REHYDRATE_POLL_INTERVAL: Duration = Duration::from_secs(5);
static CODEX_IDLE_ROLLOUT_RELAY_STARTED: AtomicBool = AtomicBool::new(false);
static CLAUDE_IDLE_TRANSCRIPT_RELAY_STARTED: AtomicBool = AtomicBool::new(false);

const SLASH_COMMAND_CONTROL_DEDUPE_WINDOW: Duration = Duration::from_secs(2);
static SLASH_COMMAND_CONTROL_LAST_POSTED: LazyLock<
    Mutex<std::collections::HashMap<String, std::time::Instant>>,
> = LazyLock::new(|| Mutex::new(std::collections::HashMap::new()));

pub(in crate::services::chat) async fn sync_terminal_clear(
    pool: &sqlx::PgPool,
    channel: u64,
) -> anyhow::Result<()> {
    use crate::services::tui_prompt_dedupe::binding_events;
    if let Some(at) = binding_events::latest_clear(channel)? {
        crate::db::session_transcripts::record_terminal_clear(pool, channel, at).await?;
    }
    Ok(())
}

fn listen_for_clears(shared: &Arc<SharedData>, provider: &ProviderKind) {
    use crate::services::tui_prompt_dedupe::binding_events;
    use tokio::sync::broadcast::error::RecvError;
    let mut events = binding_events::subscribe_clears();
    let runtime = Arc::downgrade(shared);
    let name = provider.as_str().to_owned();
    super::task_supervisor::spawn_observed("terminal_clear", async move {
        loop {
            let (source, channel, at) = match events.recv().await {
                Ok(event) => event,
                Err(RecvError::Closed) => break,
                Err(RecvError::Lagged(missed)) => {
                    tracing::warn!(missed, "terminal clears will be recovered on input");
                    continue;
                }
            };
            let Some(shared) = runtime.upgrade() else {
                break;
            };
            if source == name
                && let Some(pool) = &shared.pg_pool
                && let Err(error) =
                    crate::db::session_transcripts::record_terminal_clear(pool, channel, at).await
            {
                tracing::warn!(channel, %error, "terminal clear will be retried on input");
            }
        }
    });
}

pub fn spawn_tui_prompt_relay(shared: Arc<SharedData>, provider: ProviderKind) {
    listen_for_clears(&shared, &provider);
    #[cfg(unix)]
    if matches!(provider, ProviderKind::Codex) {
        spawn_codex_idle_rollout_relay(shared.clone());
    }
    #[cfg(unix)]
    if matches!(provider, ProviderKind::Claude)
        && !CLAUDE_IDLE_TRANSCRIPT_RELAY_STARTED.swap(true, Ordering::AcqRel)
    {
        spawn_claude_idle_transcript_relay(shared.clone());
    }

    let relay = move |prompt| -> futures::future::BoxFuture<'static, ()> {
        let shared = shared.clone();
        Box::pin(async move { relay_observed_prompt(&shared, prompt).await })
    };
    spawn_tui_prompt_relay_observer(
        provider.as_str().to_string(),
        subscribe_hook_events(),
        relay,
        None,
    );
}

pub(super) async fn relay_observed_prompt(shared: &Arc<SharedData>, prompt: ObservedTuiPrompt) {
    let _unowned_native_turn = synthetic_start_wiring::UnownedNativeTurnGuard(&prompt);
    let relay_prompt_decision = relay_observed_prompt_injected_prompt_decision(&prompt.prompt);
    let candidate = owner_channel_for_prompt(&prompt);
    let Some(channel_id) = adoption::adoption_channel(shared, &prompt, candidate).await else {
        return;
    };
    if prompt.steer_echo {
        return synthetic_start_wiring::post_steer_echo(shared, &prompt, channel_id).await;
    }
    if let Some(control) = relay_prompt_decision.local_only_control.as_ref() {
        relay_local_only_control(shared, &prompt, channel_id, control.kind.as_str()).await;
        return;
    }
    if slash_command_control_turn_is_duplicate_external_replay(
        &relay_prompt_decision,
        &prompt.tmux_session_name,
    ) {
        let kind = relay_prompt_decision
            .slash_command_kind
            .as_deref()
            .expect("external slash command control decisions carry a kind");
        tracing::info!(
            provider = %prompt.provider,
            channel_id = channel_id.get(),
            tmux_session_name = %prompt.tmux_session_name,
            slash_command_kind = %kind,
            "deduped near-simultaneous machine slash-command control half (within 2s window); dropped BEFORE recording any external-input lease so the first active turn's lease is preserved"
        );
        return;
    }
    let injected_class = relay_prompt_decision.injected_class;
    let task_notification = task_notification_prompt::observe(&prompt, channel_id, injected_class);
    synthetic_start_wiring::post_passive_prompt_notice(
        shared,
        &prompt,
        channel_id,
        &relay_prompt_decision,
        task_notification.as_ref(),
    )
    .await;
}

async fn relay_local_only_control(
    shared: &Arc<SharedData>,
    prompt: &ObservedTuiPrompt,
    channel_id: ChannelId,
    kind: &str,
) {
    let provider = ProviderKind::from_str_or_unsupported(&prompt.provider);
    super::queue::schedule_deferred_idle_queue_kickoff_immediate(
        shared.clone(),
        provider,
        channel_id,
        "local_only_slash_command",
    );
    let Some(note) = prepare_local_only_slash_control_note(prompt, kind) else {
        tracing::info!(
            provider = %prompt.provider,
            channel_id = channel_id.get(),
            tmux_session_name = %prompt.tmux_session_name,
            slash_command_kind = %kind,
            "deduped near-simultaneous local slash-command control half"
        );
        return;
    };
    let Some(post) = (shared.runtime_ports.fallback_notice)(&shared.http) else {
        tracing::warn!(
            provider = %prompt.provider,
            channel_id = channel_id.get(),
            tmux_session_name = %prompt.tmux_session_name,
            slash_command_kind = %kind,
            "skipping local-only slash-command note; provider serenity http unavailable"
        );
        return;
    };
    match post(channel_id, note).await {
        Ok(message_id) => {
            crate::services::tui_prompt_dedupe::record_local_only_entry_id_after_note_delivery(
                prompt,
            );
            tracing::info!(
                provider = %prompt.provider,
                channel_id = channel_id.get(),
                tmux_session_name = %prompt.tmux_session_name,
                slash_command_kind = %kind,
                note_message_id = message_id.get(),
                "rendered local-only slash command without relay lease, anchor, or synthetic lifecycle"
            );
        }
        Err(error) => tracing::warn!(
            provider = %prompt.provider,
            channel_id = channel_id.get(),
            tmux_session_name = %prompt.tmux_session_name,
            slash_command_kind = %kind,
            error = %error,
            "failed to send local-only slash-command note"
        ),
    }
}

fn owner_channel_for_prompt(prompt: &ObservedTuiPrompt) -> Option<ChannelId> {
    let provider = ProviderKind::from_str(&prompt.provider)?;
    owner_channel_for_tmux_session(&provider, &prompt.tmux_session_name)
}

fn owner_channel_for_tmux_session(
    provider: &ProviderKind,
    tmux_session_name: &str,
) -> Option<ChannelId> {
    let channel =
        crate::services::tui_prompt_dedupe::owner_channel_for_tmux_session(tmux_session_name)?;
    crate::services::session_host::thread_host::execution_for(channel, provider).endpoint()?;
    Some(ChannelId::new(channel))
}

fn slash_command_control_turn_is_first_sighting(tmux_session_name: &str, kind: &str) -> bool {
    let now = std::time::Instant::now();
    let key = format!("{tmux_session_name}\u{0}{kind}");
    let mut guard = SLASH_COMMAND_CONTROL_LAST_POSTED
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    guard.retain(|_, posted_at| {
        now.duration_since(*posted_at) < SLASH_COMMAND_CONTROL_DEDUPE_WINDOW
    });
    if guard.contains_key(&key) {
        return false;
    }
    guard.insert(key, now);
    true
}

fn prepare_local_only_slash_control_note(prompt: &ObservedTuiPrompt, kind: &str) -> Option<String> {
    let paired =
        slash_command_output::take_output_command(&prompt.tmux_session_name, kind, &prompt.prompt);
    if !slash_command_control_turn_is_first_sighting(&prompt.tmux_session_name, kind) {
        crate::services::tui_prompt_dedupe::seal_deduped_local_only_entry_id(prompt);
        return None;
    }
    Some(slash_command_output::local_slash_control_note(
        &prompt.tmux_session_name,
        kind,
        &prompt.prompt,
        paired,
    ))
}

fn slash_command_control_turn_is_duplicate_external_replay(
    decision: &RelayObservedPromptInjectionDecision,
    tmux_session_name: &str,
) -> bool {
    if decision.local_only_slash
        || !matches!(
            decision.injected_class,
            InjectedPromptClass::SlashCommandControl
        )
    {
        return false;
    }
    let kind = decision
        .slash_command_kind
        .as_deref()
        .expect("external slash command control decisions carry a kind");
    !slash_command_control_turn_is_first_sighting(tmux_session_name, kind)
}

#[cfg(all(test, unix))]
#[path = "terminal/local_model_queue_wake_e2e_tests.rs"]
mod local_model_queue_wake_e2e;
#[cfg(all(any(test, feature = "test-support"), unix))]
pub mod relay_e2e;
#[cfg(test)]
mod tests;
#[cfg(all(test, unix))]
mod writer_notice_owner_tests;
