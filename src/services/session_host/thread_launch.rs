//! Selects the next host from a thread's checked policy and execution observations.

use super::host_decision::HoldReason;
use super::thread_host::{Execution, NextHost, PolicyHost, parent_policy};
use super::{HostPresence, HostSessionRef, InteractiveSessionHost, TmuxHost, herdr_endpoints};
use crate::config::session_hosts::ChannelEndpoint;
use crate::db::dispatched_sessions::hosted_execution::{
    HostedExecution, HostedObservation, HostedRecord, HostedState,
};
use crate::domain::session_identity::tmux_name_from_session_key;
use crate::services::provider::ProviderKind;
use crate::services::turn_host::{
    expected_owner, is_live_thread_endpoint, returned, thread_location_matches,
};

const FRESH_FOLLOWS_PARENT: bool = false;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HerdrLaunchKind {
    /// Start a new hosted execution, including a successor to a Retired execution.
    Fresh,
    /// Reuse the execution selected by its Bound row.
    Bound,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ThreadLaunch {
    Herdr {
        endpoint: ChannelEndpoint,
        kind: HerdrLaunchKind,
    },
    Tmux,
    Hold(HoldReason),
}

/// The checked channel policy, resolved session key and single-row snapshot for a launch.
pub struct ThreadLaunchFacts<'a> {
    policy: PolicyHost,
    channel: u64,
    session_key: &'a str,
    row: &'a Result<Option<HostedObservation>, String>,
}

impl<'a> ThreadLaunchFacts<'a> {
    /// Use the resolved row key when present and the planned launch key for a rowless session.
    pub fn from_observation(
        channel: u64,
        session_key: &'a str,
        row: &'a Result<Option<HostedObservation>, String>,
    ) -> Self {
        Self {
            policy: parent_policy(channel),
            channel,
            session_key,
            row,
        }
    }

    /// Read the selected host's presence evidence and decide without acquiring a launch permit.
    pub fn judge(&self, provider: &ProviderKind) -> ThreadLaunch {
        self.judge_with_fresh_policy(provider, FRESH_FOLLOWS_PARENT)
    }

    pub(super) fn judge_with_fresh_policy(
        &self,
        provider: &ProviderKind,
        fresh_follows_parent: bool,
    ) -> ThreadLaunch {
        let endpoint = match &self.policy {
            PolicyHost::Tmux => return ThreadLaunch::Tmux,
            PolicyHost::Unknown(_) => return ThreadLaunch::Hold(HoldReason::RelationUnresolved),
            PolicyHost::Herdr {
                endpoint,
                via_parent: None,
            } => return herdr(endpoint, self.configured_launch_kind(provider, endpoint)),
            PolicyHost::Herdr { endpoint, .. } => endpoint,
        };
        let follows_parent = fresh_follows_parent && *provider == ProviderKind::Claude;
        let observed = match self.row {
            Ok(row) => row.as_ref(),
            Err(detail) => return hold(detail.clone()),
        };
        let selector_is_tmux = match observed.map(|row| &row.record) {
            None => false,
            Some(HostedRecord::Legacy) => true,
            Some(HostedRecord::Unknown(_)) => return hold("hosted execution record is unreadable"),
            Some(HostedRecord::Known(record)) => match record.state {
                HostedState::Pending => return hold("hosted row is not this thread's pane"),
                HostedState::Bound => {
                    if !self.matches_bound(provider, endpoint) {
                        return hold("hosted row is not this thread's pane");
                    }
                    return if follows_parent {
                        observe_bound(endpoint, record)
                    } else {
                        herdr(endpoint, HerdrLaunchKind::Bound)
                    };
                }
                HostedState::Retired if follows_parent => {
                    if expected_owner(provider, self.channel, Some(self.session_key)).as_ref()
                        != Some(&record.owner)
                        || record
                            .location
                            .as_ref()
                            .is_some_and(|location| !thread_location_matches(location, endpoint))
                    {
                        return hold("Retired row is not this thread's execution");
                    }
                    // A completed return can leave the Retired row with a tmux selector.
                    cfg!(unix) && returned(&record.owner.logical_key, &record.execution_nonce)
                }
                HostedState::Retired => false,
            },
        };
        let has_tmux_selector = if follows_parent && selector_is_tmux {
            let Some(selector) = observed.and_then(HostedObservation::claude_session_id) else {
                return hold("tmux selector was not queried");
            };
            selector.is_some_and(|id| !id.trim().is_empty())
        } else {
            false
        };

        let Some(name) = tmux_name_from_session_key(self.session_key) else {
            return hold("session key names no tmux session");
        };
        match TmuxHost.presence(HostSessionRef::tmux(&name)) {
            HostPresence::ProbeFailed => hold("tmux probe failed"),
            HostPresence::Missing if follows_parent && !has_tmux_selector => {
                herdr(endpoint, HerdrLaunchKind::Fresh)
            }
            HostPresence::Present | HostPresence::Missing => ThreadLaunch::Tmux,
        }
    }

    fn configured_launch_kind(
        &self,
        provider: &ProviderKind,
        endpoint: &ChannelEndpoint,
    ) -> HerdrLaunchKind {
        if self.matches_bound(provider, endpoint) {
            HerdrLaunchKind::Bound
        } else {
            HerdrLaunchKind::Fresh
        }
    }

    fn matches_bound(&self, provider: &ProviderKind, endpoint: &ChannelEndpoint) -> bool {
        is_live_thread_endpoint(
            self.channel,
            provider,
            Some(self.session_key),
            self.row,
            endpoint,
        )
    }
}

fn observe_bound(endpoint: &ChannelEndpoint, record: &HostedExecution) -> ThreadLaunch {
    let Some((host, location)) = herdr_endpoints()
        .host_for_execution(record)
        .zip(record.location.as_ref())
    else {
        return hold("Bound Herdr endpoint is unavailable");
    };
    match host.presence(HostSessionRef::herdr_pane(&location.pane_id)) {
        HostPresence::Present => herdr(endpoint, HerdrLaunchKind::Bound),
        HostPresence::Missing => hold("Bound Herdr pane is missing"),
        HostPresence::ProbeFailed => hold("Herdr pane probe failed"),
    }
}

fn herdr(endpoint: &ChannelEndpoint, kind: HerdrLaunchKind) -> ThreadLaunch {
    ThreadLaunch::Herdr {
        endpoint: endpoint.clone(),
        kind,
    }
}

fn hold(detail: impl Into<String>) -> ThreadLaunch {
    ThreadLaunch::Hold(HoldReason::Execution(detail.into()))
}

/// Existing synchronous consumers have only the cached execution and a two-way result.
pub(super) fn cached_host(policy: PolicyHost, execution: &Execution) -> NextHost {
    match (policy, execution) {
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
