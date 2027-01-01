use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::domain::ids::{ChannelId, MessageId, UserId};

use crate::domain::provider::ProviderKind;
use crate::services::chat::SharedData;
use crate::services::chat::relay_health::{
    FrontierProvenanceReport, RelayHealthSnapshot, RelayStallState,
};
use crate::services::turn_orchestrator::registry_purge::MailboxPurgeOutcome;

use super::HealthRegistry;
use super::recovery::ProviderMailboxState;

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum MailboxExecution {
    Alive,
    #[default]
    Unconfirmed,
    Ended {
        nonce: String,
        revision: String,
        token_generation: Option<String>,
    },
}

#[derive(Debug, Serialize)]
pub(super) struct MailboxHealthSnapshot {
    pub(super) provider: String,
    pub(super) channel_id: ChannelId,
    pub(super) execution: MailboxExecution,
    pub(super) has_cancel_token: bool,
    pub(super) queue_depth: usize,
    #[serde(skip)]
    pub(super) queued_message: bool,
    pub(super) front_wait: Option<crate::services::chat::queue::input_owner::hold_once::FrontWait>,
    pub(super) queue_holds_input: Option<bool>,
    pub(super) recovery_started: bool,
    pub(super) active_request_owner: Option<UserId>,
    pub(super) active_user_message_id: Option<MessageId>,
    pub(super) agent_turn_status: &'static str,
    pub(super) watcher_attached: bool,
    pub(super) frontier_provenance: FrontierProvenanceReport,
    pub(super) relay_stall_state: RelayStallState,
    pub(super) relay_health: RelayHealthSnapshot,
}

pub(super) type HeldInputs = Option<BTreeMap<u64, Option<bool>>>;
pub(super) type PersistedQueues = BTreeMap<String, HeldInputs>;

pub(super) fn queue_holds_input(
    held: Option<&BTreeMap<u64, Option<bool>>>,
    channel: ChannelId,
) -> Option<bool> {
    held?.get(&channel.get()).copied().unwrap_or(Some(false))
}

pub(super) async fn peeked_provider_mailbox_state(
    shared: &SharedData,
    provider: &ProviderKind,
    channel_id: u64,
) -> ProviderMailboxState {
    let channel = ChannelId::new(channel_id);
    let snapshot = match shared.mailbox_peek(channel) {
        Some(handle) => match handle.try_snapshot().await {
            Ok(snapshot) => Some(snapshot),
            Err(_) => {
                return ProviderMailboxState {
                    holds_input: true,
                    ..ProviderMailboxState::empty(channel_id)
                };
            }
        },
        None => None,
    };
    let mut state = snapshot.as_ref().map_or_else(
        || ProviderMailboxState::empty(channel_id),
        |snapshot| ProviderMailboxState::from_snapshot(channel_id, snapshot),
    );
    if snapshot
        .as_ref()
        .is_none_or(|snapshot| snapshot.v2_queue.is_none())
    {
        let namespace = format!("{}/{}", provider.as_str(), shared.token_hash);
        state.holds_input |= match crate::services::turn_orchestrator::read_channel_queue(
            provider,
            &shared.token_hash,
            channel,
        ) {
            Ok(Some(queue)) => {
                queue.holds_input()
                    || queue
                        .namespace
                        .as_ref()
                        .is_some_and(|stored| stored != &namespace)
            }
            Ok(None) => false,
            Err(_) => true,
        };
    }
    state
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MailboxRegistryPurgeResult {
    pub removed: bool,
    pub skipped_reason: Option<&'static str>,
}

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
        None => registry.provider_runtimes().await,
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
