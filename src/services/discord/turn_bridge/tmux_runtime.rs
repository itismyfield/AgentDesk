use super::super::*;
use crate::domain::lifecycle::InflightRestartMode;
use crate::services::provider::cancel_token_cleanup::executor::{
    CleanupOutcome, CleanupRequest, TmuxCleanupIntent,
};
use crate::services::provider::{CancelToken, ProviderKind};
use crate::services::session_host::{HostKind, HostSessionRef, host_for};
use std::time::Duration;

// #3479: behavior-preserving decomposition of this giant module. The pure
// interrupt-policy decisions, the `ps`-backed process-table discovery, and the
// OS-level PID-exit observation moved verbatim into sibling leaf modules; the
// async orchestration + session-teardown logic stays here and reaches the
// moved items by their original bare names via these glob/explicit re-imports.
pub mod claude_stop_delivery;
pub mod claude_stop_identity;
pub mod claude_stop_pane;
mod native_stop;
#[cfg(all(any(test, feature = "test-support"), unix))]
pub mod native_stop_probe_test_support;
pub use native_stop::NativeStop;
#[cfg(unix)]
pub mod codex_stop_delivery;
#[cfg(all(any(test, feature = "test-support"), unix))]
pub mod codex_stop_delivery_hook_test_support;
#[cfg(all(any(test, feature = "test-support"), unix))]
pub mod codex_stop_delivery_test_support;
mod interrupt_policy;
pub mod judged_stop;
#[cfg(all(any(test, feature = "test-support"), unix))]
pub mod judged_stop_test_support;
mod owned_input_stop;
mod pid_exit;
mod process_backend_cancel;
pub mod process_table;
pub mod session_stop;
pub mod stop_host;

use claude_stop_delivery::interrupt_claude_turn_session_preserving;
use interrupt_policy::*;
use pid_exit::wait_for_pid_exit;
use process_backend_cancel::{
    hard_stop_unresponsive_process_backend_turn, interrupt_process_backend_turn,
};
use process_table::{provider_cli_pid_in_tmux, send_sigint};
use stop_host::{LegacyTmuxName, StopOutcome, StopTarget};

pub(in crate::services::discord) use session_stop::SessionStop;

#[cfg(unix)]
pub use codex_stop_delivery::herdr_marked;
#[cfg(any(test, feature = "test-support"))]
pub use judged_stop::begin_command_stop;
pub use judged_stop::{ChannelJudgement, ChannelStop, CommandStop, begin_user_stop, keeps_turn};

// #3169: `mod.rs`'s cancel epilogue records this sentinel via the
// `tmux_runtime::ANONYMOUS_TURN_BRIDGE_TEARDOWN_REASON` path, so re-export it
// from the module root at its original visibility now that it lives in the
// `interrupt_policy` leaf module.
pub(in crate::services::discord) use interrupt_policy::ANONYMOUS_TURN_BRIDGE_TEARDOWN_REASON;

#[cfg(unix)]
pub fn tmux_generation_file_mtime_ns(tmux_session_name: &str) -> i64 {
    crate::services::tmux_common::spawn_markers::read_generation_file_mtime_ns(tmux_session_name)
}

#[cfg(not(unix))]
pub fn tmux_generation_file_mtime_ns(_tmux_session_name: &str) -> i64 {
    0
}

use crate::domain::tmux_cleanup::TmuxCleanupPolicy;

/// Upper bound for how long we wait for the provider CLI to exit on its own
/// after the C-c / SIGINT-fallback interrupt was delivered. #2426: this used
/// to be an unconditional `tokio::sleep`; we now subscribe to the provider's
/// PID exit (kqueue on macOS, pidfd on Linux) and only fall back to the
/// upper-bound when the exit signal never fires. The constant is now a
/// *safety net*, not the primary timing source.
const PROVIDER_INTERRUPT_SETTLE: Duration = Duration::from_millis(750);
/// Upper bound for the post-SIGINT grace period before we escalate to
/// SIGKILL. Same #2426 rationale as `PROVIDER_INTERRUPT_SETTLE`: when the
/// provider exits cleanly we observe its PID exit and proceed immediately.
const PROVIDER_HARD_STOP_GRACE: Duration = Duration::from_millis(1500);

fn tmux_ready_for_input_without_tui_pane(tmux_session_name: &str, provider: &ProviderKind) -> bool {
    let binding =
        crate::services::tui_prompt_dedupe::runtime_binding_for_tmux_session(tmux_session_name);
    let runtime_kind = binding
        .as_ref()
        .map(|binding| binding.runtime_kind)
        .or_else(|| {
            crate::services::tmux_common::resolve_tmux_runtime_kind_marker(tmux_session_name)
        });
    if let Some(ready) = binding
        .as_ref()
        .and_then(|binding| {
            crate::services::tui_turn_state::runtime_binding_ready_for_input(
                provider, binding, true,
            )
        })
        .map(crate::services::tui_turn_state::TuiReadyState::is_ready)
    {
        return ready;
    }
    crate::services::provider::tmux_session_fallback_ready_for_input(
        tmux_session_name,
        provider,
        runtime_kind,
    )
    .is_some_and(crate::services::pane_readiness::FallbackPaneReadiness::is_ready)
}

