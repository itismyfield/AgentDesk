#[cfg(unix)]
use std::collections::HashSet;
use std::io::{BufRead, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

use poise::serenity_prelude as serenity;
use serenity::{ChannelId, MessageId};

use super::SharedData;
use super::inflight::{InflightTurnState, RelayOwnerKind, TurnSource};
use super::outbound::delivery_record as dr; // #3089 B2c
use super::turn_view_reconciler::note_tui_anchor_started as started;
use crate::services::agent_protocol::RuntimeHandoffKind;
use crate::services::claude_tui::hook_server::subscribe_hook_events;
use crate::services::provider::{CancelToken, ProviderKind};
use crate::services::tui_prompt_dedupe::{
    ExternalInputRelayLease, ExternalInputRelayOwner, ObservedTuiPrompt, hosted_source,
};
use tracing::Instrument;

use self::injected_prompt_policy::{
    InjectedPromptClass, classify_injected_prompt, format_slash_command_control_note,
    format_ssh_direct_prompt_notification, format_system_continuation_note,
    injected_prompt_suppresses_user_turn_lifecycle,
};
use super::session_notice::injected_prompt_policy;
mod hook_observer;
mod task_notification_prompt;
use self::hook_observer::spawn_tui_prompt_relay_observer;
#[cfg(test)]
use self::hook_observer::{HookObserverProbe, spawn_tui_prompt_relay_observer_inner};

mod scheduled_prompt;
mod slash_command_output;
use self::observed_prompt_decision::{
    RelayObservedPromptInjectionDecision, relay_observed_prompt_injected_prompt_decision,
};
use super::session_notice::observed_prompt_decision;

/// Routes dedupe's binding publications to the observer wake; `HealthRegistry::new` installs it.
pub(super) fn install_observer_publication() {
    #[cfg(unix)]
    crate::services::tui_prompt_dedupe::observer_publication::install(
        rehydration::observer_binding_published,
    );
}

mod idle_transcript_scan;
use self::idle_transcript_scan::{
    ClaudeIdleTranscriptScan, CodexIdleRolloutScan, claude_idle_compaction_reanchor,
    claude_idle_safe_reanchor_offset, scan_claude_idle_transcript_for_last_prompt,
    scan_claude_idle_transcript_for_prompt,
};

#[cfg(unix)]
pub(in crate::services::discord) mod rehydration;
#[cfg(unix)]
use self::rehydration::codex_tui_rehydrated_binding_from_rollout_path;

#[cfg(test)]
#[path = "tui_prompt_relay/claude_idle_tail_host_tests.rs"]
pub(in crate::services::discord) mod bridge_gateway;
use super::turn_view_reconciler::anchor_completion::{
    DeferredAnchorCompletionDrain, complete_tui_direct_prompt_anchor_lifecycle_if_present,
    decide_deferred_anchor_completion_drain,
};
#[cfg(unix)]
pub(in crate::services::discord) mod herdr_source;
#[cfg(unix)]
mod launch_script;
#[cfg(unix)]
use self::launch_script::parse_claude_tui_launch_script;

#[cfg(unix)]
mod codex_idle_rollout;
#[cfg(unix)]
use self::codex_idle_rollout::spawn_codex_idle_rollout_relay;
mod relay_ownership;
#[cfg(unix)]
use self::relay_ownership::resolved_codex_idle_relay_binding;
use self::relay_ownership::{
    RelayEmissionKind, TuiDirectObservedLeaseEarlyReturnGuard, claim_should_adopt_relay_owner,
    clear_observed_external_turn_lease_if_current, external_input_relay_binding,
    external_input_relay_output_path, external_input_relay_start_offset,
    parse_external_input_relay_owner, record_observed_external_turn_lease,
};

pub(in crate::services::discord) mod synthetic_start;
#[cfg(unix)]
pub(in crate::services::discord) use synthetic_start::bridge_handoff::capture_dormant_partial;
mod synthetic_start_wiring; // #4002 shared Path-X wiring with #4082 neutral-note gate

#[cfg(unix)]
pub(in crate::services::discord) use super::task_notification_delivery::background_child_completion;
#[cfg(unix)]
mod claude_idle_runtime;
#[cfg(unix)]
mod claude_source;
mod headless;
#[cfg(unix)]
mod source_tick;
// #5188: session-rotation settle pass (pure planner always compiled + tested).
mod session_rotation_settle;
#[cfg(unix)]
pub(super) use self::claude_idle_runtime::resolve_known_tmux_channel_id;
#[cfg(unix)]
pub(super) use self::claude_idle_runtime::resolve_rehydrated_claude_tmux_channel_id;
#[cfg(unix)]
use self::claude_idle_runtime::{
    DEAD_ORPHANED_PANE_PROBE_DELAY, DEAD_ORPHANED_PANE_PROBE_SAMPLES,
    claude_tui_rehydrate_start_offset, resolve_rehydrated_tmux_channel_id,
    spawn_claude_idle_transcript_relay,
};
#[cfg(unix)]
use self::claude_source::{
    claude_continuation_binding_supersedes_launch, claude_tui_runtime_binding_matches_launch,
    resolved_claude_idle_relay_transcript_path,
};
#[cfg(unix)]
pub(in crate::services::discord) use self::claude_source::{
    claude_tui_launch_context, other_session_claimed_transcripts,
};
#[cfg(unix)]
pub(in crate::services::discord) use self::session_rotation_settle::follow_pending_rotation_selector;
#[cfg(unix)]
use self::session_rotation_settle::settle_claude_session_rotations;

const CODEX_IDLE_ROLLOUT_POLL_INTERVAL: Duration = Duration::from_millis(500);
const CLAUDE_IDLE_REHYDRATE_POLL_INTERVAL: Duration = Duration::from_secs(5);
#[cfg(test)]
pub(super) const CLAUDE_RECOVERY_PERIOD_FOR_TEST: Duration = CLAUDE_IDLE_REHYDRATE_POLL_INTERVAL;
pub(in crate::services::discord) use super::tui_direct_pending_start::TUI_DIRECT_SYNTHETIC_OWNER_USER_ID;
static CODEX_IDLE_ROLLOUT_RELAY_STARTED: AtomicBool = AtomicBool::new(false);
static CLAUDE_IDLE_TRANSCRIPT_RELAY_STARTED: AtomicBool = AtomicBool::new(false);

/// #3178: dedupe window for the machine slash-command control turn. The #3153
/// `/loop` double-post arrives as TWO independent observed prompts — the raw
/// `/loop …` ScheduleWakeup echo AND the Claude Code expanded `<command-*>`
/// wrapper — both within a short window and both mapping to the same command
/// kind. They are the two halves of ONE injection and arrive within tens to
/// hundreds of milliseconds, so a tight 2s window collapses them to a SINGLE
/// active turn (the duplicate half is dropped BEFORE any lease/anchor is
/// created). Local `/compact` controls bypass this gate entirely; a genuine
/// second external `/loop` arrives seconds later, well outside this window,
/// and gets its own active turn (no over-suppression).
const SLASH_COMMAND_CONTROL_DEDUPE_WINDOW: Duration = Duration::from_secs(2);
/// #3178: last-seen timestamp per (tmux_session, command_kind) for the
/// slash-command-control turn, so the two halves of the #3153 double-post create
/// the active turn only once. Keyed by a stable string built from the REAL
/// command name (`/loop`, `/compact`, or the command name itself) so the raw echo
/// and the expanded `<command-*>` wrapper for the SAME command collapse to one
/// entry, while two DIFFERENT commands within the window never collapse together.
static SLASH_COMMAND_CONTROL_LAST_POSTED: LazyLock<
    Mutex<std::collections::HashMap<String, std::time::Instant>>,
> = LazyLock::new(|| Mutex::new(std::collections::HashMap::new()));

pub(super) fn spawn_tui_prompt_relay(shared: Arc<SharedData>, provider: ProviderKind) {
    #[cfg(unix)]
    if matches!(provider, ProviderKind::Codex) {
        spawn_codex_idle_rollout_relay(shared.clone());
    }
    #[cfg(unix)]
    if matches!(provider, ProviderKind::Claude) {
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
    );
}

pub(super) async fn relay_observed_prompt(shared: &Arc<SharedData>, prompt: ObservedTuiPrompt) {
    let _unannounced_prompt_id = synthetic_start_wiring::UnannouncedPromptIdGuard(&prompt);
    let _unowned_native_turn = synthetic_start_wiring::UnownedNativeTurnGuard(&prompt);
    // Local-only controls were classified before publication, so this relay path
    // never needs to repair pre-publish lease/SSH state. A missing or lagged
    // receiver therefore cannot strand a local `/compact` relay lease.
    let relay_prompt_decision = relay_observed_prompt_injected_prompt_decision(&prompt.prompt);
    let candidate = owner_channel_for_prompt(shared, &prompt);
    let Some(channel_id) = hosted_source::adoption_channel(shared, &prompt, candidate).await else {
        return;
    };
    if prompt.steer_echo {
        return synthetic_start_wiring::post_steer_echo(shared, &prompt, channel_id).await;
    }
    if let Some(control) = relay_prompt_decision.local_only_control.as_ref() {
        relay_local_only_control(shared, &prompt, channel_id, control.kind.as_str()).await;
        return;
    }
    // #3178 (codex P1 lease-overwrite): run the slash-command-control dedupe BEFORE
    // recording ANY external-input lease. The #3153 double-post (raw echo + expanded
    // `<command-*>` wrapper, ~tens-of-ms apart) must not let the SECOND half record a
    // lease: the table is one-per-(provider,session), so it would overwrite the first
    // turn's lease and its guard would clear that generation, stranding the first
    // bridge tail. Drop the duplicate here, before any lease/anchor/inflight exists;
    // a genuine second /loop / /compact falls outside the 2s window → fresh turn.
    // Only external slash controls enter this broad two-second kind gate. Local
    // controls bypass it entirely: raw and envelope transcript records may each
    // render a note rather than risking suppression of a later human command.
    if slash_command_control_turn_is_duplicate_external_replay(
        &relay_prompt_decision,
        &prompt.tmux_session_name,
    ) {
        let kind = relay_prompt_decision
            .slash_command_kind
            .as_deref()
            .expect("external slash command control decisions carry a kind");
        // #3153 second half within the 2s window: drop before any lease/anchor/
        // inflight exists; the first half already relays via its own bridge tail.
        tracing::info!(
            provider = %prompt.provider,
            channel_id = channel_id.get(),
            tmux_session_name = %prompt.tmux_session_name,
            slash_command_kind = %kind,
            "deduped near-simultaneous machine slash-command control half (within 2s window); dropped BEFORE recording any external-input lease so the first active turn's lease is preserved"
        );
        return;
    }
    // A scanner row queued behind its hook's open announcement is that announcement once it landed.
    if crate::services::tui_prompt_dedupe::withdraw_row_announced_by_its_hook(
        &prompt,
        channel_id.get(),
    ) {
        tracing::info!(
            provider = %prompt.provider,
            channel_id = channel_id.get(),
            tmux_session_name = %prompt.tmux_session_name,
            "scanner row already announced by its hook; not announced again"
        );
        return;
    }
    let injected_class = relay_prompt_decision.injected_class;
    let task_notification =
        task_notification_prompt::observe(shared, &prompt, channel_id, injected_class);
    synthetic_start_wiring::post_passive_prompt_notice(
        shared,
        &prompt,
        channel_id,
        &relay_prompt_decision,
        task_notification,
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
    super::queue_io::schedule_deferred_idle_queue_kickoff_immediate(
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
    let Some(notify_http) = shared.serenity_http_or_token_fallback() else {
        tracing::warn!(
            provider = %prompt.provider,
            channel_id = channel_id.get(),
            tmux_session_name = %prompt.tmux_session_name,
            slash_command_kind = %kind,
            "skipping local-only slash-command note; provider serenity http unavailable"
        );
        return;
    };
    match super::http::dispatch_channel_message(
        &notify_http,
        channel_id,
        serenity::CreateMessage::new().content(note),
    )
    .await
    {
        Ok(message) => {
            crate::services::tui_prompt_dedupe::record_local_only_entry_id_after_note_delivery(
                prompt,
            );
            tracing::info!(
                provider = %prompt.provider,
                channel_id = channel_id.get(),
                tmux_session_name = %prompt.tmux_session_name,
                slash_command_kind = %kind,
                note_message_id = message.id.get(),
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

fn owner_channel_for_prompt(
    shared: &Arc<SharedData>,
    prompt: &ObservedTuiPrompt,
) -> Option<ChannelId> {
    let provider = ProviderKind::from_str(&prompt.provider)?;
    owner_channel_for_tmux_session(
        shared,
        &provider,
        &prompt.tmux_session_name,
        RelayEmissionKind::ObservedPrompt,
    )
}

fn owner_channel_for_tmux_session(
    _: &Arc<SharedData>,
    provider: &ProviderKind,
    tmux_session_name: &str,
    emission_kind: RelayEmissionKind,
) -> Option<ChannelId> {
    use crate::services::tui_prompt_dedupe as dedupe;
    let channel = dedupe::owner_channel_for_tmux_session(tmux_session_name)?;
    crate::services::session_host::thread_host::execution_for(channel, provider).endpoint()?;
    if matches!(emission_kind, RelayEmissionKind::Poll) {
        let row = super::inflight::load_inflight_state(provider, channel)?;
        let nonce = row
            .hosted_execution_nonce
            .as_deref()
            .filter(|value| !value.is_empty())?;
        if row.hosted_record_id.is_none()
            || row.turn_source != TurnSource::ExternalInput
            || row.tmux_session_name.as_deref() != Some(tmux_session_name)
        {
            return None;
        }
        crate::services::session_host::with_tmux_source_authority(
            tmux_session_name,
            |authority| {
                use crate::services::session_host;
                let marker =
                    session_host::session_temp_path_read_only(tmux_session_name, "spawn_nonce");
                if dedupe::owner_channel_for_tmux_session(tmux_session_name) != Some(channel)
                    || session_host::execution_closing(nonce)
                    || !std::fs::symlink_metadata(&marker).ok()?.is_file()
                    || std::fs::read_to_string(&marker).ok()?.trim() != nonce
                {
                    return None;
                }
                let binding =
                    dedupe::runtime_binding_for_tmux_session_under_source_authority(authority)?;
                let session = binding.session_id.as_deref()?;
                if row.session_id.as_deref() != Some(session)
                    || row.output_path.as_deref() != Some(binding.output_path.as_str())
                {
                    return None;
                }
                let pin = hosted_source::capture(
                    provider.as_str(),
                    tmux_session_name,
                    channel,
                    Path::new(&binding.output_path),
                    Some(session),
                )?;
                (pin.execution_nonce == nonce && hosted_source::validate(&pin)).then_some(())
            },
        )?;
    }
    Some(ChannelId::new(channel))
}

/// Dedupe the two slash-control halves before lease/anchor/synthetic ownership.
fn slash_command_control_turn_is_first_sighting(tmux_session_name: &str, kind: &str) -> bool {
    let now = std::time::Instant::now();
    let key = format!("{tmux_session_name}\u{0}{kind}");
    let mut guard = SLASH_COMMAND_CONTROL_LAST_POSTED
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    guard.retain(|_, posted_at| {
        now.duration_since(*posted_at) < SLASH_COMMAND_CONTROL_DEDUPE_WINDOW
    });
    if let Some(posted_at) = guard.get(&key) {
        if now.duration_since(*posted_at) < SLASH_COMMAND_CONTROL_DEDUPE_WINDOW {
            return false;
        }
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

/// The two-second kind gate owns external machine controls such as `/loop`.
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
#[path = "tui_prompt_relay/local_model_queue_wake_e2e_tests.rs"]
mod local_model_queue_wake_e2e;
#[cfg(all(test, unix))]
#[path = "tui_prompt_relay/relay_e2e/relay_e2e_tests.rs"]
pub(in crate::services::discord) mod relay_e2e;
#[cfg(test)]
mod tests;
#[cfg(all(test, unix))]
mod writer_notice_owner_tests;
