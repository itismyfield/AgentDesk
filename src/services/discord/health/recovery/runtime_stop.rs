//! Judged runtime turn stopping and provider interruption policy.

use super::*;

use crate::services::discord::mailbox_probe::wait_for_turn_end;

#[cfg(all(test, unix))]
mod agy_acp_stop_tests;
#[cfg(all(test, unix))]
mod wake_tests;

fn runtime_stop_wait_timeout() -> std::time::Duration {
    std::time::Duration::from_secs(3)
}

fn clear_persistent_inflight_for_stop(
    provider: &ProviderKind,
    channel_id: ChannelId,
    was_present_at_stop_start: bool,
) -> bool {
    let removed_now = discord::clear_inflight_state(provider, channel_id.get());
    let disappeared_during_stop = was_present_at_stop_start
        && !discord::inflight::inflight_state_file_exists(provider, channel_id.get());
    removed_now || disappeared_during_stop
}

/// A turn stop on `shared`'s channel, carried out on `stop`, the turn judged before any write;
/// its fallback finishes that turn only. `approved` is the force-kill verdict's session.
pub(super) async fn stop_judged_channel_runtime(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel_id: ChannelId,
    stop: discord::turn_stop::ChannelJudgement,
    reason: &str,
    cleanup_policy: crate::domain::tmux_cleanup::TmuxCleanupPolicy,
    _approved: Option<Option<&str>>,
) -> RuntimeTurnStopResult {
    // A turn that could not be read is kept as a refused host's is.
    let Ok(stop) = stop else {
        return host_guard_preserved(shared, channel_id).await;
    };
    let (shared, provider) = (shared.clone(), provider.clone());
    let cleanup_requested = cleanup_policy.should_cleanup_tmux();
    let legacy = !crate::services::tui_o::cutover::owns_output(channel_id.get());
    let should_clear_persistent_inflight = legacy && cleanup_policy.should_clear_inflight();
    let persistent_inflight_was_present = should_clear_persistent_inflight
        && discord::inflight::inflight_state_file_exists(&provider, channel_id.get());
    let mut judged_termination = false;

    if let Some(stop) = stop.as_ref() {
        if stop.refused() {
            return host_guard_preserved(&shared, channel_id).await;
        }
        if cleanup_requested {
            stop.intend_termination(cleanup_policy);
        }
        let result = stop.cancel().await;
        if result.token.is_none() {
            return host_guard_preserved(&shared, channel_id).await;
        }
        #[cfg(all(test, unix))]
        agy_acp_stop_tests::after_cancel(channel_id).await;
        // The cancel just published ends the judged execution; its receipt commits before this
        // stop's kill, so the pane death that kill causes cannot settle it as failed.
        let judged = Some(stop.token().as_ref());
        discord::receipt_settle::stopped(&shared, &provider, channel_id, cleanup_policy, judged)
            .await;
        let outcome = if !result.already_stopping || cleanup_requested {
            stop.stop(cleanup_policy, reason).await
        } else {
            stop.unstopped()
        };
        let termination_recorded = outcome.termination_recorded;
        judged_termination = termination_recorded;
        if wait_for_turn_end(&shared, channel_id, runtime_stop_wait_timeout()).await {
            let snapshot = shared.mailbox(channel_id).snapshot().await;
            discord::receipt_settle::stopped(&shared, &provider, channel_id, cleanup_policy, None)
                .await;
            return RuntimeTurnStopResult {
                lifecycle_path: "canonical",
                had_active_turn: true,
                queue_depth: snapshot.queue_depth(),
                inflight: match outcome.may_clear_inflight() {
                    false => InflightDisposition::PreservedByHostGuard,
                    true => InflightDisposition::cleared_if(
                        should_clear_persistent_inflight
                            && clear_persistent_inflight_for_stop(
                                &provider,
                                channel_id,
                                persistent_inflight_was_present,
                            ),
                    ),
                },
                termination_recorded,
                // The turn ended on its own: the mailbox anchor is gone by the
                // canonical exit, which is the only path that never needed a
                // zombie release in the first place.
                mailbox_foreground_free: snapshot.cancel_token.is_none(),
            };
        }
        // Only a legacy stop's turn is finished and cleared by the fallback.
        if !outcome.may_clear_inflight() {
            return host_guard_preserved(&shared, channel_id).await;
        }
    }

    let owned_role_override =
        discord::turn_finalizer::cleanup::snapshot_role_override(&shared, channel_id);
    let judged = (stop.as_ref(), judged_termination);
    let finish = stop_judgement::finish_judged_turn(&shared, &provider, channel_id, judged);
    let finish = match finish.await {
        Ok(finish) => finish,
        Err(kept) => return kept,
    };
    let termination_recorded =
        if let (Some(_), Some(stop)) = (finish.removed_token.as_ref(), stop.as_ref()) {
            stop.stop(cleanup_policy, reason).await.termination_recorded
        } else {
            false
        };
    // An owned queue is resumed only by this stop's notice below, never before its cleanup.
    let owned = discord::queue_io::input_owner::closed::owned(&shared, channel_id).await;
    apply_runtime_hard_stop_cleanup(
        &shared,
        &provider,
        channel_id,
        &finish,
        owned_role_override,
        "runtime_stop_fallback",
        !owned,
    )
    .await;
    let queue_depth = shared.mailbox(channel_id).snapshot().await.queue_depth();
    discord::mailbox_clear_recovery_marker(&shared, channel_id).await;
    discord::receipt_settle::stopped(&shared, &provider, channel_id, cleanup_policy, None).await;
    let persistent_inflight_cleared = should_clear_persistent_inflight
        && clear_persistent_inflight_for_stop(
            &provider,
            channel_id,
            persistent_inflight_was_present,
        );

    // #5176 — the runtime fallback is exactly where the zombie survived. It
    // stamps the turn `cancelled` and returns, and when no turn-bridge loop
    // exists to run the canonical exit the mailbox keeps its foreground anchor,
    // so the channel stays permanently locked while the response reports a
    // successful cancel. Ask the single release authority whether the anchor may
    // go, and report what actually happened rather than what was attempted.
    let release = discord::zombie_foreground_release::release_zombie_foreground_turn(
        &shared,
        &provider,
        channel_id,
        "runtime_stop_fallback",
    )
    .await;
    // Its cleanup done, the stop resumes what its token or row held back, once; a turn the zombie
    // release finished was announced by that release.
    if (finish.removed_token.is_some() || persistent_inflight_cleared) && !release.released {
        let notice = discord::queue_io::input_owner::closed::closed;
        notice(&shared, &provider, channel_id, "runtime_stop_fallback");
    }
    let after = shared.mailbox(channel_id).snapshot().await;
    let mailbox_foreground_free = after.cancel_token.is_none();
    // A release is measured after it, by the same waiting depth as every other stop path.
    let queue_depth = if release.released {
        after.queue_depth()
    } else {
        queue_depth
    };

    RuntimeTurnStopResult {
        lifecycle_path: "runtime-fallback",
        had_active_turn: finish.removed_token.is_some() || release.released,
        queue_depth,
        inflight: InflightDisposition::cleared_if(persistent_inflight_cleared),
        termination_recorded,
        mailbox_foreground_free,
    }
}

pub async fn force_kill_provider_channel_runtime(
    registry: &HealthRegistry,
    provider_name: &str,
    channel_id: ChannelId,
    reason: &str,
    termination_reason_code: &'static str,
) -> Option<RuntimeTurnStopResult> {
    stop_provider_channel_runtime_with_policy(
        registry,
        provider_name,
        channel_id,
        reason,
        crate::domain::tmux_cleanup::TmuxCleanupPolicy::CleanupSession {
            termination_reason_code: Some(termination_reason_code),
        },
    )
    .await
}
