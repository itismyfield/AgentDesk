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
    claude_idle_prompt_observation_should_tail_response, claude_idle_safe_reanchor_offset,
    scan_claude_idle_transcript_for_last_prompt, scan_claude_idle_transcript_for_prompt,
};

#[cfg(unix)]
pub(in crate::services::discord) mod rehydration;
#[cfg(all(unix, test))]
use self::rehydration::pane_is_confirmed_dead_orphaned;
#[cfg(unix)]
use self::rehydration::{
    codex_tui_rehydrated_binding_from_rollout_path, rehydrate_existing_claude_tui_bindings,
    rehydrate_existing_codex_tui_bindings, rehydrated_claude_tui_binding_for_tmux_session,
};
#[cfg(all(unix, test))]
pub(in crate::services::discord) use rehydration::claude_pass_tests::rehydrate_owner_pane_for_tests;
#[cfg(all(unix, test))]
pub(crate) use rehydration::run_codex_rehydrate_pass_for_tests;

#[cfg(test)]
#[path = "tui_prompt_relay/bridge_gateway_tests.rs"]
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
#[cfg(test)]
use self::relay_ownership::external_input_relay_owner_for_watchers;
#[cfg(unix)]
use self::relay_ownership::resolved_codex_idle_relay_binding;
use self::relay_ownership::{
    RelayEmissionKind, TuiDirectObservedLeaseEarlyReturnGuard, claim_should_adopt_relay_owner,
    clear_external_input_bridge_lease_if_current, clear_observed_external_turn_lease_if_current,
    external_input_relay_binding,
    external_input_relay_output_path, external_input_relay_start_offset,
    parse_external_input_relay_owner,
    record_observed_external_turn_lease,
    session_bound_discord_delivery_enabled,
};