#[cfg(test)]
pub(in crate::services::discord) async fn interrupt_provider_cli_turn(
    provider: &ProviderKind,
    token: &Arc<CancelToken>,
    reason: &str,
) -> ProviderTurnInterruptOutcome {
    interrupt_on(&StopTarget::for_token(token), provider, token, reason).await
}

/// Interrupts a judged session without cancelling or settling a mailbox turn.
async fn interrupt_session_on(
    target: &StopTarget,
    provider: &ProviderKind,
    reason: &str,
    observed_open: Arc<dyn Fn() -> bool + Send + Sync>,
) -> ProviderTurnInterruptOutcome {
    interrupt_observed_session_on(target, provider, reason, observed_open, None).await
}

async fn interrupt_owned_input_on(
    target: &StopTarget,
    reason: &str,
    observed_open: Arc<dyn Fn() -> bool + Send + Sync>,
    source: crate::services::tui_o::shadow::SourceBinding,
) -> ProviderTurnInterruptOutcome {
    interrupt_observed_session_on(
        target,
        &ProviderKind::Claude,
        reason,
        observed_open,
        Some(source),
    )
    .await
}

async fn interrupt_observed_session_on(
    target: &StopTarget,
    provider: &ProviderKind,
    reason: &str,
    observed_open: Arc<dyn Fn() -> bool + Send + Sync>,
    owned_source: Option<crate::services::tui_o::shadow::SourceBinding>,
) -> ProviderTurnInterruptOutcome {
    let Some(name) = target.legacy_name() else {
        return stop_host::not_sent();
    };
    if !observed_open() {
        return stop_host::not_sent();
    }
    if matches!(provider, ProviderKind::Claude) {
        if let Some(source) = owned_source {
            return claude_stop_delivery::interrupt_owned_claude_session(
                name.as_str().to_string(),
                reason,
                observed_open,
                source,
            )
            .await;
        }
        return claude_stop_delivery::interrupt_claude_session(
            None,
            Some(name.as_str().to_string()),
            reason,
            Some(observed_open),
            None,
        )
        .await;
    }
    // The name-only adapter never publishes a generation or becomes a mailbox token.
    let token = Arc::new(CancelToken::from_persisted_turn_nonce(None));
    token.bind_unmanaged_session_name(name.as_str());
    interrupt_on(target, provider, &token, reason).await
}

