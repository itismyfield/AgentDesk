//! Shared queue dispatch for Gateway and REST runtimes.
use super::super::*;
use crate::services::cluster::intake_turn::IntakeExecution;
use crate::services::discord::queue_io::transport::IntakeDeps;
use crate::services::discord::shared_state::{PortFuture, QueuedAdmission, QueuedRun};

#[cfg(any(test, feature = "test-support"))]
#[path = "cancel_backstop_race_support_tests.rs"]
pub mod cancel_backstop_test_support;

#[cfg(any(test, feature = "test-support"))]
#[path = "owner_race_hook_test_support.rs"]
mod owner_race_hook_test_support;
#[cfg(any(test, feature = "test-support"))]
pub use owner_race_hook_test_support::{
    before_take, install_owner_race_pause, owner_race_kick_attempts, owner_race_pause,
    pause_before_take,
};

/// The authority one kickoff runs with: the idle start, or only the busy-TUI paste of the first
/// ready input, named by the automatic entry point that asked for it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::services::discord) enum KickoffLane {
    Idle,
    QueuedOnly(&'static str),
}

pub async fn kickoff_idle_queue_channel(
    deps: &IntakeDeps<'_>,
    provider: &ProviderKind,
    channel_id: ChannelId,
) -> IdleQueueKickoffChannelOutcome {
    kickoff_queue_channel(deps, provider, channel_id, KickoffLane::Idle).await
}

pub(in crate::services::discord) async fn kickoff_queue_channel(
    deps: &IntakeDeps<'_>,
    provider: &ProviderKind,
    channel_id: ChannelId,
    lane: KickoffLane,
) -> IdleQueueKickoffChannelOutcome {
    // Boxed so the futures of callers that await a kickoff stay small.
    Box::pin(kickoff_queue_channel_inner(
        deps, provider, channel_id, lane,
    ))
    .await
}

pub async fn leave_queue_idle(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel_id: ChannelId,
    snapshot: &ChannelMailboxSnapshot,
) {
    if queue_dispatch::only_parked_inputs(shared, provider, channel_id, snapshot) {
        tracing::info!(
            channel_id = channel_id.get(),
            provider = provider.as_str(),
            queue_depth = snapshot.intervention_queue.len(),
            "KICKOFF: queued inputs spent their retry budget; they stay queued and will not start automatically"
        );
        return;
    }
    if !idle_queue_snapshot_has_pending_or_marker_backlog(shared, provider, channel_id, snapshot) {
        tracing::debug!(
            channel_id = channel_id.get(),
            provider = provider.as_str(),
            "KICKOFF: stale channel selection had no queued backlog after fresh mailbox/TUI guard"
        );
        return;
    }

    let slow_backstop_armed = queue_io::arm_slow_idle_queue_backstop_if_queue_nonempty(
        shared,
        provider,
        channel_id,
        "fresh_mailbox_tui_guard_skip",
    )
    .await;
    let head = snapshot
        .intervention_queue
        .first()
        .map(|item| item.message_id);
    tracing::warn!(
        channel_id = channel_id.get(),
        provider = provider.as_str(),
        active_user_message_id = snapshot
            .active_user_message_id
            .map(|id| id.get())
            .unwrap_or(0),
        queue_depth = snapshot.intervention_queue.len(),
        head_message_id = head.map_or(0, |id| id.get()),
        head_created_at = %head.map(|id| id.created_at().to_string()).unwrap_or_default(),
        slow_backstop_armed,
        recovery_owner = if snapshot.cancel_token.as_ref().is_some_and(|token| {
            token.cancelled.load(std::sync::atomic::Ordering::Relaxed)
        }) {
            "idle_queue_backstop_cancelled_anchor"
        } else {
            "active_turn_completion"
        },
        "KICKOFF: queued turn preserved after fresh mailbox/TUI guard; recovery remains armed"
    );
}

