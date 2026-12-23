use std::collections::BTreeMap;

use serde::Serialize;

use poise::serenity_prelude::ChannelId;

use crate::services::discord::SharedData;
use crate::services::discord::relay_health::{
    FrontierProvenanceReport, RelayHealthSnapshot, RelayStallState,
};
use crate::services::provider::ProviderKind;
use crate::services::turn_orchestrator::registry_purge::MailboxPurgeOutcome;

use super::HealthRegistry;
// #5071 T4-B6: `health::reachability` is `#[cfg(unix)]`, so every item this file
// takes from it — the `RelayVerdictReport` import and the field typed by it — is
// gated the same way. Windows keeps the pre-B6 entry, which had no such field.
#[cfg(unix)]
use super::reachability::composite::RelayVerdictReport;
use super::recovery::ProviderMailboxState;

#[derive(Debug, Serialize)]
pub(super) struct MailboxHealthSnapshot {
    pub(super) provider: String,
    pub(super) channel_id: u64,
    pub(super) has_cancel_token: bool,
    pub(super) queue_depth: usize,
    #[cfg(unix)]
    pub(super) front_wait:
        Option<crate::services::discord::queue_io::input_owner::hold_once::FrontWait>,
    pub(super) queue_holds_input: Option<bool>,
    pub(super) recovery_started: bool,
    pub(super) active_request_owner: Option<u64>,
    pub(super) active_user_message_id: Option<u64>,
    pub(super) agent_turn_status: &'static str,
    pub(super) watcher_attached: bool,
    pub(super) tmux_present: bool,
    pub(super) process_present: bool,
    /// #5071 T4-B6 (4987 §4.4): the composed relay verdict for this channel.
    /// Published in both `RelayVerdictSource` modes; its
    /// `governs_health_polarity` field says whether it also decided anything.
    #[cfg(unix)]
    pub(super) reachability: RelayVerdictReport,
    /// #5071 relay-tail S1 (I-4): which witnesses produced this channel's
    /// frontier reading, and which E2 hypothesis the pair is consistent with.
    /// Published beside the relay-health snapshot rather than inside it: this
    /// entry is a serialization surface, while `RelayHealthSnapshot` is an
    /// input to `RelayStallClassifier` and to the recovery decisions, and an
    /// observation-only field has no business within their reach.
    pub(super) frontier_provenance: FrontierProvenanceReport,
    pub(super) relay_stall_state: RelayStallState,
    #[serde(default, skip_serializing_if = "super::TailObservation::is_unmeasured")]
    pub(super) tail_observation: super::TailObservation,
    pub(super) relay_health: RelayHealthSnapshot,
}

pub(super) type PersistedQueues = BTreeMap<String, Option<BTreeMap<u64, Option<bool>>>>;

pub(super) fn queue_holds_input(
    held: Option<&BTreeMap<u64, Option<bool>>>,
    channel: ChannelId,
) -> Option<bool> {
    held?.get(&channel.get()).copied().unwrap_or(Some(false))
}

/// #3293 (c): probe a channel's mailbox state WITHOUT creating a registry
/// entry. `shared.mailbox()` (the pre-#3293 probe path) mints a permanent
/// mailbox actor for every channel id it is asked about, so health/repair
/// before+after probes against a non-existent channel id polluted the
/// registry forever. No entry simply reports the idle/empty state.
pub(super) async fn peeked_provider_mailbox_state(
    shared: &SharedData,
    channel_id: u64,
) -> ProviderMailboxState {
    let Some(handle) = shared.mailbox_peek(ChannelId::new(channel_id)) else {
        return ProviderMailboxState::empty(channel_id);
    };
    ProviderMailboxState::from_snapshot(channel_id, &handle.snapshot().await)
}

/// Result of [`purge_idle_channel_mailbox_registry_entry`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MailboxRegistryPurgeResult {
    /// At least one runtime's registry entry was unlinked.
    pub removed: bool,
    /// Why nothing (or not everything) was removed; `None` on full success.
    pub skipped_reason: Option<&'static str>,
}

/// #3293 (c): operator-gated purge of a channel's idle mailbox registry
/// entry. Called by the stale-mailbox repair endpoint AFTER its full gate
/// chain (CAS `expected_has_cancel_token` + `no_live_work_evidence`) passed
/// and the repair reported `applied`. Visits every registered runtime for
/// the provider filter (or all runtimes when unfiltered) because the bogus
/// entry may live in any instance registry; each removal re-verifies actor
/// idleness right before the unlink. In-memory only — no disk/DB mutation.
pub async fn purge_idle_channel_mailbox_registry_entry(
    registry: &HealthRegistry,
    provider_name: Option<&str>,
    channel_id: u64,
) -> MailboxRegistryPurgeResult {
    let runtimes = match provider_name {
        Some(name) => match ProviderKind::from_str(name) {
            Some(provider) => registry.all_shared_for_provider(&provider).await,
            None => Vec::new(),
        },
        None => registry.all_registered_shared().await,
    };
    if runtimes.is_empty() {
        return MailboxRegistryPurgeResult {
            removed: false,
            skipped_reason: Some("no_registered_runtime"),
        };
    }
    let channel = ChannelId::new(channel_id);
    let mut removed = false;
    let mut refused: Option<&'static str> = None;
    for shared in runtimes {
        // An injection owner holds the transition from its reservation to its last mailbox write.
        let Ok(_transition) = shared
            .session_transition_locks
            .lock(channel)
            .try_lock_owned()
        else {
            refused = Some("transition_busy");
            continue;
        };
        match shared.mailboxes.remove_idle_entry(channel).await {
            MailboxPurgeOutcome::Removed => removed = true,
            MailboxPurgeOutcome::NoEntry => {}
            MailboxPurgeOutcome::RefusedLiveWork(reason) => refused = Some(reason),
        }
    }
    let skipped_reason = refused.or(if removed {
        None
    } else {
        Some("no_registry_entry")
    });
    MailboxRegistryPurgeResult {
        removed,
        skipped_reason,
    }
}