async fn interrupt_on(
    target: &StopTarget,
    provider: &ProviderKind,
    token: &Arc<CancelToken>,
    reason: &str,
) -> ProviderTurnInterruptOutcome {
    let tracked_child_pid = token.child_pid_value();
    let tmux_session_name = match target {
        StopTarget::Process => {
            return interrupt_process_backend_turn(provider, tracked_child_pid, reason);
        }
        StopTarget::LegacyTmux(name) => name.as_str(),
        _ => return stop_host::interrupt_unhosted(target, provider, token, reason).await,
    };
    let tmux_session = Some(tmux_session_name.to_string());
    let Some(plan) = provider_turn_interrupt_plan(provider) else {
        return ProviderTurnInterruptOutcome {
            tmux_session,
            sent_keys: false,
            fallback_sigint_pid: None,
            missing_tmux_session: false,
            sigint_target_missing: false,
        };
    };

    // #3207 (part 1): claude's legacy interrupt was a direct SIGINT to the CLI,
    // which exits it, collapses the pane to bash, and makes the watcher tear the
    // whole tmux session down ("dead session after turn") — destroying the
    // reusable session + context on a mere turn-stop. Replace it with a
    // session-preserving turn cancel: ESC to the interactive TUI, or a
    // stream-json `control_request{interrupt}` to the wrapper FIFO. SIGINT /
    // session teardown stays exclusively in `cancel_active_token` for the
    // `CleanupSession` policy (genuine "terminate the session" intent), so a
    // `PreserveSession` user stop (`!stop` / ⏳ removal / watchdog) cancels only
    // the turn and the next message warm-resumes instead of cold-starting.
    if matches!(provider, ProviderKind::Claude) {
        let _ = plan; // claude takes the dedicated session-preserving path below
        return interrupt_claude_turn_session_preserving(token, tmux_session, reason).await;
    }

    // #1260: an empty key list means "no keys to send; go straight to the
    // SIGINT fallback". Used by claude, where C-c on the pane targets the
    // wrapper PID and would tear the session down. We treat the empty-key
    // path as an unconditional success so the SIGINT-fallback section below
    // still runs.
    let sent_keys = if plan.keys.is_empty() {
        true
    } else {
        let session_for_send = tmux_session_name.to_string();
        let keys = plan.keys.to_vec();
        let send_result = tokio::task::spawn_blocking(move || {
            crate::services::session_host::TmuxHost.interrupt_keys(&session_for_send, &keys)
        })
        .await;

        match send_result {
            Ok(Ok(output)) if output.status.success() => true,
            Ok(Ok(output)) => {
                let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
                tracing::warn!(
                    "provider turn interrupt send-keys failed: provider={} session={} reason={} status={} stderr={}",
                    provider.as_str(),
                    tmux_session_name,
                    reason,
                    output.status,
                    stderr
                );
                false
            }
            Ok(Err(error)) => {
                tracing::warn!(
                    "provider turn interrupt send-keys error: provider={} session={} reason={} error={}",
                    provider.as_str(),
                    tmux_session_name,
                    reason,
                    error
                );
                false
            }
            Err(error) => {
                tracing::warn!(
                    "provider turn interrupt send-keys join error: provider={} session={} reason={} error={}",
                    provider.as_str(),
                    tmux_session_name,
                    reason,
                    error
                );
                false
            }
        }
    };

    if !sent_keys {
        return ProviderTurnInterruptOutcome {
            tmux_session,
            sent_keys,
            fallback_sigint_pid: None,
            missing_tmux_session: false,
            sigint_target_missing: false,
        };
    }

    // #2426: instead of an unconditional `sleep(PROVIDER_INTERRUPT_SETTLE)`,
    // observe the provider PID's actual exit. We look up the provider PID
    // *before* waiting so we can subscribe to its exit signal (kqueue on
    // macOS, pidfd_open+poll on Linux). When the provider exits cleanly the
    // wait returns immediately; otherwise the 750ms upper bound matches the
    // pre-#2426 behavior as a safety net.
    let preinterrupt_session = tmux_session_name.to_string();
    let preinterrupt_provider = provider.clone();
    let early_provider_pid = tokio::task::spawn_blocking(move || {
        provider_cli_pid_in_tmux(
            &preinterrupt_session,
            &preinterrupt_provider,
            tracked_child_pid,
        )
    })
    .await
    .ok()
    .flatten();
    if let Some(pid) = early_provider_pid {
        wait_for_pid_exit(pid, PROVIDER_INTERRUPT_SETTLE).await;
    } else {
        // Fall back to the original wall-clock wait when we can't observe a
        // PID directly (e.g. provider not yet visible in `ps` output).
        tokio::time::sleep(PROVIDER_INTERRUPT_SETTLE).await;
    }

    let session_for_probe = tmux_session_name.to_string();
    let provider_for_probe = provider.clone();
    let probe = tokio::task::spawn_blocking(move || {
        let ready_for_input =
            tmux_ready_for_input_without_tui_pane(&session_for_probe, &provider_for_probe);
        let provider_pid =
            provider_cli_pid_in_tmux(&session_for_probe, &provider_for_probe, tracked_child_pid);
        (ready_for_input, provider_pid)
    })
    .await;

    let (ready_for_input, provider_pid) = match probe {
        Ok(values) => values,
        Err(error) => {
            tracing::warn!(
                "provider turn interrupt probe join error: provider={} session={} reason={} error={}",
                provider.as_str(),
                tmux_session_name,
                reason,
                error
            );
            (false, None)
        }
    };

    let resolved_sigint_pid =
        fallback_sigint_pid_for_provider(provider, ready_for_input, provider_pid);

    // #3169 (death #3): on an anonymous/internal `PreserveSession` teardown
    // (reason == `turn_bridge_cancelled`, i.e. no user `cancel_source`), claude
    // must NOT receive the teardown SIGINT — for a busy claude that SIGINT is a
    // process kill that tears down the reusable session (the warm-followup
    // self-collision). Drop the fallback target on that path and leave the live
    // turn for the watcher to reconcile. User-explicit stops and non-claude
    // providers are unaffected (see `claude_teardown_sigint_suppressed`).
    let suppress_claude_teardown_sigint = claude_teardown_sigint_suppressed(provider, reason);
    if suppress_claude_teardown_sigint && (resolved_sigint_pid.is_some() || !ready_for_input) {
        tracing::warn!(
            "provider turn interrupt SIGINT suppressed: provider={} session={} reason={} \
             detail=anonymous_preserve_session_teardown (claude SIGINT==process-kill on a busy TUI; \
             leaving live turn for watcher reconcile to avoid #3169 warm-followup session kill)",
            provider.as_str(),
            tmux_session_name,
            reason
        );
    }
    let fallback_sigint_pid = if suppress_claude_teardown_sigint {
        None
    } else {
        resolved_sigint_pid
    };

    // #3029(A): on the SIGINT-only path (claude — empty key list, so the
    // direct SIGINT is the *only* way to reach the turn), an active turn
    // (`ready_for_input == false`) that yields no SIGINT target is a silent
    // no-op: nothing actually interrupts the provider even though the caller
    // marks the turn [Stopped]. `ready_for_input == false` here means the
    // confirmation re-probe agreed the turn is genuinely generating (an idle
    // pane correctly resolves to `None` and is intentionally left alone, #3021).
    // Flag this so the hard-stop path escalates instead of trusting an
    // unconditional success.
    //
    // #3169: when we deliberately suppressed claude's teardown SIGINT above,
    // the absent target is INTENTIONAL — not a missed interrupt. Force
    // `sigint_target_missing = false` so the hard-stop path does not "escalate"
    // by re-delivering the very SIGINT we just suppressed (which would re-kill
    // the session we are trying to preserve).
    let sigint_target_missing = if suppress_claude_teardown_sigint {
        false
    } else {
        interrupt_sigint_target_missing(
            provider,
            plan.keys.is_empty(),
            ready_for_input,
            fallback_sigint_pid,
        )
    };
    if sigint_target_missing {
        tracing::error!(
            "provider turn interrupt SIGINT target missing: provider={} session={} reason={} \
             detail=active_turn_without_provider_pid (PID lookup returned None; SIGINT not delivered) — escalating",
            provider.as_str(),
            tmux_session_name,
            reason
        );
    }

    if let Some(pid) = fallback_sigint_pid {
        if let Err(error) = send_sigint(pid) {
            tracing::warn!(
                "provider turn interrupt SIGINT fallback failed: provider={} session={} pid={} reason={} error={}",
                provider.as_str(),
                tmux_session_name,
                pid,
                reason,
                error
            );
        } else {
            tracing::info!(
                "provider turn interrupt SIGINT fallback sent: provider={} session={} pid={} reason={}",
                provider.as_str(),
                tmux_session_name,
                pid,
                reason
            );
        }
    }

    ProviderTurnInterruptOutcome {
        tmux_session,
        sent_keys,
        fallback_sigint_pid,
        missing_tmux_session: false,
        sigint_target_missing,
    }
}