async fn kickoff_queue_channel_inner(
    deps: &IntakeDeps<'_>,
    provider: &ProviderKind,
    channel_id: ChannelId,
    lane: KickoffLane,
) -> IdleQueueKickoffChannelOutcome {
    use crate::services::tui_o::cutover::intake_route;
    let shared = deps.shared;
    if shared.channel_restart_recovery_pending(channel_id)
        || crate::config::remote_agents::blocks_local(
            channel_id.get(),
            session_runtime::known_thread_parent(channel_id),
        )
    {
        return IdleQueueKickoffChannelOutcome::default();
    }
    // An owner's queue is driven by its owner after a completion, never dequeued here.
    #[cfg(unix)]
    if queue_io::input_owner::ingress::installed(&shared.mailbox(channel_id)).await == Ok(true) {
        (shared.router_ports.owner_wake)(shared, channel_id);
        return IdleQueueKickoffChannelOutcome::default();
    }
    // No owner drives this queue, so its Decision starts settle here, at each turn boundary.
    let pool = shared.pg_pool.as_ref();
    queue_io::decision_drain::queued::settle_started(pool, channel_id.get()).await;
    let settings_snapshot = shared.settings.read().await.clone();
    let thread_parent = match session_runtime::validate_queued_channel_routing(
        deps.http,
        provider,
        &settings_snapshot,
        channel_id,
    )
    .await
    {
        Ok(Ok(parent)) => parent,
        Ok(Err(reason)) => {
            tracing::info!(%channel_id, %reason, "queue routing policy held input");
            return IdleQueueKickoffChannelOutcome::default();
        }
        Err(error) => {
            tracing::warn!(%channel_id, %error, "queue route unavailable, preserving input");
            let snapshot = mailbox_snapshot(shared, channel_id).await;
            let input = match lane {
                KickoffLane::Idle => snapshot.pending_user_dispatch.or_else(|| {
                    snapshot
                        .intervention_queue
                        .first()
                        .map(|item| item.message_id)
                }),
                KickoffLane::QueuedOnly(_) => {
                    use queue_io::auto_queue_eligibility::{QueuedReach, queued_reach};
                    match queued_reach(shared, provider, channel_id, &snapshot) {
                        QueuedReach::Ready(input) => Some(input),
                        QueuedReach::Wait | QueuedReach::NoCandidate => None,
                    }
                }
            };
            if let Some(input) = input {
                (shared.router_ports.watch_queued_parent)(
                    shared,
                    deps.http,
                    provider.clone(),
                    (channel_id, input),
                );
            }
            return IdleQueueKickoffChannelOutcome::default();
        }
    };

    let queued_gate = Some(
        shared.router_ports.queued_head_inject_covers as fn(ChannelId, Option<ChannelId>) -> bool,
    );
    let trigger = match lane {
        KickoffLane::Idle => "idle_kickoff",
        KickoffLane::QueuedOnly(reason) => reason,
    };
    let held = queue_io::queued_head_inject::try_busy(
        deps,
        provider,
        channel_id,
        Some(thread_parent),
        queued_gate,
        trigger,
    )
    .await;
    // The queued-only lane ends here whatever the paste answered: it never owns an idle start.
    if held
        || lane != KickoffLane::Idle
        || (intake_route::local_writer_starting(provider.as_str(), channel_id.get())
            && !intake_route::accepts_queued_input(provider.as_str(), channel_id.get()).await)
    {
        return IdleQueueKickoffChannelOutcome::default();
    }
    let fresh_snapshot = mailbox_snapshot(shared, channel_id).await;
    if !idle_queue_channel_has_kickable_backlog(shared, provider, channel_id, &fresh_snapshot).await
    {
        leave_queue_idle(shared, provider, channel_id, &fresh_snapshot).await;
        return IdleQueueKickoffChannelOutcome::default();
    }

    #[cfg(unix)]
    if queue_dispatch::canary_workspace::parked(shared, provider, channel_id).await {
        return IdleQueueKickoffChannelOutcome::default();
    }

    #[cfg(any(test, feature = "test-support"))]
    let _cancel_backstop_race = cancel_backstop_test_support::pause(channel_id).await;

    #[cfg(any(test, feature = "test-support"))]
    owner_race_pause(channel_id, "kickoff_before_take").await;

    let take_next = Box::pin(idle_queue_take_next_soft_if_ready(
        shared, provider, channel_id,
    ))
    .await;
    if let Some(error) = take_next.persistence_error.as_ref() {
        tracing::error!(
            provider = provider.as_str(),
            channel_id = channel_id.get(),
            error = %error,
            "KICKOFF: preserving queued turn after pending-queue persistence failure"
        );
        return IdleQueueKickoffChannelOutcome::default();
    }
    let Some((intervention, has_more, dispatch_lease)) = take_next.into_intervention() else {
        return IdleQueueKickoffChannelOutcome::default();
    };

    let owner_name = queued_owner_name(deps.http, intervention.author_id).await;

    let ts = chrono::Local::now().format("%H:%M:%S");
    tracing::info!(
        "  [{ts}] 🚀 KICKOFF: starting queued turn for channel {}",
        channel_id
    );

    let after_admission: PortFuture<'_, ()> = Box::pin(async {
        let source_message_generations = intervention.source_message_queued_generations();
        queue_marker::start_and_drain_kickoff_markers(
            shared,
            deps.http,
            channel_id,
            intervention.message_id,
            &source_message_generations,
        )
        .await;

        let drained_cards = gateway::drain_merged_queued_placeholders(
            shared,
            channel_id,
            intervention.message_id,
            &intervention.source_message_ids,
        )
        .await;
        for teardown in drained_cards {
            let _ = queued_card_gate::teardown_delete(deps.http, shared, teardown).await;
        }
    });
    let admission = QueuedAdmission {
        provider: provider.clone(),
        channel_id,
        intervention: &intervention,
        request_owner: intervention.author_id,
        request_owner_name: owner_name,
        defer_watcher_resume: has_more,
        wait_for_completion: false,
        backstop_reason: "intake_admission_pre_kickoff_defer",
        dispatch_lease: dispatch_lease.clone(),
    };
    let admit = shared.router_ports.admit_and_finish_queued;
    let dispatch_result = match admit(deps, admission, after_admission).await {
        QueuedRun::Finished(result) => result,
        QueuedRun::NotAdmitted => {
            drop(dispatch_lease);
            return IdleQueueKickoffChannelOutcome::default();
        }
        QueuedRun::RejectedRestore => {
            queue_dispatch::log_kickoff_rejected_restore(provider, channel_id);
            drop(dispatch_lease);
            return IdleQueueKickoffChannelOutcome::default();
        }
    };
    match dispatch_result {
        Err(e) => {
            let ts = chrono::Local::now().format("%H:%M:%S");
            tracing::info!(
                "  [{ts}]   ⚠ KICKOFF: failed to start turn for channel {}: {e}",
                channel_id
            );
            // A Decision start that failed after its journal is closed: it never runs again.
            if queue_io::decision_drain::queued::origin(&intervention).is_some() {
                let abandon = crate::services::discord::mailbox_abandon_pending_dispatch;
                let _ = abandon(shared, provider, channel_id, intervention.message_id).await;
                drop(dispatch_lease);
                return IdleQueueKickoffChannelOutcome { started: false };
            }
            let restored = mailbox_restore_dequeued_head(
                shared,
                provider,
                channel_id,
                intervention,
                dispatch_lease
                    .as_ref()
                    .expect("dequeued kickoff intervention must carry its lease")
                    .clone(),
            )
            .await;
            if !restored.enqueued {
                let reason = restored
                    .refusal_reason
                    .map(|r| r.as_str())
                    .unwrap_or("none");
                let persistence_error = restored.persistence_error.as_deref();
                if restore_rejection_is_benign(restored.refusal_reason, persistence_error) {
                    tracing::info!(
                        provider = provider.as_str(),
                        channel_id = channel_id.get(),
                        refusal_reason = reason,
                        persistence_error = "none",
                        "KICKOFF: dequeued-head restore rejected after dispatch failure — already pending or active elsewhere"
                    );
                } else {
                    tracing::error!(
                        provider = provider.as_str(),
                        channel_id = channel_id.get(),
                        refusal_reason = reason,
                        persistence_error = persistence_error.unwrap_or("none"),
                        "KICKOFF: dequeued-head restore rejected after dispatch failure"
                    );
                }
            }
            drop(dispatch_lease);
            IdleQueueKickoffChannelOutcome { started: false }
        }
        Ok(IntakeExecution::Deferred | IntakeExecution::ConsumedProtected) => {
            drop(dispatch_lease);
            IdleQueueKickoffChannelOutcome { started: false }
        }
        Ok(IntakeExecution::Executed) => {
            mailbox_abandon_unclaimed_dispatch_after_success(
                shared,
                provider,
                channel_id,
                intervention.message_id,
                dispatch_lease
                    .as_ref()
                    .expect("dequeued kickoff intervention must carry its lease")
                    .clone(),
            )
            .await;
            drop(dispatch_lease);
            IdleQueueKickoffChannelOutcome { started: true }
        }
    }
}

