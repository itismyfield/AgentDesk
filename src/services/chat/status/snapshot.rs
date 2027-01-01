use crate::domain::ids::{ChannelId, MessageId};
use serde::Serialize;
use serde_json::{Value, json};

use super::e2e_cells::E2eCells;

mod provider_status;

pub(super) mod health_observation;

use super::HealthRegistry;
use super::mailbox::{MailboxHealthSnapshot, PersistedQueues};
use super::provider_probe::{self, ProviderHealthSnapshot};
use super::relay_snapshot::build_relay_health_snapshot;
use super::session_enrichment::SessionEnrichment;
use super::transcript_binding_stall::{self, resolve_bound_selector};
use crate::domain::provider::ProviderKind;
use crate::services::chat::SharedData;
use crate::services::chat::relay_health::{RelayActiveTurn, RelayHealthSnapshot, RelayStallState};

pub mod status;
pub use status::HealthStatus;

#[derive(Clone, Serialize)]
pub struct WatcherStateSnapshot {
    pub provider: String,
    pub attached: bool,
    pub tmux_session: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub watcher_owner_channel_id: Option<ChannelId>,
    pub last_relay_offset: u64,
    pub last_relay_ts_ms: i64,
    pub last_capture_offset: Option<u64>,
    pub unread_bytes: Option<u64>,
    pub desynced: bool,
    pub reconnect_count: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tmux_session_alive: Option<bool>,
    pub has_pending_queue: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mailbox_active_user_msg_id: Option<MessageId>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bound_output_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bound_session_id: Option<String>,
    pub transcript_binding_stall: &'static str,
    pub(in crate::services::chat) relay_stall_state: RelayStallState,
    pub(in crate::services::chat) relay_health: RelayHealthSnapshot,
}

pub(super) fn cell_filter() -> impl Fn(u64) -> bool {
    let cells = std::cell::LazyCell::new(E2eCells::new);
    move |id| id != 0 && cells.contains(ChannelId::new(id))
}

pub(super) fn append_cell_alarms(body: &mut Value, alarms: impl Iterator<Item = Value>) {
    let cells = &mut body["e2e_cells"];
    if cells.is_null() {
        *cells = json!(E2eCells::default());
    }
    match &mut cells["alarms"] {
        Value::Array(existing) => existing.extend(alarms),
        slot => *slot = Value::Array(alarms.collect()),
    }
}

#[cfg_attr(any(test, feature = "dashboard-ts"), derive(ts_rs::TS))]
#[derive(Debug, Serialize)]
pub struct DiscordHealthSnapshot {
    status: HealthStatus,
    fully_recovered: bool,
    #[serde(skip)]
    without_registry: Option<(HealthStatus, bool)>,
    version: &'static str,
    uptime_secs: u64,
    global_active: usize,
    global_finalizing: usize,
    deferred_hooks: usize,
    queue_depth: usize,
    recovery_duration: f64,
    degraded_reasons: Vec<String>,
    #[serde(skip_serializing_if = "super::e2e_cells::E2eCells::is_empty")]
    #[cfg_attr(any(test, feature = "dashboard-ts"), ts(skip))]
    e2e_cells: super::e2e_cells::E2eCells,
    providers: Vec<ProviderHealthSnapshot>,
    #[cfg_attr(any(test, feature = "dashboard-ts"), ts(skip))]
    mailboxes: Vec<MailboxHealthSnapshot>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    #[cfg_attr(any(test, feature = "dashboard-ts"), ts(skip))]
    mailbox_observation_failures: Vec<health_observation::MailboxReadFailure>,
    #[serde(skip_serializing_if = "PersistedQueues::is_empty")]
    #[cfg_attr(any(test, feature = "dashboard-ts"), ts(skip))]
    persisted_queues: PersistedQueues,
}

impl DiscordHealthSnapshot {
    pub fn degraded_reasons(&self) -> &[String] {
        &self.degraded_reasons
    }