pub fn bind_cancel_token_tmux_runtime(
    provider: &ProviderKind,
    token: &Arc<CancelToken>,
    tmux_session_name: &str,
    reason: &str,
) -> Option<u32> {
    bind_token_name(provider, token, tmux_session_name);
    // Another host's pane is never searched for a PID, so no kill can target one.
    if !super::super::host_liveness::local_tmux(tmux_session_name, None) {
        return None;
    }
    register_legacy_pid(provider, token, tmux_session_name, reason)
}

/// Binds a name a stop judged legacy tmux; that verdict stands, so no marker is read again.
fn bind_judged_legacy(
    provider: &ProviderKind,
    token: &Arc<CancelToken>,
    name: &LegacyTmuxName,
    reason: &str,
) -> Option<u32> {
    bind_token_name(provider, token, name.as_str());
    register_legacy_pid(provider, token, name.as_str(), reason)
}

fn bind_token_name(provider: &ProviderKind, token: &CancelToken, tmux_session_name: &str) {
    if matches!(provider, ProviderKind::Claude) {
        token.bind_claude_tmux_session(tmux_session_name);
    } else {
        token.bind_unmanaged_session_name(tmux_session_name);
    }
}

fn register_legacy_pid(
    provider: &ProviderKind,
    token: &Arc<CancelToken>,
    tmux_session_name: &str,
    reason: &str,
) -> Option<u32> {
    let tracked_child_pid = token.child_pid_value();
    let provider_pid = provider_cli_pid_in_tmux(tmux_session_name, provider, tracked_child_pid);
    if let Some(pid) = provider_pid {
        token.store_child_pid_if_empty(pid);
        tracing::info!(
            "cancel token tmux runtime rebound: provider={} session={} pid={} reason={}",
            provider.as_str(),
            tmux_session_name,
            pid,
            reason
        );
    } else {
        tracing::warn!(
            "cancel token tmux runtime rebound without provider pid: provider={} session={} reason={}",
            provider.as_str(),
            tmux_session_name,
            reason
        );
    }
    provider_pid
}

/// Standard turn-stop sequence: send the provider abort key (e.g. C-c) FIRST,
/// give the CLI ~750ms to settle / send SIGINT fallback, and THEN flip the
/// cooperative cancel flag + SIGKILL the wrapper PID.
///
/// #1218: When `cancel_active_token` runs first, `kill_pid_tree(child_pid)`
/// kills the agentdesk tmux-wrapper, which is the foreground process of the
/// tmux session. The session then dies, and the subsequent
/// `tmux send-keys -t =name C-c` fails with "can't find pane". For Claude
/// streaming this is masked because the session teardown also stops claude;
/// but for handoff/restart turns where `child_pid` is `None` (Codex/Qwen TUI,
/// resumed runs) the SIGKILL is a no-op and only the C-c can stop the CLI.
/// In that case the wrong order leaves the provider running and the user
/// sees stop "fail".
///
/// Raw stops use this sequence; Native preserve stops confirm the same turn ended
/// before their caller reuses the existing post-publish recovery.
pub async fn stop_active_turn(
    provider: &ProviderKind,
    token: &Arc<CancelToken>,
    cleanup_policy: TmuxCleanupPolicy,
    reason: &str,
) -> bool {
    stop_active_turn_with_outcome(provider, token, cleanup_policy, reason)
        .await
        .termination_recorded
}

/// [`stop_active_turn`], reporting who settles the turn: only a legacy stop's inflight may go.
pub async fn stop_active_turn_with_outcome(
    provider: &ProviderKind,
    token: &Arc<CancelToken>,
    cleanup_policy: TmuxCleanupPolicy,
    reason: &str,
) -> StopOutcome {
    let target = StopTarget::for_token(token);
    stop_active_turn_on(&target, provider, token, cleanup_policy, reason).await
}

