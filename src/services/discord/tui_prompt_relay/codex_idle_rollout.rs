use super::super::{inflight, task_supervisor};
use super::*;
use crate::services::session_host::with_tmux_source_authority;
/// Runs one discovery pass off the async runtime; a panicked or cancelled pass is only logged.
#[cfg(unix)]
pub(super) async fn codex_discovery_pass(pass: impl FnOnce() + Send + 'static) -> bool {
    if let Err(error) = tokio::task::spawn_blocking(pass).await {
        tracing::warn!(
            error = %error,
            "Codex TUI binding rehydrate task panicked or was cancelled"
        );
        return false;
    }
    true
}

/// The runtime the one Codex relay serves: the latest to start it, held weakly so a replaced
/// runtime is not kept alive by the relay.
#[cfg(unix)]
static CODEX_RELAY_TARGET: Mutex<std::sync::Weak<SharedData>> = Mutex::new(std::sync::Weak::new());

#[cfg(unix)]
fn codex_relay_target() -> Option<Arc<SharedData>> {
    let target = CODEX_RELAY_TARGET.lock();
    target
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .upgrade()
}

#[cfg(unix)]
pub(super) fn spawn_codex_idle_rollout_relay(shared: Arc<SharedData>) {
    // Retargeted before the started check, so a later runtime takes over the one running relay.
    *CODEX_RELAY_TARGET
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Arc::downgrade(&shared);
    drop(shared);
    if CODEX_IDLE_ROLLOUT_RELAY_STARTED.swap(true, Ordering::AcqRel) {
        return;
    }
    task_supervisor::spawn_observed(
        "codex_idle_rollout_relay",
        async move {
            let mut next_rehydrate = tokio::time::Instant::now();

            loop {
                let Some(shared) = codex_relay_target() else {
                    tokio::time::sleep(CODEX_IDLE_ROLLOUT_POLL_INTERVAL).await;
                    continue;
                };
                #[cfg(test)]
                RELAY_TICKS.fetch_add(1, Ordering::AcqRel);
                // A reservation that never settled still relays what it held.
                crate::services::tui_prompt_dedupe::drain_expired_handoffs();

                let candidates =
                    super::source_tick::codex_source_phase(&shared, &mut next_rehydrate).await;
                replay_and_recover_codex_sources(&shared, candidates).await;

                drop(shared);
                tokio::time::sleep(CODEX_IDLE_ROLLOUT_POLL_INTERVAL).await;
            }
        }
        .instrument(tracing::info_span!(
            "codex_idle_rollout_relay",
            provider = ProviderKind::Codex.as_str(),
            runtime_kind = RuntimeHandoffKind::CodexTui.as_str(),
        )),
    );
}

