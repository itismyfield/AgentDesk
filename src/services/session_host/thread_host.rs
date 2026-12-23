//! A thread's host, judged as two separate facts: the parent's policy for its next execution, and
//! the execution this process last judged for it. The raw boot `session_hosts` read is unchanged.

use crate::services::provider::ProviderKind;
use std::collections::HashMap;
use std::sync::LazyLock;
use std::sync::{Mutex, PoisonError};

use super::surface_policy::{Relation, relation};
use crate::config::session_hosts::boot::{
    ChannelEndpoint, core_endpoint, herdr_endpoint, local_cores,
};
use crate::domain::host_observation::HostKind;
use crate::domain::provider::naming::build_hosted_session_name;

/// The host a channel's next new execution follows. It grants no execution.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PolicyHost {
    /// `via_parent` is `None` for the channel's own entry.
    Hosted {
        endpoint: ChannelEndpoint,
        via_parent: Option<u64>,
    },
    Unconfigured,
    /// An unresolved child: read as neither host.
    Unknown(&'static str),
}

/// The session cores `/terminal` moves channels to: the saved choices, and the switches whose new
/// session is not bound yet.
#[derive(Default)]
struct Choices {
    saved: HashMap<u64, HostKind>,
    switching: HashMap<u64, HostKind>,
}

static CHOICES: LazyLock<Mutex<Choices>> = LazyLock::new(Default::default);

fn choices() -> std::sync::MutexGuard<'static, Choices> {
    CHOICES.lock().unwrap_or_else(PoisonError::into_inner)
}

pub fn install_choices(saved: HashMap<u64, HostKind>) {
    choices().saved = saved;
}

/// Gives the channel's next execution to `host`, over the saved choice.
pub fn begin_switch(channel: u64, host: HostKind) {
    choices().switching.insert(channel, host);
}

/// The host a switch moves the channel to, until its session binds or fails.
pub fn switching(channel: u64) -> Option<HostKind> {
    choices().switching.get(&channel).copied()
}

/// Ends a switch; a `committed` one becomes the saved choice.
pub fn end_switch(channel: u64, committed: bool) {
    let mut choices = choices();
    if let Some(host) = choices.switching.remove(&channel)
        && committed
    {
        choices.saved.insert(channel, host);
    }
}

/// The endpoint of `channel`'s own entry: its `/terminal` choice, else its boot configuration.
fn own_endpoint(channel: u64) -> Option<Result<ChannelEndpoint, &'static str>> {
    let chosen = {
        let choices = choices();
        let switching = choices.switching.get(&channel);
        switching.or_else(|| choices.saved.get(&channel)).copied()
    };
    let Some(host) = chosen else {
        return core_endpoint(channel)
            .or_else(|| herdr_endpoint(channel))
            .map(Ok);
    };
    let mut cores = local_cores().into_iter();
    let core = cores.find(|core| core.host == host);
    Some(core.ok_or("chosen session host is not configured on this node"))
}

/// The own entry of `channel` itself, else of the parent a resolved child follows.
pub fn parent_policy(channel: u64) -> PolicyHost {
    let (own, via_parent) = match own_endpoint(channel) {
        Some(own) => (Some(own), None),
        None => match relation(channel) {
            Relation::NotChild => (None, None),
            Relation::Unresolved => return PolicyHost::Unknown("thread parent unresolved"),
            Relation::Child { parent } => (own_endpoint(parent), Some(parent)),
        },
    };
    match own {
        None => PolicyHost::Unconfigured,
        Some(Err(reason)) => PolicyHost::Unknown(reason),
        Some(Ok(mut endpoint)) => {
            if endpoint.host != HostKind::Herdr {
                endpoint.herdr_session = build_hosted_session_name(channel);
            }
            PolicyHost::Hosted {
                endpoint,
                via_parent,
            }
        }
    }
}