/// [`stop_active_turn`], or for a force-kill whose verdict approved `Some(name)` (`None`: a process
/// turn) a stop that reads no marker again and refuses a token naming another session.
pub async fn stop_approved_turn(
    provider: &ProviderKind,
    token: &Arc<CancelToken>,
    approved: Option<Option<&str>>,
    cleanup_policy: TmuxCleanupPolicy,
    reason: &str,
) -> bool {
    let target = StopTarget::judge(token.tmux_session_name(), approved);
    stop_active_turn_on(&target, provider, token, cleanup_policy, reason)
        .await
        .termination_recorded
}

/// Every stage acts on `target`, never on a name the token holds by then.
pub async fn stop_active_turn_on(
    target: &StopTarget,
    provider: &ProviderKind,
    token: &Arc<CancelToken>,
    cleanup_policy: TmuxCleanupPolicy,
    reason: &str,
) -> StopOutcome {
    let interrupt_outcome = interrupt_on(target, provider, token, reason).await;
    let cleanup = cancel_active_token_on(Some(target), token, cleanup_policy, reason);
    let outcome = &interrupt_outcome;
    hard_stop_unresponsive_provider_cli_turn(
        provider,
        token,
        target,
        cleanup_policy,
        outcome,
        reason,
    )
    .await;
    StopOutcome {
        termination_recorded: cleanup.termination_confirmed(),
        settlement: target.settlement(cleanup.host_refused),
    }
}

async fn hard_stop_unresponsive_provider_cli_turn(
    provider: &ProviderKind,
    token: &Arc<CancelToken>,
    target: &StopTarget,
    cleanup_policy: TmuxCleanupPolicy,
    interrupt_outcome: &ProviderTurnInterruptOutcome,
    reason: &str,
) {
    if cleanup_policy.should_cleanup_tmux() || !target.reaches_legacy_host() {
        return;
    }

    let tmux_session_name = target.legacy_name().map(|name| name.as_str().to_string());
    let Some(tmux_session_name) = tmux_session_name else {
        hard_stop_unresponsive_process_backend_turn(provider, token, interrupt_outcome, reason)
            .await;
        return;
    };

    // #2426: replace the unconditional `sleep(PROVIDER_HARD_STOP_GRACE)`
    // with PID-exit observation on the SIGINT target. If the SIGINT actually
    // worked the provider exits within milliseconds and we proceed to the
    // re-probe immediately; the 1.5s upper bound is now a safety net for
    // pathological providers that swallow SIGINT.
    //
    // Codex review HIGH: the wait_for_pid_exit return value must NOT be
    // discarded. If it returns `true` the SIGINT target genuinely exited —
    // continuing to pass that stale PID through `hard_stop_pid_for_unresponsive_provider`
    // → `kill_pid_tree` risks killing an unrelated process if the OS has
    // recycled the PID by then. Track the effective fallback locally so
    // escalation can only target a currently-observed provider PID from
    // the tmux pane probe when the original SIGINT target has exited.
    let effective_fallback_sigint_pid =
        if let Some(target_pid) = interrupt_outcome.fallback_sigint_pid {
            let exited = wait_for_pid_exit(target_pid, PROVIDER_HARD_STOP_GRACE).await;
            if exited { None } else { Some(target_pid) }
        } else {
            tokio::time::sleep(PROVIDER_HARD_STOP_GRACE).await;
            None
        };

    let tracked_child_pid = token.child_pid_value();
    let provider_for_probe = provider.clone();
    let session_for_probe = tmux_session_name.clone();
    let probe = tokio::task::spawn_blocking(move || {
        let pane_pid = host_for(HostKind::Tmux)
            .execution_pid(HostSessionRef::tmux(&session_for_probe))
            .ok()
            .flatten();
        let session_alive = pane_pid.is_some();
        let ready_for_input =
            tmux_ready_for_input_without_tui_pane(&session_for_probe, &provider_for_probe);
        let current_provider_pid =
            provider_cli_pid_in_tmux(&session_for_probe, &provider_for_probe, tracked_child_pid);
        (
            session_alive,
            ready_for_input,
            current_provider_pid,
            pane_pid,
        )
    })
    .await;

    let (session_alive, ready_for_input, current_provider_pid, pane_pid) = match probe {
        Ok(values) => values,
        Err(error) => {
            tracing::warn!(
                "provider hard-stop probe join error: provider={} session={} reason={} error={}",
                provider.as_str(),
                tmux_session_name,
                reason,
                error
            );
            (false, false, None, None)
        }
    };

    // #3029(A): the initial interrupt could not find a SIGINT target for an
    // active SIGINT-only (claude) turn, so no signal was delivered. The
    // post-grace re-probe runs against current `ps` state and may now resolve
    // the provider PID (the child became visible / `ps` recovered). Deliver
    // the SIGINT we previously missed — but only to a live provider PID that
    // is NOT the pane foreground, so we never SIGINT the wrapper/pane and tear
    // down a reusable session (PreserveSession intent stays intact; this is a
    // contained, reach-guaranteed escalation, not the #3018 mapping rework).
    if interrupt_outcome.sigint_target_missing && session_alive && !ready_for_input {
        match current_provider_pid {
            Some(pid) if Some(pid) != pane_pid => {
                if let Err(error) = send_sigint(pid) {
                    tracing::warn!(
                        "provider hard-stop SIGINT re-delivery failed: provider={} session={} pid={} reason={} error={}",
                        provider.as_str(),
                        tmux_session_name,
                        pid,
                        reason,
                        error
                    );
                } else {
                    tracing::info!(
                        "provider hard-stop SIGINT re-delivered after missed interrupt target: provider={} session={} pid={} reason={}",
                        provider.as_str(),
                        tmux_session_name,
                        pid,
                        reason
                    );
                }
            }
            _ => {
                tracing::error!(
                    "provider hard-stop could not escalate missed SIGINT: provider={} session={} reason={} \
                     detail=no_live_non_pane_provider_pid (interrupt did not reach the turn)",
                    provider.as_str(),
                    tmux_session_name,
                    reason
                );
            }
        }
    }

    let Some(pid) = hard_stop_pid_for_unresponsive_provider(
        provider,
        cleanup_policy,
        session_alive,
        ready_for_input,
        current_provider_pid,
        effective_fallback_sigint_pid,
        pane_pid,
    ) else {
        return;
    };

    tracing::warn!(
        "provider turn did not stop after interrupt; killing provider pid: provider={} session={} pid={} reason={}",
        provider.as_str(),
        tmux_session_name,
        pid,
        reason
    );
    crate::services::process::kill_pid_tree(pid);
}

