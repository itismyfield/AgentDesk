use crate::db::dispatched_sessions::termination::KillExecution;
use std::sync::Arc;

use poise::serenity_prelude::ChannelId;

use crate::domain::tmux_cleanup::TmuxCleanupPolicy;
use crate::services::discord::health::health_port::{
    FINISH_UNOBSERVED_PATH, PendingQueueView, TOKEN_SUPERSEDED_PATH, TurnStopJudgement,
    TurnStopPort,
};
use crate::services::provider::ProviderKind;
const DIRECT_FALLBACK_PATH: &str = "direct-fallback";
pub const HOST_GUARD_KEPT_PATH: &str = "host-guard-kept";

#[derive(Debug, Clone)]
pub struct TurnLifecycleTarget {
    pub provider: Option<ProviderKind>,
    pub channel_id: Option<ChannelId>,
    pub tmux_name: String,
}

#[derive(Debug, Clone)]
pub struct TurnLifecycleStopResult {
    pub lifecycle_path: &'static str,
    pub tmux_killed: bool,
    pub inflight_cleared: bool,
    pub queue_depth: Option<usize>,
    pub queue_preserved: Option<bool>,
    pub termination_recorded: bool,
    pub tmux_session_observed: Option<String>,
    pub queue_depth_before: Option<usize>,
    pub queue_depth_after: Option<usize>,
    pub queue_disk_present_before: Option<bool>,
    pub queue_disk_present_after: Option<bool>,
    pub mailbox_foreground_free: Option<bool>,
    pub queue_dropped_message_ids: Vec<u64>,
}

mod stop_result;

pub async fn stop_turn_preserving_queue_without_cancel_event<R: TurnStopPort>(
    health_registry: Option<&R>,
    target: &TurnLifecycleTarget,
    reason: &str,
) -> TurnLifecycleStopResult {
    stop_turn_with_policy(
        health_registry,
        target,
        None,
        reason,
        TmuxCleanupPolicy::PreserveSessionForQueue,
        false,
    )
    .await
}

#[derive(Clone, Copy)]
pub struct ForceKillRow<'a> {
    pub pool: &'a sqlx::PgPool,
    pub session_key: &'a str,
    pub stored_provider: Option<&'a str>,
}

pub(crate) async fn force_kill_turn_without_cancel_event<R: TurnStopPort>(
    health_registry: Option<&R>,
    target: &TurnLifecycleTarget,
    row: Option<ForceKillRow<'_>>,
    reason: &str,
    termination_reason_code: &'static str,
) -> TurnLifecycleStopResult {
    let verdict = force_kill_verdict(health_registry, target, row).await;
    let _lock = match (row, verdict.execution.as_ref()) {
        (Some(row), Some(execution)) => {
            let Some(lock) = execution.lock(row.pool, None).await else {
                return kept_by_host_guard(None);
            };
            Some(lock)
        }
        (Some(_), None) if !verdict.idle => return kept_by_host_guard(None),
        _ => None,
    };
    force_kill_on_verdict(
        health_registry,
        verdict,
        reason,
        termination_reason_code,
        false,
    )
    .await
}

#[must_use]
pub struct ForceKillVerdict<S> {
    execution: Option<KillExecution>,
    target: TurnLifecycleTarget,
    runtime: Option<Arc<S>>,
    idle: bool,
}

impl<S> ForceKillVerdict<S> {
    pub(crate) fn bind_execution(&mut self, execution: &KillExecution) -> bool {
        !self.kept() && self.execution.as_ref() == Some(execution)
    }

    pub fn kept(&self) -> bool {
        self.runtime.is_none()
    }
}

fn force_kill_channel_matches(
    channel: ChannelId,
    source_channel: Option<&String>,
    stored_channel: Option<&String>,
) -> bool {
    let names_channel = |id: &String| id.trim().parse() == Ok(channel.get());
    if let Some(stored) = stored_channel {
        names_channel(stored)
    } else {
        source_channel.is_some_and(names_channel)
    }
}

