use std::collections::HashMap;
use std::time::Duration;

use crate::domain::ids::ChannelId;
use futures::future::join_all;
use serde::Serialize;
use tokio::time::Instant;

use super::super::ProviderEntry;
use super::super::mailbox::{MailboxHealthSnapshot, PersistedQueues, queue_holds_input};
use super::super::relay_snapshot::build_relay_health_snapshot;
use super::super::session_enrichment::SessionEnrichment;
use super::super::transcript_binding_stall as binding_stall;
use super::status::HealthStatus;
use crate::domain::provider::ProviderKind;
use crate::services::chat::mailbox_probe::RunningTurns;
use crate::services::chat::relay_health::FrontierProvenanceReport;
use crate::services::chat::relay_health::{RelayHealthSnapshot, RelayStallState};
use crate::services::turn_orchestrator::persisted_holds_input;
use crate::services::turn_orchestrator::{ChannelMailboxSnapshot, MailboxObservationFailure};

pub(super) type Observations =
    HashMap<ChannelId, Result<ChannelMailboxSnapshot, MailboxObservationFailure>>;

const UNBOUNDED_CALLER_BUDGET: Duration = Duration::from_millis(1_500);

const MAILBOX_SNAPSHOT_UNAVAILABLE: &str = "mailbox_snapshot_unavailable";

tokio::task_local! {
    pub(super) static REQUEST_DEADLINE: Instant;
}

pub(super) fn snapshot_deadline() -> Instant {
    REQUEST_DEADLINE
        .try_with(|deadline| *deadline)
        .unwrap_or_else(|_| Instant::now() + UNBOUNDED_CALLER_BUDGET)
}

#[derive(Debug, Serialize)]
pub(super) struct MailboxReadFailure {
    provider: String,
    channel_id: u64,
    read: &'static str,
    observation_failure: &'static str,
}

impl MailboxReadFailure {
    fn new(provider: &str, channel: ChannelId, read: &'static str) -> Self {
        Self {
            provider: provider.to_string(),
            channel_id: channel.get(),
            read,
            observation_failure: MailboxObservationFailure::Unreachable.as_str(),
        }
    }
}

pub(super) fn trace_relay_health_classification(
    relay_health: &RelayHealthSnapshot,
    relay_stall_state: RelayStallState,
) {
    if relay_stall_state.should_log_at_debug() {
        tracing::debug!(
            target: "agentdesk::discord::relay_health",
            provider = relay_health.provider.as_str(),
            channel_id = relay_health.channel_id,
            relay_stall_state = relay_stall_state.as_str(),
            queue_depth = relay_health.queue_depth,
            tmux_alive = ?relay_health.tmux_alive,
            desynced = relay_health.desynced,
            pending_thread_proof = relay_health.pending_thread_proof,
            "relay health classified"
        );
    } else {
        tracing::trace!(
            target: "agentdesk::discord::relay_health",
            provider = relay_health.provider.as_str(),
            channel_id = relay_health.channel_id,
            relay_stall_state = relay_stall_state.as_str(),
            queue_depth = relay_health.queue_depth,
            "relay health classified"
        );
    }
}

pub(super) async fn first_reads(
    providers: &[ProviderEntry],
    deadline: Instant,
) -> Vec<(Observations, RunningTurns)> {
    join_all(providers.iter().map(|entry| async move {
        let mailboxes = &entry.shared.mailboxes;
        tokio::join!(
            mailboxes.try_snapshot_all_for_health(Vec::new(), deadline),
            crate::services::chat::settled_turn_channels_by(&entry.shared, deadline),
        )
    }))
    .await
}

pub(super) fn record_first_read_failures(
    provider: &str,
    observations: &Observations,
    failures: &mut Vec<MailboxReadFailure>,
) {
    for (channel, observation) in observations {
        if let Err(MailboxObservationFailure::Unreachable) = observation {
            failures.push(MailboxReadFailure::new(provider, *channel, "snapshot"));
        }
    }
}

pub(super) fn degrade_on_read_failures(
    failures: &mut [MailboxReadFailure],
    status: &mut HealthStatus,
    degraded_reasons: &mut Vec<String>,
) {
    failures.sort_by(|a, b| {
        (&a.provider, a.channel_id, a.read).cmp(&(&b.provider, b.channel_id, b.read))
    });
    if !failures.is_empty() {
        *status = status.worsen(HealthStatus::Degraded);
        degraded_reasons.push(MAILBOX_SNAPSHOT_UNAVAILABLE.to_string());
    }
}

pub(super) struct ChannelPass<'a> {
    pub(super) entry: &'a ProviderEntry,
    pub(super) provider_kind: &'a Option<ProviderKind>,
}

pub(super) struct Sinks<'a> {
    pub(super) mailbox_entries: &'a mut Vec<MailboxHealthSnapshot>,
    pub(super) persisted_queues: &'a mut PersistedQueues,
}

pub(super) async fn channel_entries<'s>(
    pass: ChannelPass<'_>,
    observed_mailboxes: impl Iterator<Item = (&'s ChannelId, &'s ChannelMailboxSnapshot)>,
    sinks: Sinks<'_>,
) {
    let ChannelPass {
        entry,
        provider_kind,
    } = pass;
    let Sinks {
        mailbox_entries,
        persisted_queues,
    } = sinks;
    let held = persisted_holds_input(&entry.shared.provider, &entry.shared.token_hash);
    persisted_queues.insert(entry.name.clone(), held.clone());
    let observed: Vec<_> = observed_mailboxes.collect();
    let channels: Vec<ChannelId> = observed.iter().map(|(channel, _)| **channel).collect();
    let (sessions, mut executions) = tokio::join!(
        SessionEnrichment::load_all(&entry.shared, provider_kind.as_ref(), &channels),
        super::super::mailbox_execution::observe_all(
            entry.shared.pg_pool.as_ref(),
            provider_kind.as_ref(),
            &entry.shared.token_hash,
            &observed,
            snapshot_deadline(),
        )
    );
    for ((&channel, snapshot), session) in observed.into_iter().zip(sessions) {
        let (relay_health, front_wait) = build_relay_health_snapshot(
            &entry.name,
            channel.get(),
            snapshot,
            &session,
            session.tmux_session.clone(),
        );
        let frontier_provenance = FrontierProvenanceReport {
            coord_observation: session.coord_observation,
            counterpart_coord_observation: None,
        };
        let relay_stall_state = binding_stall::classify_relay_stall(&relay_health);
        trace_relay_health_classification(&relay_health, relay_stall_state);
        mailbox_entries.push(MailboxHealthSnapshot {
            provider: entry.name.clone(),
            channel_id: channel.get(),
            execution: executions.remove(&channel).unwrap_or_default(),
            has_cancel_token: relay_health.mailbox_has_cancel_token,
            queue_depth: relay_health.queue_depth,
            queued_message: snapshot.queued_message,
            front_wait,
            queue_holds_input: queue_holds_input(held.as_ref(), channel),
            recovery_started: snapshot.recovery_started_at.is_some(),
            active_request_owner: snapshot.active_request_owner.map(|id| id.get()),
            active_user_message_id: relay_health.mailbox_active_user_msg_id,
            agent_turn_status: if relay_health.active_turn.is_active() {
                "active"
            } else {
                "idle"
            },
            watcher_attached: session.attached,
            frontier_provenance,
            relay_stall_state,
            relay_health,
        });
    }
}

#[cfg(all(test, unix))]
#[path = "health_observation_tests.rs"]
mod tests;