#[cfg(unix)]
pub(crate) fn local_child_executor(channel: u64) -> Option<String> {
    let PolicyHost::Hosted {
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
        PolicyHost::Hosted { via_parent, .. } => Ok(via_parent),
        PolicyHost::Unconfigured => Ok(None),
        PolicyHost::Unknown(reason) => Err(reason),
    }
}

/// The host of the execution a synchronous reader acts on now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Execution {
    Hosted(ChannelEndpoint),
    NonTerminal,
    /// Nothing was judged for a thread whose parent has a host, or its parent is unresolved.
    Unknown,
}

impl Execution {
    pub fn endpoint(self) -> Option<ChannelEndpoint> {
        match self {
            Self::Hosted(endpoint) => Some(endpoint),
            Self::NonTerminal | Self::Unknown => None,
        }
    }
}

static JUDGED: LazyLock<Mutex<HashMap<(u64, ProviderKind), ReattachRoute>>> =
    LazyLock::new(Default::default);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReattachRoute {
    pub endpoint: ChannelEndpoint,
    parent: Option<u64>,
}

pub fn reattach_route(channel: u64) -> Option<ReattachRoute> {
    match parent_policy(channel) {
        PolicyHost::Hosted {
            endpoint,
            via_parent,
        } => Some(ReattachRoute {
            endpoint,
            parent: via_parent,
        }),
        PolicyHost::Unconfigured | PolicyHost::Unknown(_) => None,
    }
}

pub fn reattach_route_is_current(
    channel: u64,
    _provider: &ProviderKind,
    expected: &ReattachRoute,
) -> bool {
    reattach_route(channel).as_ref() == Some(expected)
}

pub fn record_reconnected(channel: u64, provider: &ProviderKind, expected: ReattachRoute) -> bool {
    if reattach_route(channel).as_ref() != Some(&expected) {
        return false;
    }
    if expected.parent.is_none() {
        return true;
    }
    let mut judged = JUDGED.lock().unwrap_or_else(PoisonError::into_inner);
    judged.insert((channel, provider.clone()), expected);
    true
}

/// Records the turn host's final judgement of a thread; `None` (refused or returning) forgets it.
pub fn record_judged(channel: u64, provider: &ProviderKind, herdr: Option<bool>) {
    if !matches!(relation(channel), Relation::Child { .. }) {
        return;
    }
    let route = reattach_route(channel);
    let mut judged = JUDGED.lock().unwrap_or_else(PoisonError::into_inner);
    match (herdr, route) {
        (Some(true), Some(route)) => judged.insert((channel, provider.clone()), route),
        _ => judged.remove(&(channel, provider.clone())),
    };
}

/// A channel's own entry is its host. A thread under a hosted parent reads what the turn host last
/// judged for it in this process, and nothing judged is `Unknown`.
pub fn current_execution_cached(channel: u64) -> Execution {
    let claude = execution_for(channel, &ProviderKind::Claude);
    let codex = execution_for(channel, &ProviderKind::Codex);
    match (claude, codex) {
        (Execution::Unknown, other) | (other, Execution::Unknown) => other,
        (hosted @ Execution::Hosted(_), _) | (_, hosted @ Execution::Hosted(_)) => hosted,
        _ => Execution::NonTerminal,
    }
}

pub fn execution_for(channel: u64, provider: &ProviderKind) -> Execution {
    match parent_policy(channel) {
        PolicyHost::Hosted {
            endpoint,
            via_parent: None,
        } => Execution::Hosted(endpoint),
        PolicyHost::Unconfigured => Execution::NonTerminal,
        PolicyHost::Unknown(_) => Execution::Unknown,
        PolicyHost::Hosted {
            endpoint,
            via_parent: Some(current_parent),
        } => {
            let judged = JUDGED.lock().unwrap_or_else(PoisonError::into_inner);
            match judged.get(&(channel, provider.clone())) {
                Some(route)
                    if route.parent == Some(current_parent) && route.endpoint == endpoint =>
                {
                    Execution::Hosted(endpoint)
                }
                _ => Execution::Unknown,
            }
        }
    }
}