mod synthetic_orphan_reclaim; // #3982 orphan-at-birth reclaim trigger (see module doc)
pub(in crate::services::discord) mod synthetic_start;
#[cfg(unix)]
pub(in crate::services::discord) use synthetic_start::bridge_handoff::capture_dormant_partial;
mod synthetic_start_wiring; // #4002 shared Path-X wiring with #4082 neutral-note gate
#[cfg(test)]
use self::synthetic_start::build_tui_direct_synthetic_inflight_state;
#[cfg(test)]
pub(in crate::services::discord) use self::synthetic_start::synthetic_start_offset_carry_forward;
#[cfg(unix)]
use self::synthetic_start::wait_for_tui_direct_synthetic_non_bridge_claim;
use self::synthetic_start::{
    restore_pending_starts, tui_direct_synthetic_inflight_active_for_prompt,
};
#[cfg(all(test, unix))]
pub(in crate::services::discord) use super::watcher_lifecycle_decision::tui_direct_watcher_synthetic_inflight_matches;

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
    advance_claude_tmux_runtime_binding_offset, claude_tui_rehydrate_start_offset,
    resolve_rehydrated_tmux_channel_id, spawn_claude_idle_transcript_relay,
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
const TUI_DIRECT_SYNTHETIC_CLAIM_WAIT: Duration = Duration::from_secs(2);
const TUI_DIRECT_SYNTHETIC_CLAIM_POLL: Duration = Duration::from_millis(100);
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

    // #3154 restart durability: restore any durable pending synthetic
    // turn-starts for this provider before the observer loop runs, so a dcserver
    // restart mid-wait neither loses the wakeup turn nor resubmits its prompt.
    restore_pending_starts(&shared, &provider);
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
        let provider = ProviderKind::from_str_or_unsupported(&prompt.provider);
        super::queue_io::schedule_deferred_idle_queue_kickoff_immediate(
            shared.clone(),
            provider,
            channel_id,
            "local_only_slash_command",
        );
        let kind = control.kind.as_str();
        let Some(note) = prepare_local_only_slash_control_note(&prompt, kind) else {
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
                    &prompt,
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
    let Some(task_notification) = synthetic_start_wiring::post_passive_prompt_notice(
        shared,
        &prompt,
        channel_id,
        &relay_prompt_decision,
        task_notification,
    )
    .await
    else {
        return;
    };
    // #3811: TUI-direct is an id-0 synthetic turn — clear any stale interactive 요청 anchor.
    let live_events = &shared.ui.placeholder_live_events;
    live_events.set_turn_request_anchor(channel_id, None, None);
    let mut lease = record_observed_external_turn_lease(shared, &prompt, channel_id);
    let mut observed_lease_early_return_guard = TuiDirectObservedLeaseEarlyReturnGuard::arm(
        &prompt.provider,
        &prompt.tmux_session_name,
        channel_id,
        lease.generation,
    );
    let Some(task_gate) = task_notification_prompt::resolve_gate(
        shared,
        &prompt,
        channel_id,
        injected_class,
        &lease,
        task_notification,
    )
    .await
    else {
        return;
    };
    let notify_http = task_gate.notify_http;
    let task_card_anchor = task_gate.card_anchor;
    // #3164 / #750 invariant: the `⏳` MUST be added by the SAME bot identity that
    // later removes it (the shared reaction remove path only removes `@me`; a
    // different bot leaves the hourglass forever). The note BODY may be any bot
    // (`notify_http`), but the reaction never falls back to it — on resolve failure
    // we skip the add (warn). R2 issue-1: resolve the add-bot from the SAME source
    // the completion removes with (this relay's `serenity_http_or_token_fallback()`,
    // the watcher's `http`), NOT a name-only `resolve_bot_http` (which in a multi-
    // runtime/same-provider deployment can pick a DIFFERENT account and re-break add≡remove).
    let command_http = shared.serenity_http_or_token_fallback();
    if command_http.is_none() {
        tracing::warn!(
            provider = %prompt.provider,
            channel_id = channel_id.get(),
            turn_id = lease.turn_id.as_deref().unwrap_or(""),
            session_key = lease.session_key.as_deref().unwrap_or(""),
            relay_owner = lease.relay_owner.as_str(),
            runtime_kind = lease.runtime_kind.map(RuntimeHandoffKind::as_str).unwrap_or("unknown"),
            "skipping TUI-direct ⏳ reaction; provider serenity http unavailable \
             (adding with a different bot would leave an un-removable hourglass)"
        );
    }
    // #5188 (R3): kind-aware gate — a session-resetting `/clear` joins the
    // passive classes; its inflight was pinned to a transcript about to freeze.
    let suppresses_user_turn_lifecycle = injected_prompt_suppresses_user_turn_lifecycle(
        injected_class,
        relay_prompt_decision.slash_command_kind.as_deref(),
    );
    let deferred_synthetic_start: bool;
    if suppresses_user_turn_lifecycle {
        // #3178/#5188: SystemContinuation and a session-resetting `/clear` render
        // a neutral note and stop there — no anchor, no ⏳, no synthetic inflight.
        // Every other SlashCommandControl takes the active-turn `else` block.
        synthetic_start_wiring::post_suppressed_injection_note(
            &notify_http,
            channel_id,
            &prompt,
            injected_class,
            relay_prompt_decision.slash_command_kind.as_deref(),
        )
        .await;
        return;
    } else {
        // #3178 (codex fix): a SlashCommandControl is a FULL active turn now (anchor +
        // ⏳ + synthetic inflight like HumanTuiDirect). Its anchor content carries the
        // /loop directive body but never the <command-*> wrapper or Compacted stdout;
        // the #3153 duplicate half was already dropped before the lease record above.
        // #4055: a `<task-notification>` auto-turn's card was already confirmed
        // through the durable authority above. This block only attaches the
        // existing card id to the normal synthetic-turn lifecycle.
        // HumanTuiDirect keeps the raw render; SystemContinuation handled above (#3100).
        let content = if matches!(injected_class, InjectedPromptClass::SlashCommandControl) {
            let kind = relay_prompt_decision
                .slash_command_kind
                .as_deref()
                .expect("slash command control decisions carry a kind");
            format_slash_command_control_note(&prompt.tmux_session_name, kind, &prompt.prompt)
        } else if matches!(injected_class, InjectedPromptClass::TaskNotificationEvent) {
            String::new()
        } else {
            scheduled_prompt::direct_prompt_notice(&prompt).await
        };
        let notification_anchor_message_id = if let Some(message_id) = task_card_anchor {
            synthetic_start_wiring::record_prompt_id_after_post(&prompt, None);
            message_id
        } else {
            match super::http::dispatch_channel_message(
                &notify_http,
                channel_id,
                serenity::CreateMessage::new().content(content),
            )
            .await
            {
                Ok(message) => {
                    synthetic_start_wiring::record_prompt_id_after_post(&prompt, None);
                    message.id
                }
                Err(error) => {
                    synthetic_start_wiring::record_prompt_id_after_post(&prompt, Some(&error));
                    tracing::warn!(
                        provider = %prompt.provider,
                        channel_id = channel_id.get(),
                        turn_id = lease.turn_id.as_deref().unwrap_or(""),
                        session_key = lease.session_key.as_deref().unwrap_or(""),
                        relay_owner = lease.relay_owner.as_str(),
                        runtime_kind = lease.runtime_kind.map(RuntimeHandoffKind::as_str).unwrap_or("unknown"),
                        error = %error,
                        "failed to send SSH-direct TUI prompt notify"
                    );
                    return;
                }
            }
        };
        let synthetic_anchor =
            synthetic_start_wiring::establish_tui_direct_synthetic_lifecycle_anchor(
                shared,
                command_http.clone(),
                channel_id,
                &prompt,
                notification_anchor_message_id,
                &relay_prompt_decision,
                lease.generation,
            )
            .await;
        let anchor_message_id = synthetic_anchor.message_id;
        // #3174: turn-identity guard on the ⏳ lifecycle. A lease-gated completion
        // firing inside the sub-second notify+⏳-add window left a deferred marker;
        // now that THIS turn's anchor exists, drain it (⏳ → ✅ swap). P1: drain ONLY
        // the `lease.generation` match (never cross-consume a newer turn). P2: PEEK
        // first, consume only with `command_http`, else leave it within its TTL.
        // Pure decision: [`decide_deferred_anchor_completion_drain`]; no-marker no-op.
        match decide_deferred_anchor_completion_drain(
            &prompt.provider,
            &prompt.tmux_session_name,
            lease.generation,
            command_http.is_some(),
        ) {
            DeferredAnchorCompletionDrain::Complete => {
                // command_http is available (decision required it) — deliver.
                let _ = complete_tui_direct_prompt_anchor_lifecycle_if_present(
                    shared,
                    &prompt.provider,
                    &prompt.tmux_session_name,
                    channel_id,
                    lease.generation,
                    "relay_record_prompt_anchor_drains_deferred_lease_gated_completion",
                )
                .await;
            }
            DeferredAnchorCompletionDrain::LeftIntactHttpUnavailable => {
                // #3174 codex P2: command_http unavailable — the decision LEFT the
                // marker set (did not consume it), so the deferred completion stays
                // claimable (within its TTL) instead of losing the ⏳ → ✅ swap.
                tracing::warn!(
                    provider = %prompt.provider,
                    channel_id = channel_id.get(),
                    tmux_session_name = %prompt.tmux_session_name,
                    turn_lease_generation = lease.generation,
                    "#3174: deferred lease-gated completion owed but command_http unavailable; left marker intact (fail-open) rather than dropping the ⏳ swap"
                );
            }
            DeferredAnchorCompletionDrain::NoMarker => {}
        }
        // #3099: a `<task-notification>` auto-turn earns the same synthetic ownership
        // as human direct input (its ⏳ cleanup anchors on its own id), so it does NOT
        // short-circuit here. Only SystemContinuation skips this active-turn block.
        debug_assert!(
            injected_class.is_human_active_turn()
                || matches!(
                    injected_class,
                    InjectedPromptClass::TaskNotificationEvent
                        | InjectedPromptClass::SlashCommandControl
                ),
            "passive system injections must not reach active-turn handling",
        );
        deferred_synthetic_start = synthetic_start_wiring::wire_tui_direct_synthetic_turn_start(
            shared,
            channel_id,
            &prompt,
            anchor_message_id,
            synthetic_anchor.owned_placeholder,
            &relay_prompt_decision,
            &mut lease,
        )
        .await;
        tracing::info!(
            provider = %prompt.provider,
            channel_id = channel_id.get(),
            tmux_session_name = %prompt.tmux_session_name,
            turn_id = lease.turn_id.as_deref().unwrap_or(""),
            session_key = lease.session_key.as_deref().unwrap_or(""),
            relay_owner = lease.relay_owner.as_str(),
            runtime_kind = lease.runtime_kind.map(RuntimeHandoffKind::as_str).unwrap_or("unknown"),
            anchor_message_id = anchor_message_id.get(),
            synthetic_inflight = tui_direct_synthetic_inflight_active_for_prompt(&prompt.provider, channel_id, &prompt.tmux_session_name),
            "SSH-direct TUI prompt notified; runtime relay attached synthetic ownership when possible"
        );
    }
    observed_lease_early_return_guard.disarm();
    if !deferred_synthetic_start
        && let Some(provider) = ProviderKind::from_str(&prompt.provider)
    {
        clear_external_input_bridge_lease_if_current(
            &provider,
            &prompt.tmux_session_name,
            channel_id,
            &lease,
        );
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

/// Tmux and poll owners require the watcher registry. Herdr prompts may use a dedupe
/// candidate approved by the boot configuration because their watcher can be absent.
fn owner_channel_for_tmux_session(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    tmux_session_name: &str,
    emission_kind: RelayEmissionKind,
) -> Option<ChannelId> {
    let registry_owner = shared
        .tmux_watchers
        .owner_channel_for_tmux_session(tmux_session_name);
    let dedupe_owner =
        crate::services::tui_prompt_dedupe::owner_channel_for_tmux_session(tmux_session_name);
    // An idle poll of an admitted Herdr pane's own source is not drift; the Herdr path relays it.
    #[cfg(unix)]
    if let (RelayEmissionKind::Poll, None, Some(channel)) =
        (emission_kind, registry_owner, dedupe_owner)
        && herdr_source::admitted_herdr_source_is_live(channel, tmux_session_name)
    {
        return None;
    }
    let resolved = match (emission_kind, registry_owner, dedupe_owner) {
        (RelayEmissionKind::ObservedPrompt, None, Some(channel))
            if crate::services::session_host::thread_host::runs_herdr(channel) =>
        {
            Some(ChannelId::new(channel))
        }
        _ => resolve_owner_channel_authoritatively(tmux_session_name, registry_owner, dedupe_owner),
    };
    if resolved.is_none() && registry_owner.is_none() && dedupe_owner.is_some() {
        let emission_count = matches!(emission_kind, RelayEmissionKind::ObservedPrompt) as u64;
        super::idle_relay_drift::on_idle_relay_drift(
            shared,
            provider.clone(),
            tmux_session_name,
            emission_count,
        );
    }
    resolved
}

/// Pure decision core for [`owner_channel_for_tmux_session`], split out so the
/// registry-single-authority + drift-alert behaviour is unit-testable.
fn resolve_owner_channel_authoritatively(
    tmux_session_name: &str,
    registry_owner: Option<ChannelId>,
    dedupe_owner: Option<u64>,
) -> Option<ChannelId> {
    match (registry_owner, dedupe_owner) {
        (Some(registry_channel), _) => Some(registry_channel),
        (None, Some(dedupe_channel)) => {
            // #3018: registry miss + mirror hit == drift; never route from the mirror
            // (not a reverse authority). #3306: rate-limit this single drift-alert WARN.
            let warn_decision = super::idle_relay_drift::should_emit_drift_warn(tmux_session_name);
            if warn_decision.emit {
                tracing::warn!(
                    tmux_session_name = %tmux_session_name,
                    dedupe_channel_id = dedupe_channel,
                    suppressed_count = warn_decision.suppressed_count,
                    drift_age_secs = warn_decision.drift_age_secs,
                    "tmux-session→channel registry miss while dedupe mirror has a mapping; \
                     treating registry as single authority and dropping (drift alert)"
                );
            }
            None
        }
        (None, None) => None,
    }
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