async fn replay_and_recover_codex_sources(
    shared: &Arc<SharedData>,
    candidates: Vec<super::source_tick::CodexResolvedSource>,
) {
    for super::source_tick::CodexResolvedSource {
        tmux_session_name,
        channel_id,
        binding,
        rollout_path,
        scan_legacy_inputs,
    } in candidates
    {
        let Ok(_recovery) =
            super::super::live_bridge::try_recovery(&ProviderKind::Codex, channel_id.get())
        else {
            continue;
        };
        if let Some(inflight) =
            inflight::load_inflight_state(&ProviderKind::Codex, channel_id.get())
        {
            if inflight.requires_pinned_terminal_recovery()
                && let (Some(http), Some(source)) = (
                    shared.serenity_http_or_token_fallback(),
                    inflight.output_path.as_deref(),
                )
                && super::super::recovery_engine::recover_idle_partial_response(
                    &http,
                    shared,
                    &inflight,
                    Path::new(source),
                )
                .await
            {
                continue;
            }
            if !inflight::ownerless_external_input_inflight_is_stale(&inflight) {
                continue;
            }
            tracing::debug!(
                channel_id = channel_id.get(),
                tmux_session_name = %tmux_session_name,
                user_msg_id = inflight.user_msg_id,
                updated_at = %inflight.updated_at,
                "codex idle rollout relay ignored stale ownerless TUI-direct inflight blocker"
            );
        }

        crate::services::tui_prompt_dedupe::codex_replay_restored_handoff_inputs(
            &tmux_session_name,
            &rollout_path,
        );
        if !scan_legacy_inputs {
            continue;
        }
        let original_snapshot = with_tmux_source_authority(&tmux_session_name, |authority| {
            if !crate::services::tui_prompt_dedupe::codex_verified_requires_proof_under_source_authority(authority) {
                    return Ok(None);
                }
            crate::services::tui_prompt_dedupe::codex_verified::VerifiedSourceSnapshot::capture(
                authority,
            )
            .map(Some)
        });
        let scan = match super::idle_transcript_scan::scan_codex_records(
            match std::fs::File::open(&rollout_path) {
                Ok(file) => file,
                Err(_) => continue,
            },
            binding.last_offset,
            None,
            true,
            crate::services::tui_prompt_dedupe::codex_restore_observed_end(&tmux_session_name)
                .unwrap_or(binding.last_offset),
        ) {
            Ok(scan) => scan,
            Err(error) => {
                tracing::debug!(
                    tmux_session_name = %tmux_session_name,
                    rollout_path = %rollout_path.display(),
                    error = %error,
                    "codex idle rollout relay scan skipped"
                );
                continue;
            }
        };

        let (scan, stats) = scan;
        match scan {
            CodexIdleRolloutScan::NoPrompt { offset } => {
                if offset != binding.last_offset {
                    let advanced =
                        crate::services::codex_tui::session::advance_codex_tui_checkpoint(
                            &tmux_session_name,
                            &rollout_path,
                            Some(binding.last_offset),
                            offset,
                        );
                    if let crate::services::codex_tui::session::checkpoint::Advance::Advanced {
                        start,
                        end,
                        ..
                    } = advanced
                    {
                        let kind = super::rehydration::codex_marker::span_delivery_kind(
                            channel_id.get(),
                            &rollout_path,
                            (start, end),
                        );
                        crate::services::tui_prompt_dedupe::record_codex_unknown_span(
                            &tmux_session_name,
                            start,
                            end,
                            stats,
                            kind,
                        );
                    }
                }
            }
            CodexIdleRolloutScan::Prompt {
                prompt,
                line_end_offset,
                entry_id,
                evidence,
            } => {
                let prompt_start = crate::services::codex_tui::session::checkpoint::at(
                    &rollout_path,
                    line_end_offset.saturating_sub(1),
                )
                .unwrap_or(line_end_offset);
                if prompt_start > binding.last_offset {
                    let advanced =
                        crate::services::codex_tui::session::advance_codex_tui_checkpoint(
                            &tmux_session_name,
                            &rollout_path,
                            Some(binding.last_offset),
                            prompt_start,
                        );
                    if let crate::services::codex_tui::session::checkpoint::Advance::Advanced {
                        start,
                        end,
                        ..
                    } = advanced
                    {
                        let kind = super::rehydration::codex_marker::span_delivery_kind(
                            channel_id.get(),
                            &rollout_path,
                            (start, end),
                        );
                        crate::services::tui_prompt_dedupe::record_codex_unknown_span(
                            &tmux_session_name,
                            start,
                            end,
                            stats,
                            kind,
                        );
                    }
                }
                let observed_at = chrono::Utc::now();
                let own_turn = evidence.turn_id.clone().or_else(|| {
                    super::idle_transcript_scan::codex_native_turn_at(
                        &rollout_path,
                        line_end_offset,
                    )
                });
                let pin = match original_snapshot.as_ref() {
                    Ok(Some(snapshot))
                        if snapshot.execution().source.path == rollout_path
                            && with_tmux_source_authority(&tmux_session_name, |authority| {
                                snapshot.recheck(authority)
                            })
                            .is_ok() =>
                    {
                        crate::services::tui_prompt_dedupe::hosted_source::capture_scanned(
                            "codex",
                            &tmux_session_name,
                            channel_id.get(),
                            &rollout_path,
                            Some(snapshot.context()),
                            evidence.create_time,
                        )
                    }
                    Ok(None) => crate::services::tui_prompt_dedupe::hosted_source::capture(
                        "codex",
                        &tmux_session_name,
                        channel_id.get(),
                        &rollout_path,
                        None,
                    ),
                    _ => None,
                };
                let observation =
                    crate::services::tui_prompt_dedupe::hosted_source::observe_codex_record_at(
                        &tmux_session_name,
                        (&rollout_path, prompt_start, &evidence),
                        (&prompt, entry_id.as_deref(), own_turn.as_deref()),
                        observed_at,
                        pin,
                    );
                tracing::info!(
                    tmux_session_name = %tmux_session_name,
                    channel_id = channel_id.get(),
                    observation = ?observation,
                    entry_id = entry_id.as_deref().unwrap_or(""),
                    "codex idle rollout relay observed prompt"
                );
                // This is the reader's prompt boundary. Delivery evidence comes from the
                // owning writer or the separate inflight recovery paths.
                crate::services::codex_tui::session::advance_codex_tui_runtime_binding_and_marker_offset(
                    &tmux_session_name,
                    &rollout_path,
                    line_end_offset,
                );
            }
        }
    }
}

/// Test hook: per tmux session, how often a poll reached each checkpoint.
#[cfg(test)]
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum PollNote {
    Visit,
}
#[cfg(test)]
pub(super) static POLL_NOTES: Mutex<std::collections::BTreeMap<(String, PollNote), usize>> =
    Mutex::new(std::collections::BTreeMap::new());
#[cfg(test)]
pub(super) fn note_poll(tmux_session_name: &str, note: PollNote) {
    *POLL_NOTES
        .lock()
        .unwrap()
        .entry((tmux_session_name.to_string(), note))
        .or_default() += 1;
}

#[cfg(test)]
pub(super) static RELAY_TICKS: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);
