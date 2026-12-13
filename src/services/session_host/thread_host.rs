//! A thread's host, judged as two separate facts: the parent's policy for its next execution, and
//! the execution this process last judged for it. The raw boot `session_hosts` read is unchanged.

use std::collections::BTreeMap;
use std::sync::{Mutex, PoisonError};

use super::surface_policy::{Relation, relation};
use crate::config::session_hosts::{self, ChannelEndpoint};
use crate::db::dispatched_sessions::hosted_execution::{
    HostedObservation, HostedRecord, HostedState,
};

/// The host a channel's next new execution follows. It grants no execution.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PolicyHost {
    /// `via_parent` is `None` for the channel's own boot entry.
    Herdr {
        endpoint: ChannelEndpoint,
        via_parent: Option<u64>,
    },
    Tmux,
    /// An unresolved child: read as neither host.
    Unknown(&'static str),
}

/// The boot entry of `channel` itself, else of the parent a resolved child follows.
pub fn parent_policy(channel: u64) -> PolicyHost {
    // The one raw boot read of this judgement.
    let boot = |channel: u64| session_hosts::herdr_endpoint(channel);
    if let Some(endpoint) = boot(channel) {
        return PolicyHost::Herdr {
            endpoint,
            via_parent: None,
        };
    }
    match relation(channel) {
        Relation::NotChild => PolicyHost::Tmux,
        Relation::Unresolved => PolicyHost::Unknown("thread parent unresolved"),
        Relation::Child { parent } => match boot(parent) {
            Some(endpoint) => PolicyHost::Herdr {
                endpoint,
                via_parent: Some(parent),
            },
            None => PolicyHost::Tmux,
        },
    }
}

pub fn recovery_policy(channel: u64) -> (Option<ChannelEndpoint>, bool) {
    match parent_policy(channel) {
        PolicyHost::Herdr {
            endpoint,
            via_parent,
        } => (Some(endpoint), via_parent.is_some()),
        _ => (None, !matches!(relation(channel), Relation::NotChild)),
    }
}

pub fn checked_child_endpoint(channel: u64, row: &HostedObservation) -> Option<ChannelEndpoint> {
    use crate::services::turn_host::{expected_owner, thread_location_matches};
    let (Some(endpoint), true) = recovery_policy(channel) else {
        return None;
    };
    let HostedRecord::Known(record) = &row.record else {
        return None;
    };
    let provider = crate::services::provider::ProviderKind::from_str(&record.owner.provider)?;
    let owner = expected_owner(&provider, channel, row.session_key())?;
    (owner == record.owner
        && endpoint.execution_node == owner.owner_node
        && record
            .location
            .as_ref()
            .is_none_or(|at| thread_location_matches(at, &endpoint)))
    .then_some(endpoint)
}

pub fn seed_recovered(channel: u64, row: &HostedObservation) -> bool {
    if !matches!(&row.record, HostedRecord::Known(record) if record.state == HostedState::Bound)
        || checked_child_endpoint(channel, row).is_none()
    {
        return false;
    }
    record_judged(channel, Some(true));
    true
}

/// Whether boot policy routes neither `channel` nor its parent to Herdr. An unresolved child has
/// not left: its policy is unknown, so what it holds for a Herdr host is kept.
pub fn left_herdr(channel: u64) -> bool {
    match parent_policy(channel) {
        PolicyHost::Tmux => true,
        PolicyHost::Herdr { .. } => false,
        PolicyHost::Unknown(reason) => {
            tracing::debug!(
                channel_id = channel,
                reason,
                "host policy unknown: not left"
            );
            false
        }
    }
}

/// The host of the execution a synchronous reader acts on now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Execution {
    Herdr(ChannelEndpoint),
    Tmux,
    /// Nothing was judged for a thread whose parent runs Herdr, or its parent is unresolved; never
    /// shortened to tmux.
    Unknown,
}

impl Execution {
    pub(crate) fn is_herdr(&self) -> bool {
        matches!(self, Self::Herdr(_))
    }

    pub fn endpoint(self) -> Option<ChannelEndpoint> {
        match self {
            Self::Herdr(endpoint) => Some(endpoint),
            Self::Tmux | Self::Unknown => None,
        }
    }
}

/// Threads under a Herdr parent whose turn host this process last judged: `true` for Herdr.
static JUDGED: Mutex<BTreeMap<u64, bool>> = Mutex::new(BTreeMap::new());

/// Records the turn host's final judgement of a thread; `None` (refused or returning) forgets it.
pub fn record_judged(channel: u64, herdr: Option<bool>) {
    if !matches!(relation(channel), Relation::Child { .. }) {
        return;
    }
    let mut judged = JUDGED.lock().unwrap_or_else(PoisonError::into_inner);
    match herdr {
        Some(herdr) => judged.insert(channel, herdr),
        None => judged.remove(&channel),
    };
}

/// A channel's own boot entry is its host until restart. A thread under a Herdr parent reads what
/// the turn host last judged for it in this process, and nothing judged is `Unknown`.
pub fn current_execution_cached(channel: u64) -> Execution {
    match parent_policy(channel) {
        PolicyHost::Herdr {
            endpoint,
            via_parent: None,
        } => Execution::Herdr(endpoint),
        PolicyHost::Tmux => Execution::Tmux,
        PolicyHost::Unknown(_) => Execution::Unknown,
        PolicyHost::Herdr { endpoint, .. } => {
            let judged = JUDGED.lock().unwrap_or_else(PoisonError::into_inner);
            match judged.get(&channel) {
                Some(true) => Execution::Herdr(endpoint),
                Some(false) => Execution::Tmux,
                None => Execution::Unknown,
            }
        }
    }
}

/// The host the next execution of `channel` runs on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NextHost {
    Herdr,
    Tmux,
}

impl NextHost {
    pub(crate) fn is_herdr(self) -> bool {
        self == Self::Herdr
    }
}

/// The cached judgement used by synchronous readers. A thread under a Herdr parent keeps Herdr
/// when its last judged execution matches that endpoint.
pub(crate) fn next_host(channel: u64, execution: &Execution) -> NextHost {
    super::thread_launch::cached_host(parent_policy(channel), execution)
}

/// [`next_host`] over the execution this process last judged.
pub(crate) fn next_host_cached(channel: u64) -> NextHost {
    next_host(channel, &current_execution_cached(channel))
}

/// Whether the next execution of `channel` runs on Herdr, by [`next_host_cached`].
pub fn next_is_herdr(channel: u64) -> bool {
    next_host_cached(channel).is_herdr()
}

/// Whether the execution a synchronous reader acts on runs on Herdr.
pub fn runs_herdr(channel: u64) -> bool {
    current_execution_cached(channel).is_herdr()
}
