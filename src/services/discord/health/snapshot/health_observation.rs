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
use super::super::relay_snapshot::{
    RelayHealthBuildInput, RelayThreadProofSnapshot, build_relay_health_snapshot,
};
use super::super::session_enrichment::{self, SessionEnrichment};
use super::super::transcript_binding_stall as binding_stall;
use super::super::{HealthRegistry, ProviderEntry};
use super::{
    DiscordHealthSnapshot, HealthStatus, relay_active_turn, trace_relay_health_classification,
};
#[cfg(unix)]
use crate::services::discord::queue_io::input_owner::hold_once::{self, FrontWait};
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

/// Every provider's first mailbox reads, all started together and ending by `deadline`: a slow
/// actor may use all of it, and the later reads then end unanswered rather than past it.
pub(super) async fn first_reads(
    providers: &[ProviderEntry],
    deadline: Instant,
) -> Vec<Observations> {
    join_all(providers.iter().map(|entry| {
        let shared = entry.shared.as_ref();
        shared
            .mailboxes
            .try_snapshot_all_for_health(Vec::new(), deadline)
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
    #[cfg(unix)]
    pub(super) registry: &'a HealthRegistry,
    pub(super) entry: &'a ProviderEntry,
    pub(super) provider_kind: &'a Option<ProviderKind>,
    pub(super) include_mailbox_details: bool,
    #[cfg(unix)]
    pub(super) composite_governs_polarity: bool,
    pub(super) deadline: Instant,
}

/// The snapshot-wide values the channel pass adds to.
pub(super) struct Sinks<'a> {
    #[cfg(unix)]
    pub(super) e2e_cells: &'a mut super::super::e2e_cells::E2eCells,
    #[cfg(unix)]
    pub(super) relay_polarity: super::relay_probe::RelayPolaritySinks<'a>,
    pub(super) mailbox_entries: &'a mut Vec<MailboxHealthSnapshot>,
    pub(super) read_failures: &'a mut Vec<MailboxReadFailure>,
    pub(super) persisted_queues: &'a mut PersistedQueues,
}

pub(super) async fn channel_entries<'s>(
    pass: ChannelPass<'_>,
    observed_mailboxes: impl Iterator<Item = (&'s ChannelId, &'s ChannelMailboxSnapshot)>,
    sinks: Sinks<'_>,
) {
    let ChannelPass {
        #[cfg(unix)]
        registry,
        entry,
        provider_kind,
        include_mailbox_details,
        #[cfg(unix)]
        composite_governs_polarity,
        deadline,
    } = pass;
    let Sinks {
        #[cfg(unix)]
        e2e_cells,
        #[cfg(unix)]
        mut relay_polarity,
        mailbox_entries,
        read_failures,
        persisted_queues,
    } = sinks;
    let held = include_mailbox_details
        .then(|| persisted_holds_input(&entry.shared.provider, &entry.shared.token_hash));
    if let Some(held) = &held {
        persisted_queues.insert(entry.name.clone(), held.clone());
    }
    let mut loaded = Vec::new();
    for (channel_id, snapshot) in observed_mailboxes {
        let channel = *channel_id;
        let session = SessionEnrichment::load(&entry.shared, provider_kind.as_ref(), channel).await;
        loaded.push((channel, snapshot, session));
    }
    let reads = join_all(loaded.iter().map(|(channel, snapshot, session)| {
        relay_thread_proof_for_channel(
            &entry.shared,
            *channel,
            snapshot.cancel_token.is_some() || session.bridge_active || session.attached,
            Some(deadline),
        )
    }));
    #[cfg(unix)]
    let fronts = join_all(
        (loaded.iter())
            .filter(|_| include_mailbox_details)
            .map(|(channel, ..)| front_wait_by(&entry.shared, *channel, deadline)),
    );
    #[cfg(unix)]
    let (second, fronts, pending_finalizer) = tokio::join!(reads, fronts, async {
        if !loaded.is_empty() {
            timeout_at(
                deadline,
                entry.shared.turn_finalizer.pending_channels_for_health(),
            )
            .await
            .ok()
            .flatten()
        } else {
            None
        }
    });
    #[cfg(not(unix))]
    let second = reads.await;
    #[cfg(unix)]
    let mut fronts = fronts.into_iter();
    for ((channel, snapshot, session), (relay_thread_proof, failure)) in
        loaded.into_iter().zip(second)
    {
        #[cfg(unix)]
        let finalizer_clear = failure.is_none()
            && pending_finalizer
                .as_ref()
                .is_some_and(|pending| !pending.contains(&channel))
            && entry.shared.relay_settlement_clear(channel);
        if failure.is_some() {
            read_failures.push(MailboxReadFailure::new(
                &entry.name,
                channel,
                "thread_proof",
            ));
        }
        #[cfg(unix)]
        let front_wait = fronts.next().and_then(|front| {
            front.unwrap_or_else(|_| {
                read_failures.push(MailboxReadFailure::new(&entry.name, channel, "front_wait"));
                None
            })
        });
        let mailbox_has_cancel_token = snapshot.cancel_token.is_some();
        let queue_depth = snapshot.queue_depth();
        let mailbox_active_user_msg_id =
            redaction::visible_serenity_message_id(snapshot.active_user_message_id);
        // Resolved before `relay_thread_proof` is folded into the relay
        // health snapshot below; the coordinate LOOKUP it feeds is
        // detail-only and stays behind the payload gate (#5736).
        let counterpart_channel_id = relay_thread_proof.counterpart_channel_id(channel.get());
        let active_turn = relay_active_turn(snapshot);
        let mut relay_health = build_relay_health_snapshot(RelayHealthBuildInput {
            provider: entry.name.clone(),
            channel_id: channel.get(),
            mailbox_has_cancel_token,
            mailbox_active_user_msg_id,
            mailbox_turn_started_at_ms: snapshot
                .turn_started_at
                .map(|started_at| started_at.timestamp_millis()),
            queue_depth,
            queue_parked: include_mailbox_details
                && provider_kind.as_ref().is_some_and(|provider| {
                    discord::queue_dispatch::only_parked_inputs(
                        &entry.shared,
                        provider,
                        channel,
                        snapshot,
                    )
                }),
            watcher_attached: session.attached,
            watcher_attached_stale: session.watcher_attached_stale,
            watcher_owner_channel_id: session.watcher_owner_channel_id,
            tmux_session: session.tmux_session.clone(),
            tmux_alive: None,
            delivery_active: session.bridge_active,
            watcher_owns_live_relay: session.watcher_owner_channel_id == Some(channel.get())
                && !session.watcher_attached_stale,
            last_relay_ts_ms: session.last_relay_ts_ms,
            last_relay_offset: session.last_relay_offset,
            last_capture_offset: session.last_capture_offset,
            unread_bytes: session.unread_bytes,
            desynced: session.desynced,
            thread_proof: relay_thread_proof,
            active_turn,
            last_outbound_activity_ms: (session.last_relay_ts_ms > 0)
                .then_some(session.last_relay_ts_ms),
        });
        #[cfg(unix)]
        let relay_verdict = super::relay_probe::ChannelRelayVerdict::compose(
            super::relay_probe::ChannelVerdictInput {
                registry,
                entry,
                provider_kind: provider_kind.as_ref(),
                channel,
                session: &session,
                mailbox: snapshot,
                relay_health: &relay_health,
                governs: composite_governs_polarity,
                finalizer_clear,
                deadline,
            },
            e2e_cells,
            &mut relay_polarity,
        )
        .await;
        // #5736: this gate is the PAYLOAD boundary, not the judgement one.
        // The polarity pass above now runs on both builds; while it sat
        // inside this block the public `/api/health` reported `healthy` from
        // the same registry `/api/health/detail` called `degraded`.
        if include_mailbox_details {
            let frontier_provenance = FrontierProvenanceReport {
                coord_observation: session.coord_observation,
                counterpart_coord_observation: counterpart_channel_id.map(|counterpart| {
                    session_enrichment::observe_coord_frontier(
                        &entry.shared,
                        ChannelId::new(counterpart),
                    )
                }),
            };
            #[cfg(unix)]
            let reachability = relay_verdict.report();
            // Only a legacy relay-stall candidate needs a live pane observation.
            let can_be_desynced = session.desynced;
            if can_be_desynced
                && !binding_stall::o_owns(channel.get())
                && let Some(name) = relay_health.tmux_session.as_deref()
                && crate::services::discord::host_liveness::local_tmux(name, None)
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
                // The owner's queue, as a cancel's `queued_remaining` counts it.
                queue_depth: snapshot.queue_depth(),
                #[cfg(unix)]
                front_wait,
                queue_holds_input: queue_holds_input(
                    held.as_ref().and_then(Option::as_ref),
                    channel,
                ),
                recovery_started: snapshot.recovery_started_at.is_some(),
                active_request_owner: snapshot.active_request_owner.map(|id| id.get()),
                active_user_message_id: mailbox_active_user_msg_id,
                agent_turn_status: super::super::mailbox::mailbox_agent_turn_status(
                    mailbox_has_cancel_token,
                    super::super::mailbox::residual_occupancy(&entry.shared, channel, &snapshot),
                ),
                watcher_attached: session.attached,
                tmux_present: false,
                process_present: false,
                #[cfg(unix)]
                reachability,
                frontier_provenance,
                relay_stall_state,
                tail_observation: session.tail_observation,
                relay_health,
            });
        }
    }
}