fn hard_stop_pid_for_unresponsive_provider(
    provider: &ProviderKind,
    cleanup_policy: TmuxCleanupPolicy,
    session_alive: bool,
    ready_for_input: bool,
    current_provider_pid: Option<u32>,
    previous_provider_pid: Option<u32>,
    pane_pid: Option<u32>,
) -> Option<u32> {
    if cleanup_policy.should_cleanup_tmux() || !session_alive || ready_for_input {
        return None;
    }

    // #2965: PreserveSession means "do not tear down the reusable TUI".
    // Claude's CLI runs below the wrapper, so the candidate PID can be a
    // child rather than the pane foreground. Killing that child can still
    // make the wrapper exit and collapse the tmux session. Force=true keeps
    // the explicit cleanup path; preserve paths stop at cooperative SIGINT.
    if matches!(provider, ProviderKind::Claude) {
        return None;
    }

    let candidate = current_provider_pid.or(previous_provider_pid)?;

    // TUI mode regression guard: when the provider CLI is the tmux pane
    // foreground itself, hard-killing it tears down the pane — same blast
    // radius as `CleanupSession`, which `PreserveSession*` policies forbid.
    // If the provider CLI is still the pane foreground, killing it would
    // tear down a reusable TUI session. Skip the kill; either readiness
    // was missed by the structured/pane fallback probe or the next intake/recovery pass can
    // reconcile the preserved session.
    if Some(candidate) == pane_pid {
        return None;
    }

    Some(candidate)
}

pub fn cancel_active_token(
    token: &Arc<CancelToken>,
    cleanup_policy: TmuxCleanupPolicy,
    reason: &str,
) -> bool {
    cancel_active_token_on(None, token, cleanup_policy, reason).termination_confirmed()
}

/// With a stop's `target`, another host keeps its session and the executor refuses a
/// destructive cleanup once the token's binding no longer names that target.
fn cancel_active_token_on(
    target: Option<&StopTarget>,
    token: &Arc<CancelToken>,
    cleanup_policy: TmuxCleanupPolicy,
    reason: &str,
) -> CleanupOutcome {
    let cleanup_policy = target.map_or(cleanup_policy, |target| {
        target.effective_policy(cleanup_policy)
    });
    token.set_restart_mode(cleanup_policy.preserves_inflight());
    let child_pid = token.child_pid_value();
    let has_tmux_session = target.map_or_else(
        || token.tmux_session_name().is_some(),
        |target| !matches!(target, StopTarget::Process),
    );
    if !has_tmux_session
        && cleanup_policy.should_cleanup_tmux()
        && let Some(pid) = child_pid
    {
        crate::services::session_backend::mark_process_sessions_stopped_by_pid(pid);
    }

    let (intent, termination_reason) = match cleanup_policy {
        TmuxCleanupPolicy::CleanupSession {
            termination_reason_code,
        } => (TmuxCleanupIntent::CleanupSession, termination_reason_code),
        TmuxCleanupPolicy::PreserveSession
        | TmuxCleanupPolicy::PreserveSessionAndInflight { .. } => {
            (TmuxCleanupIntent::PreserveSession, None)
        }
    };
    let request = CleanupRequest {
        cancel_source: reason.to_string(),
        intent,
        termination_reason,
        hard_stop_target: None,
    };
    match target {
        Some(target) => token.request_cleanup_expecting(request, target.expected_binding()),
        None => token.request_cleanup(request),
    }
}

#[cfg(unix)]
pub fn tmux_runtime_paths(tmux_session_name: &str) -> (String, String) {
    use crate::services::tmux_common::session_temp_path;
    (
        session_temp_path(tmux_session_name, "jsonl"),
        session_temp_path(tmux_session_name, "input"),
    )
}