pub async fn force_kill_verdict<R: TurnStopPort>(
    registry: Option<&R>,
    target: &TurnLifecycleTarget,
    row: Option<ForceKillRow<'_>>,
) -> ForceKillVerdict<R::Shared> {
    let judged = async {
        let provider = target.provider.as_ref()?;
        let channel = target.channel_id?;
        let execution = if let Some(row) = row {
            let (source, selected) =
                crate::db::dispatched_sessions::termination::load_force_kill_session_hosted_pg(
                    row.pool,
                    row.session_key,
                )
                .await
                .ok()??;
            let [.., stored_channel] = &selected.identity;
            if selected.hosted.is_some()
                || !force_kill_channel_matches(channel, source.1.as_ref(), stored_channel.as_ref())
                || source
                    .2
                    .as_deref()
                    .and_then(ProviderKind::from_str)
                    .as_ref()
                    != Some(provider)
                || row.stored_provider.is_some_and(|s| s != provider.as_str())
            {
                return None;
            }
            Some(selected.execution)
        } else if target.tmux_name.is_empty() {
            None
        } else {
            return None;
        };
        let registry = registry?;
        if let Some(runtime) = registry.idle_runtime(provider, channel).await {
            return Some((Some(runtime), None, true));
        }
        if execution.as_ref().is_some_and(|row| !row.active()) {
            return None;
        }
        let runtime = registry
            .nameless_runtime_teardown(provider, channel, "turn_lifecycle_force_kill")
            .await?;
        Some((Some(runtime), execution, false))
    }
    .await
    .unwrap_or_default();
    ForceKillVerdict {
        target: target.clone(),
        runtime: judged.0,
        execution: judged.1,
        idle: judged.2,
    }
}

pub async fn force_kill_turn_with_verdict<R: TurnStopPort>(
    health_registry: Option<&R>,
    verdict: ForceKillVerdict<<R as TurnStopPort>::Shared>,
    reason: &str,
    termination_reason_code: &'static str,
) -> TurnLifecycleStopResult {
    force_kill_on_verdict(
        health_registry,
        verdict,
        reason,
        termination_reason_code,
        true,
    )
    .await
}

async fn force_kill_on_verdict<R: TurnStopPort>(
    health_registry: Option<&R>,
    verdict: ForceKillVerdict<<R as TurnStopPort>::Shared>,
    reason: &str,
    termination_reason_code: &'static str,
    emit_cancel_observability: bool,
) -> TurnLifecycleStopResult {
    let target = verdict.target.clone();
    let policy = TmuxCleanupPolicy::CleanupSession {
        termination_reason_code: Some(termination_reason_code),
    };
    let emit = emit_cancel_observability;
    stop_turn_with_policy(
        health_registry,
        &target,
        Some(verdict),
        reason,
        policy,
        emit,
    )
    .await
}

