//! The mailbox half of the health snapshot. Every actor read ends by the request's deadline,
//! and a read that did not answer is reported, never taken as an idle mailbox.

use std::collections::HashMap;
use std::time::Duration;

use futures::future::join_all;
use poise::serenity_prelude::ChannelId;
use serde::Serialize;
use tokio::time::{Instant, timeout_at};

use super::super::mailbox::{MailboxHealthSnapshot, PersistedQueues, queue_holds_input};
use super::super::redaction;
use super::super::relay_snapshot::{RelayHealthBuildInput, build_relay_health_snapshot};
use super::super::session_enrichment::SessionEnrichment;
use super::super::transcript_binding_stall as binding_stall;
use super::super::{HealthRegistry, ProviderEntry};
use super::{
    DiscordHealthSnapshot, HealthStatus, relay_active_turn, trace_relay_health_classification,
};
use crate::services::discord::mailbox_probe::RunningTurns;
#[cfg(unix)]
use crate::services::discord::queue_io::input_owner::hold_once;
use crate::services::discord::relay_health::FrontierProvenanceReport;
use crate::services::discord::{self, SharedData};
use crate::services::provider::ProviderKind;
use crate::services::turn_orchestrator::persisted_holds_input;
use crate::services::turn_orchestrator::{ChannelMailboxSnapshot, MailboxObservationFailure};

/// One provider's first mailbox reads, keyed by channel.
pub(super) type Observations =
    HashMap<ChannelId, Result<ChannelMailboxSnapshot, MailboxObservationFailure>>;

/// The mailbox-read deadline of a snapshot built outside `health_snapshot_by`.
const UNBOUNDED_CALLER_BUDGET: Duration = Duration::from_millis(1_500);

/// The degraded reason for a snapshot in which some actor read did not answer.
const MAILBOX_SNAPSHOT_UNAVAILABLE: &str = "mailbox_snapshot_unavailable";

tokio::task_local! {
    /// The deadline of the `/api/health` request whose snapshot this task is building.
    static REQUEST_DEADLINE: Instant;
}

/// The request's deadline inside `health_snapshot_by`; any other build gets its own budget.
pub(super) fn snapshot_deadline() -> Instant {
    REQUEST_DEADLINE
        .try_with(|deadline| *deadline)
        .unwrap_or_else(|_| Instant::now() + UNBOUNDED_CALLER_BUDGET)
}

/// A mailbox read that did not answer; its channel gets no idle snapshot or proof from it.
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

impl HealthRegistry {
    /// The health snapshot whose mailbox reads all end by `deadline`, the request's own.
    pub(crate) async fn health_snapshot_by(
        &self,
        include_details: bool,
        deadline: Instant,
    ) -> DiscordHealthSnapshot {
        let build = async {
            if include_details {
                super::build_health_snapshot(self).await
            } else {
                super::build_public_health_snapshot(self).await
            }
        };
        REQUEST_DEADLINE.scope(deadline, build).await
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
            discord::settled_turn_channels_by(&entry.shared, deadline),
        )
    }))
    .await
}

/// Names each channel whose first read did not answer.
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

/// Any unanswered read degrades the snapshot once; the failures list names the channels.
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

/// What one provider's channel pass reads besides the mailbox snapshots.
pub(super) struct ChannelPass<'a> {
    pub(super) entry: &'a ProviderEntry,
    pub(super) provider_kind: &'a Option<ProviderKind>,
    pub(super) deadline: Instant,
}

