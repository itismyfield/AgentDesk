//! A thread's host, judged as two separate facts: the parent's policy for its next execution, and
//! the execution this process last judged for it. The raw boot `session_hosts` read is unchanged.

use crate::services::provider::ProviderKind;
use std::collections::HashMap;
use std::sync::LazyLock;
use std::sync::{Mutex, PoisonError};

use super::surface_policy::{Relation, relation};
use crate::config::session_hosts::boot::{ChannelEndpoint, herdr_endpoint};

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
    let boot = |channel: u64| herdr_endpoint(channel);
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

#[cfg(unix)]
pub(crate) fn local_child_executor(channel: u64) -> Option<String> {
    let PolicyHost::Herdr {
        endpoint,
        via_parent: Some(_),
    } = parent_policy(channel)
    else {
        return None;
    };
    crate::config::session_hosts::boot::local_node().filter(|node| *node == endpoint.execution_node)
}

pub fn herdr_parent(channel: u64) -> Result<Option<u64>, &'static str> {
    match parent_policy(channel) {
        PolicyHost::Herdr { via_parent, .. } => Ok(via_parent),
        PolicyHost::Tmux => Ok(None),
        PolicyHost::Unknown(reason) => Err(reason),
    }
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
static JUDGED: LazyLock<Mutex<HashMap<(u64, ProviderKind), Judgement>>> =
    LazyLock::new(Default::default);

enum Judgement {
    Selected(bool),
    Reconnected(ReattachRoute),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReattachRoute {
    pub endpoint: ChannelEndpoint,
    parent: Option<u64>,
}

pub fn reattach_route(channel: u64) -> Option<ReattachRoute> {
    match parent_policy(channel) {
        PolicyHost::Herdr {
            endpoint,
            via_parent,
        } => Some(ReattachRoute {
            endpoint,
            parent: via_parent,
        }),
        PolicyHost::Tmux | PolicyHost::Unknown(_) => None,
    }
}

pub fn reattach_route_is_current(
    channel: u64,
    provider: &ProviderKind,
    expected: &ReattachRoute,
) -> bool {
    reattach_route(channel).as_ref() == Some(expected)
        && (expected.parent.is_none()
            || !matches!(
                JUDGED
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .get(&(channel, provider.clone())),
                Some(Judgement::Selected(false))
            ))
}

pub fn record_reconnected(channel: u64, provider: &ProviderKind, expected: ReattachRoute) -> bool {
    if reattach_route(channel).as_ref() != Some(&expected) {
        return false;
    }
    if expected.parent.is_none() {
        return true;
    }
    let mut judged = JUDGED.lock().unwrap_or_else(PoisonError::into_inner);
    if matches!(
        judged.get(&(channel, provider.clone())),
        Some(Judgement::Selected(false))
    ) {
        return false;
    }
    judged.insert(
        (channel, provider.clone()),
        Judgement::Reconnected(expected),
    );
    true
}

/// Records the turn host's final judgement of a thread; `None` (refused or returning) forgets it.
pub fn record_judged(channel: u64, provider: &ProviderKind, herdr: Option<bool>) {
    if !matches!(relation(channel), Relation::Child { .. }) {
        return;
    }
    let mut judged = JUDGED.lock().unwrap_or_else(PoisonError::into_inner);
    match herdr {
        Some(herdr) => judged.insert((channel, provider.clone()), Judgement::Selected(herdr)),
        None => judged.remove(&(channel, provider.clone())),
    };
}

/// A channel's own boot entry is its host until restart. A thread under a Herdr parent reads what
/// the turn host last judged for it in this process, and nothing judged is `Unknown`.
pub fn current_execution_cached(channel: u64) -> Execution {
    let claude = execution_for(channel, &ProviderKind::Claude);
    let codex = execution_for(channel, &ProviderKind::Codex);
    match (claude, codex) {
        (Execution::Unknown, other) | (other, Execution::Unknown) => other,
        (herdr @ Execution::Herdr(_), _) | (_, herdr @ Execution::Herdr(_)) => herdr,
        _ => Execution::Tmux,
    }
}

pub fn execution_for(channel: u64, provider: &ProviderKind) -> Execution {
    match parent_policy(channel) {
        PolicyHost::Herdr {
            endpoint,
            via_parent: None,
        } => Execution::Herdr(endpoint),
        PolicyHost::Tmux => Execution::Tmux,
        PolicyHost::Unknown(_) => Execution::Unknown,
        PolicyHost::Herdr {
            endpoint,
            via_parent: Some(current_parent),
        } => {
            let judged = JUDGED.lock().unwrap_or_else(PoisonError::into_inner);
            match judged.get(&(channel, provider.clone())) {
                Some(Judgement::Selected(true)) => Execution::Herdr(endpoint),
                Some(Judgement::Selected(false)) => Execution::Tmux,
                Some(Judgement::Reconnected(route))
                    if route.parent == Some(current_parent) && route.endpoint == endpoint =>
                {
                    Execution::Herdr(endpoint)
                }
                _ => Execution::Unknown,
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
    match (parent_policy(channel), execution) {
        (
            PolicyHost::Herdr {
                via_parent: None, ..
            },
            _,
        ) => NextHost::Herdr,
        (PolicyHost::Herdr { endpoint, .. }, Execution::Herdr(at)) if endpoint == *at => {
            NextHost::Herdr
        }
        _ => NextHost::Tmux,
    }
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