async fn stop_turn_with_policy<R: TurnStopPort>(
    health_registry: Option<&R>,
    target: &TurnLifecycleTarget,
    verdict: Option<ForceKillVerdict<<R as TurnStopPort>::Shared>>,
    reason: &str,
    cleanup_policy: TmuxCleanupPolicy,
    emit_cancel_observability: bool,
) -> TurnLifecycleStopResult {
    let keys = (health_registry, target.provider.as_ref(), target.channel_id);
    let idle = verdict.as_ref().is_some_and(|verdict| verdict.idle);
    let judges = idle || (verdict.is_none() && !cleanup_policy.should_cleanup_tmux());
    let judged = match (judges, keys) {
        (true, (Some(registry), Some(provider), Some(channel))) => {
            let judged = registry.judge_provider_channel_stop(provider.as_str(), channel);
            Some(judged.await)
        }
        _ => None,
    };
    if let Some(judged) = judged.as_ref().filter(|judged| judged.host_refused()) {
        let mut result = kept_by_host_guard(judged.session());
        if let Some(reason) = judged.unobserved_reason() {
            result.lifecycle_path = if reason == "actor_unreachable" {
                "actor-unreachable-kept"
            } else {
                "stop-unobserved-kept"
            };
        }
        return result;
    }
    if idle && !judged.as_ref().is_some_and(|judged| judged.idle()) {
        return kept_by_host_guard(None);
    }
    let tmux_session_observed = judged.as_ref().and_then(|judged| judged.session());
    let (approved, execution) = match verdict {
        Some(_) if idle => (None, None),
        Some(verdict) => {
            let Some(runtime) = verdict.runtime else {
                return kept_by_host_guard(None);
            };
            let (Some(_), Some(channel)) = (keys.1, keys.2) else {
                return kept_by_host_guard(None);
            };
            if !R::runtime_target_holds(&runtime, channel, None).await {
                return kept_by_host_guard(None);
            }
            (Some(runtime), verdict.execution)
        }
        None if cleanup_policy.should_cleanup_tmux() => return kept_by_host_guard(None),
        None => (None, None),
    };
    let pre_snapshot = pending_queue_pre_snapshot(health_registry, target).await;

    let mut lifecycle_path = DIRECT_FALLBACK_PATH;
    let mut queue_depth = None;
    let mut termination_recorded = false;
    let mut mailbox_foreground_free = None;
    let cleanup_tmux = cleanup_policy.should_cleanup_tmux();

    if let (Some(registry), Some(provider), Some(channel_id)) =
        (health_registry, target.provider.as_ref(), target.channel_id)
    {
        let runtime = if cleanup_tmux && !idle {
            let termination_reason_code = match cleanup_policy {
                TmuxCleanupPolicy::CleanupSession {
                    termination_reason_code,
                } => termination_reason_code.unwrap_or("force_kill"),
                TmuxCleanupPolicy::PreserveSession | TmuxCleanupPolicy::PreserveSessionForQueue => {
                    "force_kill"
                }
            };
            let policy = TmuxCleanupPolicy::CleanupSession {
                termination_reason_code: Some(termination_reason_code),
            };
            match approved.as_ref() {
                Some(shared) => {
                    let approved = (Some(None), execution.as_ref());
                    let stop = registry.stop_channel_runtime(
                        shared, provider, channel_id, reason, policy, approved,
                    );
                    Some(stop.await)
                }
                None => None,
            }
        } else if let Some(judged) = judged {
            let stop = registry.stop_judged_provider_channel(judged, reason, cleanup_policy);
            stop.await
        } else {
            None
        };
        if let Some(runtime) = runtime {
            use crate::services::discord::health::health_port::InflightDisposition;
            if runtime.inflight == InflightDisposition::PreservedByNativeStop {
                let (path, free) = (runtime.lifecycle_path, runtime.mailbox_foreground_free);
                let observed = tmux_session_observed;
                return stop_result::native_preserved(path, runtime.queue_depth, free, observed);
            }
            if runtime.inflight == InflightDisposition::PreservedByHostGuard {
                return kept_by_host_guard(tmux_session_observed);
            }
            lifecycle_path = runtime.lifecycle_path;
            queue_depth = Some(runtime.queue_depth);
            termination_recorded = runtime.termination_recorded;
            mailbox_foreground_free = Some(runtime.mailbox_foreground_free);
        }
    }

    if lifecycle_path == DIRECT_FALLBACK_PATH {
        return kept_by_host_guard(tmux_session_observed);
    }
    match lifecycle_path {
        HOST_GUARD_KEPT_PATH | FINISH_UNOBSERVED_PATH => {
            return kept_by_host_guard(tmux_session_observed);
        }
        TOKEN_SUPERSEDED_PATH if cleanup_tmux => return kept_by_host_guard(tmux_session_observed),
        _ => {}
    }

    let tmux_killed = false;

    let post_snapshot = pending_queue_post_snapshot(health_registry, target).await;
    let queue_preserved = compute_queue_preserved(
        cleanup_policy,
        pre_snapshot.as_ref(),
        post_snapshot.as_ref(),
    );
    let queue_dropped_message_ids =
        dropped_queue_message_ids(pre_snapshot.as_ref(), post_snapshot.as_ref());

    if health_registry.is_some() && (pre_snapshot.is_none() || post_snapshot.is_none()) {
        tracing::warn!(channel = ?target.channel_id, "pending queue unobservable across cancel");
    }
    let result = TurnLifecycleStopResult {
        lifecycle_path,
        tmux_killed,
        inflight_cleared: false,
        queue_depth,
        queue_preserved,
        termination_recorded,
        tmux_session_observed,
        queue_depth_before: pre_snapshot.as_ref().map(|s| s.queue_depth()),
        queue_depth_after: post_snapshot.as_ref().map(|s| s.queue_depth()),
        queue_disk_present_before: pre_snapshot.as_ref().and_then(|s| s.disk_present()),
        queue_disk_present_after: post_snapshot.as_ref().and_then(|s| s.disk_present()),
        mailbox_foreground_free,
        queue_dropped_message_ids,
    };

    if !result.queue_dropped_message_ids.is_empty() {
        tracing::error!(
            provider = target
                .provider
                .as_ref()
                .map(ProviderKind::as_str)
                .unwrap_or("unknown"),
            channel_id = target.channel_id.map(ChannelId::get).unwrap_or(0),
            lifecycle_path,
            reason,
            dropped_message_ids = ?result.queue_dropped_message_ids,
            queue_depth_before = ?result.queue_depth_before,
            queue_depth_after = ?result.queue_depth_after,
            "cancel dropped queued user messages instead of preserving them (see #5176)"
        );
    }

    if mailbox_foreground_free == Some(false) {
        tracing::error!(
            provider = target
                .provider
                .as_ref()
                .map(ProviderKind::as_str)
                .unwrap_or("unknown"),
            channel_id = target.channel_id.map(ChannelId::get).unwrap_or(0),
            lifecycle_path,
            reason,
            "cancel stamped the turn cancelled but the mailbox still owns the foreground slot; \
             the channel remains blocked (see #5176)"
        );
    }

    if emit_cancel_observability {
        crate::services::turn_cancel_finalizer::finalize_turn_cancel(
            crate::services::turn_cancel_finalizer::FinalizeTurnCancelRequest::from_lifecycle_result(
                crate::services::turn_cancel_finalizer::TurnCancelCorrelation {
                    provider: target.provider.clone(),
                    channel_id: target.channel_id,
                    session_key: None,
                    turn_id: None,
                },
                reason,
                cleanup_policy_observability_surface(cleanup_policy),
                &result,
            )
        );
    }

    result
}