    pub fn ops_sample(
        self,
        config: &crate::config::Config,
        recipient: u64,
        reasons: Vec<String>,
    ) -> adk_runtime::services::observability::ops_alerts::Sample {
        use crate::services::channel_roles::config_projection::channel_name;
        use adk_runtime::services::observability::ops_alerts::is_test_channel;
        let mut sample = adk_runtime::services::observability::ops_alerts::Sample {
            reasons,
            uptime_secs: self.uptime_secs,
            complete: !self.providers.is_empty() && self.mailbox_observation_failures.is_empty(),
            ..Default::default()
        };
        for mailbox in self.mailboxes {
            let channel = mailbox.channel_id;
            let id = channel.get();
            let stalled = matches!(
                mailbox.relay_stall_state.as_str(),
                "tmux_alive_relay_dead"
                    | "stale_thread_proof"
                    | "orphan_pending_token"
                    | "unpaired_active_token"
            ) || (mailbox.queued_message
                && (mailbox.relay_stall_state.as_str() == "queue_blocked"
                    || (mailbox.provider == ProviderKind::Antigravity.as_str()
                        && mailbox.relay_stall_state == RelayStallState::ExplicitBackgroundWork)));
            if id == recipient {
                sample.recipient_busy |= stalled
                    || mailbox.relay_health.active_turn.is_active()
                    || mailbox.recovery_started
                    || mailbox.queue_holds_input == Some(true);
                continue;
            }
            if !stalled || is_test_channel(config, channel) == Ok(true) {
                continue;
            }
            let label = channel_name(id).unwrap_or_else(|| format!("<#{id}>"));
            sample
                .blocked
                .insert((mailbox.provider, id.to_string()), label);
        }
        sample
    }
}

impl HealthRegistry {
    pub async fn health_snapshot_by(
        &self,
        include_details: bool,
        deadline: tokio::time::Instant,
    ) -> DiscordHealthSnapshot {
        let build = async {
            if include_details {
                build_health_snapshot(self).await
            } else {
                build_public_health_snapshot(self).await
            }
        };
        health_observation::REQUEST_DEADLINE
            .scope(deadline, build)
            .await
    }
}

fn authoritative_tmux_session(
    enriched_session: Option<&str>,
    mailbox_cancel_session: Option<&str>,
) -> Option<String> {
    enriched_session
        .or(mailbox_cancel_session)
        .map(str::to_string)
}

impl HealthRegistry {
    pub async fn resolve_ops_channels(&self, channels: std::collections::BTreeSet<ChannelId>) {
        let runtimes = self.provider_runtimes().await;
        for channel in channels {
            for shared in &runtimes {
                if shared.http.gateway.get().is_some()
                    && let Ok(Some(info)) = shared.channel(channel).await
                    && info.id == channel
                {
                    crate::services::channel_roles::config_projection::remember_channel_identity(
                        &info,
                    );
                    break;
                }
            }
        }
    }

    pub async fn snapshot_watcher_state(&self, channel_id: u64) -> Option<WatcherStateSnapshot> {
        self.snapshot_watcher_state_filtered(channel_id, None).await
    }

    pub async fn snapshot_watcher_state_for_provider(
        &self,
        provider: &ProviderKind,
        channel_id: u64,
    ) -> Option<WatcherStateSnapshot> {
        let channel = ChannelId::new(channel_id);
        match tokio::time::timeout(
            std::time::Duration::from_secs(2),
            self.shared_for_provider_on_channel(provider, channel),
        )
        .await
        {
            Ok(Some(shared)) => {
                return watcher_state_snapshot_for_shared(provider.as_str(), shared, channel).await;
            }
            Ok(None) => {}
            Err(_) => {
                tracing::warn!(
                    provider = provider.as_str(),
                    channel_id,
                    "watcher-state provider/channel runtime resolve timed out; skipping provider scan to preserve channel ownership",
                );
                return None;
            }
        }

        self.snapshot_watcher_state_filtered(channel_id, Some(provider))
            .await
    }

    async fn snapshot_watcher_state_filtered(
        &self,
        channel_id: u64,
        provider_filter: Option<&ProviderKind>,
    ) -> Option<WatcherStateSnapshot> {
        let channel = ChannelId::new(channel_id);
        let providers = self.provider_entries_snapshot().await;
        for entry in &providers {
            if let Some(filter) = provider_filter
                && !entry.name.eq_ignore_ascii_case(filter.as_str())
            {
                continue;
            }
            let provider_kind = ProviderKind::from_str(&entry.name);
            if let Some(snapshot) = watcher_state_snapshot_for_shared(
                provider_kind
                    .as_ref()
                    .map(ProviderKind::as_str)
                    .unwrap_or(entry.name.as_str()),
                entry.shared.clone(),
                channel,
            )
            .await
            {
                return Some(snapshot);
            }
        }
        None
    }
}