/// Kick off turns for channels that have queued interventions but no active
/// turn running. This bridges the gap where restored pending queues or
/// handoff injections sit idle because no turn-completion event triggers
/// the dequeue chain.
/// The name a queued turn runs under: its author's Discord name, or a stable stand-in.
pub async fn queued_owner_name(http: &serenity::Http, author: UserId) -> String {
    match author.get() {
        0 | 1 => "system".to_string(),
        id => adk_runtime::services::discord_http::admitted(author.to_user(http))
            .await
            .map_or_else(|_| format!("user-{id}"), |u| u.name),
    }
}

pub async fn kickoff_idle_queues(
    ctx: &serenity::Context,
    shared: &Arc<SharedData>,
    token: &str,
    provider: &ProviderKind,
) -> usize {
    kickoff_idle_queues_with_deps(
        &IntakeDeps {
            http: &ctx.http,
            cache: Some(&ctx.cache),
            ctx_for_chained_dispatch: Some(ctx),
            shared,
            token,
        },
        provider,
    )
    .await
}

pub async fn kickoff_idle_queues_with_deps(
    deps: &IntakeDeps<'_>,
    provider: &ProviderKind,
) -> usize {
    let shared = deps.shared;
    // Collect channels with queued items that are idle (no active turn). Dequeue only
    // after the routing guard passes so a rejected channel stays preserved on disk/in memory.
    // A busy channel whose first ready input may be pasted joins on the queued-only lane.
    let mailbox_snapshots = shared.mailboxes.snapshot_all().await;
    let mut channels_to_kick: Vec<(ChannelId, KickoffLane)> = Vec::new();
    for (channel_id, snapshot) in mailbox_snapshots {
        if idle_queue_channel_has_kickable_backlog(shared, provider, channel_id, &snapshot).await {
            channels_to_kick.push((channel_id, KickoffLane::Idle));
            continue;
        }
        use queue_io::auto_queue_eligibility::{QueuedReach, queued_reach};
        let reason = "full_reconcile_queued_head";
        if let QueuedReach::Ready(_) = queued_reach(shared, provider, channel_id, &snapshot) {
            channels_to_kick.push((channel_id, KickoffLane::QueuedOnly(reason)));
        }
    }

    if channels_to_kick.is_empty() {
        return 0;
    }

    let ts = chrono::Local::now().format("%H:%M:%S");
    tracing::info!(
        "  [{ts}] 🚀 KICKOFF: starting turns for {} idle channel(s) with queued messages",
        channels_to_kick.len()
    );

    let mut started_count = 0usize;
    for (channel_id, lane) in channels_to_kick {
        let outcome = kickoff_queue_channel(deps, provider, channel_id, lane).await;
        if outcome.started {
            started_count += 1;
        }
    }
    started_count
}