#[cfg(not(unix))]
pub fn tmux_runtime_paths(tmux_session_name: &str) -> (String, String) {
    let tmp = std::env::temp_dir();
    (
        tmp.join(format!("agentdesk-{}.jsonl", tmux_session_name))
            .display()
            .to_string(),
        tmp.join(format!("agentdesk-{}.input", tmux_session_name))
            .display()
            .to_string(),
    )
}

pub fn stale_inflight_message(saved_response: &str) -> String {
    let cleaned = restart_saved_response_for_discord(saved_response);
    let cleaned = cleaned.trim();
    if cleaned.is_empty() {
        "⚠️ AgentDesk가 재시작되어 진행 중이던 응답을 이어붙이지 못했습니다.".to_string()
    } else {
        let formatted = format_for_discord(cleaned);
        format!("{formatted}\n\n[Interrupted by restart]")
    }
}

pub(in crate::services::discord) fn handoff_interrupted_message(
    restart_mode: InflightRestartMode,
    saved_response: &str,
) -> String {
    let cleaned = restart_saved_response_for_discord(saved_response);
    let cleaned = cleaned.trim();
    match restart_mode {
        InflightRestartMode::DrainRestart => {
            if cleaned.is_empty() {
                "⚠️ dcserver 재시작 중이던 turn을 다시 붙이지 못했습니다. 다음 메시지부터 새 turn으로 이어갑니다.".to_string()
            } else {
                let formatted = format_for_discord(cleaned);
                format!("{formatted}\n\n[Restart handoff incomplete]")
            }
        }
        InflightRestartMode::HotSwapHandoff => {
            if cleaned.is_empty() {
                "⚠️ 런타임 handoff 중 세션 재연결이 완료되지 않았습니다. 다음 메시지부터 새 turn으로 이어갑니다.".to_string()
            } else {
                let formatted = format_for_discord(cleaned);
                format!("{formatted}\n\n[Runtime handoff incomplete]")
            }
        }
    }
}

fn restart_saved_response_for_discord(saved_response: &str) -> String {
    crate::services::discord::response_sanitizer::sanitize_hidden_context_and_strip_chrome(
        saved_response.trim(),
    )
}

pub(super) fn is_dcserver_restart_command(name: &str, input: &str) -> bool {
    let tool = name.trim();
    let tool = tool.strip_prefix("functions.").unwrap_or(tool);
    if !formatting::is_command_tool_name(tool) && !tool.eq_ignore_ascii_case("run_shell_command") {
        return false;
    }
    let parsed = crate::domain::tool_summary::tool_input_value(input);
    let shell = match parsed.get("command").or_else(|| parsed.get("cmd")) {
        Some(v) => v.as_str(),
        None => parsed.as_str().or(parsed.is_null().then_some(input)),
    };
    let l = shell.unwrap_or(input).to_ascii_lowercase();
    (l.contains(concat!("restart", "-dcserver"))
        || l.contains("restart_agentdesk.sh")
        || (l.contains("agentdesk-discord-smoke.sh") && l.contains("--deploy-live"))
        || (l.contains("launchctl")
            && l.contains("com.agentdesk.dcserver")
            && (l.contains("kickstart") || l.contains("bootstrap") || l.contains("bootout"))))
        && !shell.is_some_and(|s| is_read_only_shell(s).unwrap_or(false))
}