async fn watcher_state_snapshot_for_shared(
    provider_name: &str,
    shared: std::sync::Arc<SharedData>,
    channel: ChannelId,
) -> Option<WatcherStateSnapshot> {
    let provider_kind = ProviderKind::from_str(provider_name);
    let session = SessionEnrichment::load(&shared, provider_kind.as_ref(), channel).await;
    let mailbox_snapshot = crate::services::chat::mailbox_snapshot(&shared, channel).await;
    let mailbox_has_cancel_token = mailbox_snapshot.cancel_token.is_some();
    let mailbox_active_user_msg_id = mailbox_snapshot.active_user_message_id;
    #[cfg(unix)]
    let restarted = if mailbox_has_cancel_token || mailbox_active_user_msg_id.is_some() {
        None
    } else {
        use crate::services::chat::finish::live_turn::{RunningTurn, running};
        let turns = running(&shared, channel.get()).await;
        turns.last().and_then(RunningTurn::message)
    };
    #[cfg(not(unix))]
    let restarted = None;
    let has_pending_queue = mailbox_snapshot.queue_depth() > 0;
    let engaged = mailbox_has_cancel_token
        || mailbox_active_user_msg_id.is_some()
        || restarted.is_some()
        || has_pending_queue;
    let mailbox_cancel_tmux_session = mailbox_snapshot
        .cancel_token
        .as_ref()
        .and_then(|token| token.tmux_session_name());
    let authoritative_tmux_session = authoritative_tmux_session(
        session.tmux_session.as_deref(),
        mailbox_cancel_tmux_session.as_deref(),
    );
    if !session.attached
        && matches!(
            session.coord_observation,
            super::super::relay_health::CoordFrontierObservation::Absent
        )
        && !engaged
    {
        return None;
    }

    let desynced = session.desynced;
    let (mut relay_health, _) = build_relay_health_snapshot(
        provider_name,
        channel,
        &mailbox_snapshot,
        &session,
        authoritative_tmux_session.clone(),
    );
    let tmux_session_alive = relay_health.tmux_alive;
    let relay_stall_state = transcript_binding_stall::classify_relay_stall(&relay_health);
    health_observation::trace_relay_health_classification(&relay_health, relay_stall_state);
    let tmux_runtime_binding = authoritative_tmux_session
        .as_deref()
        .and_then(crate::services::tui_prompt_dedupe::runtime_binding_for_tmux_session);
    let (bound_output_path, bound_session_id) = resolve_bound_selector(
        session.watcher_output_path.as_deref(),
        tmux_runtime_binding.as_ref(),
    );
    let transcript_binding_stall = transcript_binding_stall::resolve_transcript_binding_stall(
        provider_name,
        authoritative_tmux_session.as_deref(),
        bound_output_path.as_deref(),
        bound_session_id.as_deref(),
        tmux_session_alive,
        transcript_binding_stall::TurnFacts::new(channel.get(), &mailbox_snapshot, &session),
    );
    if restarted.is_some() {
        relay_health.active_turn = RelayActiveTurn::Foreground;
    }
    Some(WatcherStateSnapshot {
        provider: provider_name.to_string(),
        attached: session.attached,
        tmux_session: authoritative_tmux_session,
        watcher_owner_channel_id: session.watcher_owner_channel_id,
        last_relay_offset: session.last_relay_offset,
        last_relay_ts_ms: session.last_relay_ts_ms,
        last_capture_offset: session.last_capture_offset,
        unread_bytes: session.unread_bytes,
        desynced,
        reconnect_count: session.reconnect_count,
        tmux_session_alive,
        has_pending_queue,
        mailbox_active_user_msg_id: mailbox_active_user_msg_id.or(restarted),
        bound_output_path,
        bound_session_id,
        transcript_binding_stall: transcript_binding_stall.as_str(),
        relay_stall_state,
        relay_health,
    })
}

pub async fn build_health_snapshot(registry: &HealthRegistry) -> DiscordHealthSnapshot {
    build_health_snapshot_inner(registry, true).await
}

pub async fn build_public_health_snapshot(registry: &HealthRegistry) -> DiscordHealthSnapshot {
    build_health_snapshot_inner(registry, false).await
}