/// A restore refused only because the same source is already pending or active elsewhere
/// (a direct path won the race) is expected, not an error.
fn restore_rejection_is_benign(
    reason: Option<crate::services::turn_orchestrator::EnqueueRefusalReason>,
    persistence_error: Option<&str>,
) -> bool {
    use crate::services::turn_orchestrator::EnqueueRefusalReason as R;
    persistence_error.is_none() && matches!(reason, Some(R::SourceIdPendingOrActive))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::discord::make_shared_data_for_tests_with_storage;
    use crate::services::discord::turn_finalizer::test_support::with_isolated_runtime_root;
    use crate::services::turn_orchestrator::{Intervention, InterventionMode};
    use poise::serenity_prelude::{MessageId, UserId};

    #[tokio::test(flavor = "current_thread")]
    async fn kickoff_guard_skip_preserves_queue_and_arms_recovery() {
        with_isolated_runtime_root(|| async move {
            let shared = make_shared_data_for_tests_with_storage(None);
            let channel_id = ChannelId::new(5_068_050);
            let queued = MessageId::new(5_068_052);
            let started = mailbox_try_start_turn(
                &shared,
                channel_id,
                Arc::new(CancelToken::new()),
                UserId::new(7),
                MessageId::new(5_068_051),
            )
            .await;
            assert!(started);
            shared
                .mailbox(channel_id)
                .replace_queue(
                    vec![Intervention {
                        author_id: UserId::new(7),
                        author_is_bot: false,
                        message_id: queued,
                        queued_generation: runtime_store::load_generation(),
                        source_message_ids: vec![queued],
                        source_message_queued_generations: Vec::new(),
                        source_text_segments: Vec::new(),
                        text: "queued behind the active turn".to_string(),
                        mode: InterventionMode::Soft,
                        created_at: std::time::Instant::now(),
                        reply_context: None,
                        has_reply_boundary: false,
                        merge_consecutive: false,
                        pending_uploads: Vec::new(),
                    }],
                    queue_persistence_context(&shared, &ProviderKind::Claude, channel_id),
                )
                .await;

            let snapshot = mailbox_snapshot(&shared, channel_id).await;
            leave_queue_idle(&shared, &ProviderKind::Claude, channel_id, &snapshot).await;

            let after = mailbox_snapshot(&shared, channel_id).await;
            assert_eq!(
                after.intervention_queue.len(),
                1,
                "guard skip must not dequeue"
            );
            assert_eq!(after.intervention_queue[0].message_id, queued);
            assert!(
                shared
                    .restart
                    .deferred_hook_channels
                    .contains_key(&channel_id),
                "guard skip with preserved backlog must leave a retry owner"
            );
        })
        .await;
    }
}