/// The snapshot-wide values the channel pass adds to.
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
        deadline,
    } = pass;
    let Sinks {
        mailbox_entries,
        persisted_queues,
    } = sinks;
    let held = persisted_holds_input(&entry.shared.provider, &entry.shared.token_hash);
    persisted_queues.insert(entry.name.clone(), held.clone());
    let observed: Vec<_> = observed_mailboxes.collect();
    let channels: Vec<ChannelId> = observed.iter().map(|(channel, _)| **channel).collect();
    let sessions =
        SessionEnrichment::load_all(&entry.shared, provider_kind.as_ref(), &channels).await;
    let loaded: Vec<_> = observed
        .into_iter()
        .zip(sessions)
        .map(|((channel, snapshot), session)| (*channel, snapshot, session))
        .collect();
    for (channel, snapshot, session) in loaded {
        let mailbox_has_cancel_token = snapshot.cancel_token.is_some();
        let mailbox_active_user_msg_id =
            redaction::visible_serenity_message_id(snapshot.active_user_message_id);
        let mut relay_health = channel_relay_health(
            &entry.name,
            channel,
            snapshot,
            &session,
            provider_kind.as_ref().is_some_and(|provider| {
                discord::queue_dispatch::only_parked_inputs(
                    &entry.shared,
                    provider,
                    channel,
                    snapshot,
                )
            }),
            (session.tmux_session.clone(), None),
        );
        let frontier_provenance = FrontierProvenanceReport {
            coord_observation: session.coord_observation,
            counterpart_coord_observation: None,
        };
        let can_be_desynced = session.desynced;
        if can_be_desynced
            && !binding_stall::o_owns(channel.get())
            && let Some(name) = relay_health.tmux_session.as_deref()
            && Instant::now() < deadline
        {
            relay_health.tmux_alive = timeout_at(
                deadline,
                SessionEnrichment::probe_tmux_session_alive(Some(name)),
            )
            .await
            .ok()
            .flatten();
        }
        let relay_stall_state = binding_stall::classify_relay_stall(&relay_health);
        trace_relay_health_classification(&relay_health, relay_stall_state);
        mailbox_entries.push(MailboxHealthSnapshot {
            provider: entry.name.clone(),
            channel_id: channel.get(),
            has_cancel_token: mailbox_has_cancel_token,
            queue_depth: snapshot.queue_depth(),
            #[cfg(unix)]
            front_wait: hold_once::front_wait(snapshot, channel.get()),
            queue_holds_input: queue_holds_input(held.as_ref(), channel),
            recovery_started: snapshot.recovery_started_at.is_some(),
            active_request_owner: snapshot.active_request_owner.map(|id| id.get()),
            active_user_message_id: mailbox_active_user_msg_id,
            agent_turn_status: if mailbox_has_cancel_token {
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

pub(super) fn channel_relay_health(
    provider_name: &str,
    channel: ChannelId,
    snapshot: &ChannelMailboxSnapshot,
    session: &SessionEnrichment,
    queue_parked: bool,
    host: (Option<String>, Option<bool>),
) -> crate::services::discord::relay_health::RelayHealthSnapshot {
    build_relay_health_snapshot(RelayHealthBuildInput {
        provider: provider_name.to_string(),
        channel_id: channel.get(),
        mailbox_has_cancel_token: snapshot.cancel_token.is_some(),
        mailbox_active_user_msg_id: redaction::visible_serenity_message_id(
            snapshot.active_user_message_id,
        ),
        mailbox_turn_started_at_ms: snapshot
            .turn_started_at
            .map(|started_at| started_at.timestamp_millis()),
        queue_depth: snapshot.queue_depth(),
        queue_parked,
        watcher_attached: session.attached,
        watcher_attached_stale: session.watcher_attached_stale,
        watcher_owner_channel_id: session.watcher_owner_channel_id,
        tmux_session: host.0,
        tmux_alive: host.1,
        watcher_owns_live_relay: session.watcher_owner_channel_id == Some(channel.get())
            && !session.watcher_attached_stale,
        last_relay_ts_ms: session.last_relay_ts_ms,
        last_relay_offset: session.last_relay_offset,
        last_capture_offset: session.last_capture_offset,
        unread_bytes: session.unread_bytes,
        desynced: session.desynced,
        active_turn: relay_active_turn(snapshot),
        last_outbound_activity_ms: (session.last_relay_ts_ms > 0)
            .then_some(session.last_relay_ts_ms),
    })
}

#[cfg(all(test, unix))]
#[path = "health_observation_tests.rs"]
mod tests;

#[cfg(all(test, unix))]
#[path = "health_observation_pg_tests.rs"]
pub(in crate::services::discord::health) mod pg_tests;