// Allowlisted read-only commands only; any ambiguity falls back to restart=true.
fn is_read_only_shell(shell: &str) -> Option<bool> {
    use regex::Regex;
    static RE: std::sync::LazyLock<Option<(Regex, Regex)>> = std::sync::LazyLock::new(|| {
        Some((
            Regex::new(r#"(?:[\x20\t]|\\\n)+|(?<sep>\|\||&&|;|\||\n)|(?<redir>2>/dev/null)|(?<word>(?:'[^'\x00]*'|"(?:\\[^`$\x00]|[^"\\`$\x00])*"|\\[^\r\x00]|[^\s'";|&<>(){}`$#\r\x00\\])(?:'[^'\x00]*'|"(?:\\[^`$\x00]|[^"\\`$\x00])*"|\\[^\r\x00]|[^\s'";|&<>(){}`$\r\x00\\])*)"#).ok()?,
            Regex::new(r"\A(?:[\x20\t;\n]*(?:(?:\$|[+~]?[0-9]+|/(?:\\[^\n]|[^/\\\[\n])*/[IM]*)(?:[\x20\t]*,[\x20\t]*(?:\$|[+~]?[0-9]+|/(?:\\[^\n]|[^/\\\[\n])*/[IM]*))?[\x20\t]*!?)?[\x20\t]*(?:[pP=ldDnN]|[qQ][0-9]*)[\x20\t]*(?:[;\n]+|\z))+\z").ok()?,
        ))
    });
    let (tok, sed) = RE.as_ref()?;
    let (mut pos, mut expect_cmd, mut cur) = (0usize, true, Vec::new());
    let bad_end = |p: usize| shell[p..].starts_with(|c| !" \t\n;|&".contains(c));
    for m in tok.captures_iter(shell) {
        let all = m.get(0).filter(|a| a.start() == pos)?;
        pos = all.end();
        match (m.name("sep"), m.name("redir"), m.name("word")) {
            (Some(s), _, _) if s.as_str() == "\n" && cur.is_empty() => {}
            (Some(s), _, _) => {
                (!cur.is_empty() && is_read_only_cmd(&cur, sed)).then_some(())?;
                cur.clear();
                expect_cmd = matches!(s.as_str(), "|" | "||" | "&&");
            }
            (_, Some(_), _) if cur.is_empty() || bad_end(pos) => return None,
            (_, _, Some(w)) => {
                cur.push(w.as_str());
                expect_cmd = false;
            }
            _ => {}
        }
    }
    Some(pos == shell.len() && !expect_cmd && (cur.is_empty() || is_read_only_cmd(&cur, sed)))
}

fn literal_shell_word(raw: &str) -> Option<String> {
    let (mut out, mut quote, mut chars) = (String::new(), None, raw.chars());
    while let Some(c) = chars.next() {
        match (quote, c) {
            (None, '\'' | '"') => quote = Some(c),
            (Some(open), c) if c == open => quote = None,
            (None, '\\') => out.extend(chars.next().filter(|&n| n != '\n')),
            (Some('"'), '\\') => match chars.next() {
                Some(n @ ('"' | '\\')) => out.push(n),
                Some(n) if n != '\n' => out.extend(['\\', n]),
                _ => {}
            },
            (None, '*' | '?' | '[' | '$' | '`' | '{') => return None,
            // Bash can expand tildes at word starts and in assignment values.
            (None, '~') if out.is_empty() || out.ends_with(['=', ':']) => return None,
            _ => out.push(c),
        }
    }
    Some(out)
}

fn is_read_only_printf(raw: &[&str]) -> bool {
    let mut args = raw.iter().copied().map(literal_shell_word);
    // Expansion can introduce an option or a variable-writing format.
    let Some(mut format) = args.next().flatten() else {
        return false;
    };
    // Only a leading -- is safe to skip. In particular, -v writes a variable.
    if format == "--" {
        let Some(after_options) = args.next().flatten() else {
            return false;
        };
        format = after_options;
    } else if format != "-" && format.starts_with('-') {
        return false;
    }
    // Bash's %n conversion writes to a shell variable.
    let writes_variable = |conversion: &str| {
        conversion
            .trim_start_matches(|c: char| c.is_ascii_digit() || "#'-+ .*hjlLtz".contains(c))
            .starts_with('n')
    };

    let mut format = format.as_str();
    while let Some((_, conversion)) = format.split_once('%') {
        if let Some(rest) = conversion.strip_prefix('%') {
            format = rest;
            continue;
        }
        if writes_variable(conversion) {
            return false;
        }
        format = conversion;
    }
    true
}

fn is_read_only_cmd(words: &[&str], sed_re: &regex::Regex) -> bool {
    let (cmd, raw) = (words[0], &words[1..]);
    if ["grep", "echo", "cat", "head", "tail", "wc", "cut", "jq"].contains(&cmd) {
        return true;
    }
    if cmd == "printf" {
        return is_read_only_printf(raw);
    }
    // Expansion can introduce options after operands or change an option value.
    // A preceding option can consume `--` as its value.
    let Some(args) = raw
        .iter()
        .copied()
        .map(literal_shell_word)
        .collect::<Option<Vec<_>>>()
    else {
        return false;
    };
    let short = |t: &str, ok: &str| {
        t.len() > 1 && t.starts_with('-') && t[1..].chars().all(|c| ok.contains(c))
    };
    match cmd {
        "rg" => args
            .iter()
            .all(|t| !t.starts_with("--pre") && !t.starts_with("--hostname-bin")),
        "sort" => args.iter().all(|t| match t.strip_prefix("--") {
            Some(l) => matches!(
                l,
                "" | "unique" | "reverse" | "numeric-sort" | "ignore-case"
            ),
            None => !t.strip_prefix('-').is_some_and(|s| s.contains('o')),
        }),
        "uniq" => {
            args.iter()
                .filter(|t| *t == "-" || !t.starts_with('-'))
                .count()
                <= 1
                && args
                    .iter()
                    .all(|t| !t.starts_with('-') || t == "-" || short(t, "cdDiuz"))
        }
        "sed" => {
            let (mut has_n, mut exprs, mut it) = (false, Vec::new(), args.iter());
            while let Some(t) = it.next() {
                if t == "--" {
                    if exprs.is_empty() {
                        exprs.extend(it.next().map(String::as_str));
                    }
                    break;
                } else if t == "-e" {
                    exprs.push(it.next().map_or("", String::as_str));
                } else if t.len() > 1 && t.starts_with('-') {
                    if !short(t, "nEruz") {
                        return false;
                    }
                    has_n |= t.contains('n');
                } else if exprs.is_empty() {
                    exprs.push(t);
                }
            }
            has_n && !exprs.is_empty() && exprs.into_iter().all(|e| sed_re.is_match(e))
        }
        _ => false,
    }
}

/// Serializes tests that read the process-wide SIGINT record.
#[cfg(any(test, feature = "test-support"))]
pub static SIGINT_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(test)]
#[path = "tmux_runtime_tests.rs"]
pub(in crate::services::discord) mod tests;
