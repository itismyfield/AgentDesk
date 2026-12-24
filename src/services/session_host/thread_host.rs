//! A thread's host, judged as two separate facts: the parent's policy for its next execution, and
//! the execution this process last judged for it. The raw boot `session_hosts` read is unchanged.

use crate::services::provider::ProviderKind;
use std::collections::HashMap;
use std::sync::LazyLock;
use std::sync::{Mutex, PoisonError};

use super::surface_policy::{Relation, relation};
use crate::config::session_hosts::boot::{
    ChannelEndpoint, core_endpoint, herdr_endpoint, local_cores, local_node,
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

/// The session cores `/terminal` moves channels to, and the hosts threads keep meanwhile.
#[derive(Default)]
struct Choices {
    saved: HashMap<u64, HostKind>,
    /// Moves whose new session is not bound yet.
    switching: HashMap<u64, HostKind>,
    /// Where each channel's live session was last read to run.
    live: HashMap<u64, HostKind>,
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

/// Notes which host runs `channel`'s live session, or that it has none.
pub fn note_live(channel: u64, host: Option<HostKind>) {
    let mut choices = choices();
    let live = &mut choices.live;
    match host {
        Some(host) => live.insert(channel, host),
        None => live.remove(&channel),
    };
}

/// A thread whose session lives stays where that runs, whatever its parent chose since.
fn chosen_host(channel: u64, parent: Option<u64>) -> Option<HostKind> {
    let choices = choices();
    let Choices {
        saved,
        switching,
        live,
    } = &*choices;
    let live = parent.and_then(|_| live.get(&channel));
    let own = switching.get(&channel).or(live);
    let inherited = || switching.get(&parent?).or_else(|| saved.get(&parent?));
    own.or_else(|| saved.get(&channel))
        .or_else(inherited)
        .copied()
}

/// The host of `channel`'s next execution: its `/terminal` choice, else its boot entry. A resolved
/// child without its own follows the parent's. Only the node running the channel reads the choice.
pub fn parent_policy(channel: u64) -> PolicyHost {
    if let Some((endpoint, parent)) = super::adopted::by_channel(channel).and_then(|record| {
        let parent = record.external()?.parent_channel_id.parse().ok()?;
        Some((super::adopted::endpoint(&record)?, parent))
    }) {
        return PolicyHost::Hosted {
            endpoint,
            via_parent: Some(parent),
        };
    }
    // The one raw boot read of this judgement.
    let boot = |channel: u64| core_endpoint(channel).or_else(|| herdr_endpoint(channel));
    let (configured, via_parent) = match boot(channel) {
        Some(endpoint) => (Some(endpoint), None),
        None => match relation(channel) {
            Relation::NotChild => (None, None),
            Relation::Unresolved => return PolicyHost::Unknown("thread parent unresolved"),
            Relation::Child { parent } => (boot(parent), Some(parent)),
        },
    };
    let node = configured.as_ref().map(|endpoint| &endpoint.execution_node);
    let runs_here = node.is_none_or(|node| local_node().as_ref() == Some(node));
    let chosen = chosen_host(channel, via_parent).filter(|_| runs_here);
    let mut endpoint = match (chosen, configured) {
        (None, None) => return PolicyHost::Unconfigured,
        (None, Some(endpoint)) => endpoint,
        (Some(host), Some(endpoint)) if endpoint.host == host => endpoint,
        (Some(host), _) => match local_cores().into_iter().find(|core| core.host == host) {
            Some(core) => core,
            None => return PolicyHost::Unknown("chosen session host is not on this node"),
        },
    };
    if endpoint.host != HostKind::Herdr {
        endpoint.herdr_session = build_hosted_session_name(channel);
    }
    PolicyHost::Hosted {
        endpoint,
        via_parent,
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
    local_node().filter(|node| *node == endpoint.execution_node)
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