async fn build_health_snapshot_inner(
    registry: &HealthRegistry,
    include_mailbox_details: bool,
) -> DiscordHealthSnapshot {
    let deadline = health_observation::snapshot_deadline();
    let uptime_secs = registry.started_at.elapsed().as_secs();
    let version = env!("CARGO_PKG_VERSION");

    let providers = registry.provider_entries_snapshot().await;
    let mut provider_entries = Vec::new();
    let mut degraded_reasons = Vec::new();
    let mut e2e_cells = super::e2e_cells::E2eCells::new();
    let mut status = HealthStatus::Healthy;
    let mut fully_recovered = true;
    let mut deferred_hooks = 0usize;
    let mut queue_depth = 0usize;
    let mut recovery_duration = 0.0f64;
    let mut mailbox_entries = Vec::new();
    let mut read_failures = Vec::new();
    let mut persisted_queues = PersistedQueues::new();
    let mut provider_active_turns = 0usize;
    let mut channel_reads = Vec::new();

    let first_reads = health_observation::first_reads(&providers, deadline).await;
    for (entry, (observations, stored)) in providers.iter().zip(first_reads) {
        let provider_probe =
            provider_probe::probe_provider(entry, &observations, stored, &mut e2e_cells);

        deferred_hooks += provider_probe.deferred_hooks;
        queue_depth += provider_probe.queue_depth;
        recovery_duration = recovery_duration.max(provider_probe.recovery_duration);
        health_observation::record_first_read_failures(
            &entry.name,
            &observations,
            &mut read_failures,
        );
        status = status.worsen(provider_probe.status);
        if !provider_probe.fully_recovered {
            fully_recovered = false;
        }
        provider_active_turns =
            provider_active_turns.saturating_add(count_active_turns(&provider_probe));
        if include_mailbox_details {
            channel_reads.push(health_observation::channel_entries(
                entry,
                provider_probe.mailbox_snapshots,
            ));
        }
        degraded_reasons.extend(provider_probe.degraded_reasons);
        provider_entries.push(provider_probe.snapshot);
    }
    for (entries, provider, held) in futures::future::join_all(channel_reads).await {
        mailbox_entries.extend(entries);
        persisted_queues.insert(provider, held);
    }

    health_observation::degrade_on_read_failures(
        &mut read_failures,
        &mut status,
        &mut degraded_reasons,
    );
    let global_active = if let Some(p) = providers.first() {
        p.shared
            .restart
            .global_active
            .load(std::sync::atomic::Ordering::Relaxed)
    } else {
        0
    };
    let global_finalizing = if let Some(p) = providers.first() {
        p.shared
            .restart
            .global_finalizing
            .load(std::sync::atomic::Ordering::Relaxed)
    } else {
        0
    };
    let (global_active, global_counter_degraded_reason) =
        observe_global_active_invariant(global_active, provider_active_turns, global_finalizing);
    if let Some(reason) = global_counter_degraded_reason {
        status = status.worsen(HealthStatus::Degraded);
        degraded_reasons.push(reason);
    }
    e2e_cells.collect_alarms(
        transcript_binding_stall::health_reasons(),
        &mut status,
        &mut degraded_reasons,
    );
    for reason in super::boot_hold::health_reasons() {
        status = status.worsen(HealthStatus::Degraded);
        degraded_reasons.push(reason);
    }

    DiscordHealthSnapshot {
        status,
        fully_recovered,
        without_registry: None,
        version,
        uptime_secs,
        global_active,
        global_finalizing,
        deferred_hooks,
        queue_depth,
        recovery_duration,
        degraded_reasons,
        e2e_cells,
        providers: provider_entries,
        mailboxes: mailbox_entries,
        mailbox_observation_failures: read_failures,
        persisted_queues,
    }
    .require_providers()
}

fn count_active_turns(provider_probe: &provider_probe::ProviderProbe) -> usize {
    provider_probe.snapshot.active_turns
}

pub(super) fn observe_global_active_invariant(
    raw_global_active: usize,
    provider_active_turns: usize,
    global_finalizing: usize,
) -> (usize, Option<String>) {
    const WRAPPED_COUNTER_THRESHOLD: usize = usize::MAX / 2;

    if raw_global_active >= WRAPPED_COUNTER_THRESHOLD {
        tracing::error!(
            target: "agentdesk::global_active",
            raw = raw_global_active,
            provider_active_turns,
            global_finalizing,
            "global_active wrapped/out-of-bounds (invariant violation, clamping display)"
        );
        return (
            provider_active_turns,
            Some(format!(
                "global_active_counter_out_of_bounds:raw={raw_global_active}:provider_active_turns={provider_active_turns}:global_finalizing={global_finalizing}"
            )),
        );
    }

    let drift = raw_global_active.abs_diff(provider_active_turns);
    if drift > 0 {
        tracing::debug!(
            target: "agentdesk::global_active",
            global_active = raw_global_active,
            provider_active_turns,
            global_finalizing,
            drift,
            "global_active vs observed mailbox snapshot drift (observe-only; benign snapshot race)"
        );
    }

    (raw_global_active, None)
}

#[cfg(test)]
mod tests {
    use super::authoritative_tmux_session;

    #[test]
    fn enriched_tmux_identity_precedes_mailbox_fallback() {
        assert_eq!(
            authoritative_tmux_session(Some("inflight-owner"), Some("token-fallback")),
            Some("inflight-owner".to_string())
        );
        assert_eq!(
            authoritative_tmux_session(None, Some("token-fallback")),
            Some("token-fallback".to_string())
        );
    }
}