pub fn cleanup_policy_observability_surface(cleanup_policy: TmuxCleanupPolicy) -> &'static str {
    match cleanup_policy {
        TmuxCleanupPolicy::PreserveSession => "preserve_session_cancel",
        TmuxCleanupPolicy::PreserveSessionForQueue => "queue_cancel_preserve",
        TmuxCleanupPolicy::CleanupSession { .. } => "force_kill_cancel",
    }
}

#[cfg(test)]
mod policy_observability_tests {
    use crate::domain::tmux_cleanup::TmuxCleanupPolicy;

    #[test]
    fn cleanup_policy_observability_surface_matches_cancel_contract() {
        assert_eq!(
            super::cleanup_policy_observability_surface(TmuxCleanupPolicy::PreserveSession),
            "preserve_session_cancel"
        );
        assert_eq!(
            super::cleanup_policy_observability_surface(TmuxCleanupPolicy::PreserveSessionForQueue,),
            "queue_cancel_preserve"
        );
        assert_eq!(
            super::cleanup_policy_observability_surface(TmuxCleanupPolicy::CleanupSession {
                termination_reason_code: Some("force_kill"),
            }),
            "force_kill_cancel"
        );
    }

    #[test]
    fn force_kill_channel_matches_rejects_mismatched_stored_channel() {
        let ch_a = serenity::model::id::ChannelId::new(100);
        let a = "100".to_string();
        let b = "200".to_string();
        assert!(!super::force_kill_channel_matches(ch_a, Some(&a), Some(&b)));
        assert!(super::force_kill_channel_matches(ch_a, Some(&a), Some(&a)));
        assert!(super::force_kill_channel_matches(ch_a, None, Some(&a)));
        assert!(super::force_kill_channel_matches(ch_a, Some(&a), None));
        assert!(!super::force_kill_channel_matches(ch_a, Some(&b), None));
        assert!(!super::force_kill_channel_matches(ch_a, None, None));
    }
}

fn kept_by_host_guard(tmux_session_observed: Option<String>) -> TurnLifecycleStopResult {
    TurnLifecycleStopResult {
        lifecycle_path: HOST_GUARD_KEPT_PATH,
        tmux_killed: false,
        inflight_cleared: false,
        queue_depth: None,
        queue_preserved: None,
        termination_recorded: false,
        tmux_session_observed,
        queue_depth_before: None,
        queue_depth_after: None,
        queue_disk_present_before: None,
        queue_disk_present_after: None,
        mailbox_foreground_free: None,
        queue_dropped_message_ids: Vec::new(),
    }
}

pub async fn pending_queue_pre_snapshot<R: TurnStopPort>(
    health_registry: Option<&R>,
    target: &TurnLifecycleTarget,
) -> Option<<R as TurnStopPort>::Snapshot> {
    let registry = health_registry?;
    let provider = target.provider.as_ref()?;
    let channel_id = target.channel_id?;
    let snapshot = registry.snapshot_pending_queue_state(provider.as_str(), channel_id);
    snapshot.await
}

pub async fn pending_queue_post_snapshot<R: TurnStopPort>(
    health_registry: Option<&R>,
    target: &TurnLifecycleTarget,
) -> Option<<R as TurnStopPort>::Snapshot> {
    pending_queue_pre_snapshot(health_registry, target).await
}

pub fn dropped_queue_message_ids<Q: PendingQueueView>(
    pre: Option<&Q>,
    post: Option<&Q>,
) -> Vec<u64> {
    let (Some(pre), Some(post)) = (pre, post) else {
        return Vec::new();
    };
    pre.message_ids()
        .iter()
        .copied()
        .filter(|message_id| !post.message_ids().contains(message_id))
        .collect()
}

pub fn compute_queue_preserved<Q: PendingQueueView>(
    cleanup_policy: TmuxCleanupPolicy,
    pre: Option<&Q>,
    post: Option<&Q>,
) -> Option<bool> {
    let _ = cleanup_policy;
    let (pre, post) = (pre?, post?);
    let (before, after) = (pre.disk_present()?, post.disk_present()?);
    Some((!before || after) && post.queue_depth() >= pre.queue_depth())
}