#[cfg(unix)]
async fn front_wait_by(
    shared: &SharedData,
    channel: ChannelId,
    deadline: Instant,
) -> Result<Option<FrontWait>, tokio::time::error::Elapsed> {
    let Some(handle) = shared.mailbox_peek(channel) else {
        return Ok(None);
    };
    timeout_at(deadline, hold_once::front_wait(&handle, channel.get())).await
}

/// A fresh read of `channel`'s actor ending by `deadline`; a channel with no actor reads idle.
async fn read_by(
    shared: &SharedData,
    channel: ChannelId,
    deadline: Instant,
) -> Result<ChannelMailboxSnapshot, MailboxObservationFailure> {
    let Some(handle) = shared.mailbox_peek(channel) else {
        return Ok(ChannelMailboxSnapshot::no_actor(channel));
    };
    timeout_at(deadline, handle.try_snapshot())
        .await
        .ok()
        .and_then(Result::ok)
        .ok_or(MailboxObservationFailure::Unreachable)
}

/// The channel's parent/thread proof. With a `deadline` the thread read ends by it, and an
/// unanswered read is returned instead of marking the proof stale.
pub(super) async fn relay_thread_proof_for_channel(
    shared: &SharedData,
    channel_id: ChannelId,
    current_channel_has_live_evidence: bool,
    deadline: Option<Instant>,
) -> (RelayThreadProofSnapshot, Option<MailboxObservationFailure>) {
    let (thread_channel_id, parent_channel_id) = super::thread_pair(shared, channel_id);

    let mut unanswered = None;
    let child_has_live_evidence = match thread_channel_id {
        Some(thread_id) => {
            let thread_channel = ChannelId::new(thread_id);
            let thread_mailbox = match deadline {
                Some(deadline) => read_by(shared, thread_channel, deadline).await,
                None => Ok(discord::mailbox_snapshot(shared, thread_channel).await),
            };
            match thread_mailbox {
                Ok(thread_mailbox) => {
                    thread_mailbox.cancel_token.is_some()
                        || shared.tmux_watchers.contains_key(&thread_channel)
                }
                // An unanswered read proves nothing either way, so it cannot make the proof stale.
                Err(failure) => {
                    unanswered = Some(failure);
                    true
                }
            }
        }
        None => false,
    };

    let proof = RelayThreadProofSnapshot {
        parent_channel_id,
        thread_channel_id,
        stale_thread_proof: thread_channel_id.is_some_and(|_| !child_has_live_evidence)
            || parent_channel_id.is_some_and(|_| !current_channel_has_live_evidence),
    };
    (proof, unanswered)
}

#[cfg(all(test, unix))]
#[path = "health_observation_tests.rs"]
mod tests;

#[cfg(all(test, unix))]
#[path = "health_observation_pg_tests.rs"]
pub(in crate::services::discord::health) mod pg_tests;
