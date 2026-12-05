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
    expected_owner, is_live_thread_endpoint, thread_location_matches,
};

const FRESH_FOLLOWS_PARENT: bool = false;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HerdrLaunchKind {
    /// Start a new hosted execution, including a successor to a Retired execution.
    Fresh,
    /// Use the existing, observed Bound pane.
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
        let (endpoint, via_parent) = match &self.policy {
            PolicyHost::Tmux => return ThreadLaunch::Tmux,
            PolicyHost::Unknown(_) => return ThreadLaunch::Hold(HoldReason::RelationUnresolved),
            PolicyHost::Herdr {
                endpoint,
                via_parent,
            } => (endpoint, via_parent),
        };
        let observed = match self.row {
            Ok(row) => row.as_ref(),
            Err(detail) => return hold(detail.clone()),
        };
        let has_tmux_selector = match observed.map(|row| &row.record) {
            None => false,
            Some(HostedRecord::Legacy) => {
                let Some(selector) = observed.and_then(HostedObservation::claude_session_id) else {
                    return hold("tmux selector was not queried");
                };
                selector.is_some_and(|id| !id.trim().is_empty())
            }
            Some(HostedRecord::Unknown(_)) => return hold("hosted execution record is unreadable"),
            Some(HostedRecord::Known(record)) => match record.state {
                HostedState::Pending => return hold("Herdr execution is pending"),
                HostedState::Bound => return self.bound(provider, endpoint, record),
                HostedState::Retired => {
                    if expected_owner(provider, self.channel, Some(self.session_key)).as_ref()
                        != Some(&record.owner)
                        || record
                            .location
                            .as_ref()
                            .is_some_and(|location| !thread_location_matches(location, endpoint))
                    {
                        return hold("Retired row is not this thread's execution");
                    }
                    // The selector on this row is a native Herdr ID.
                    false
                }
            },
        };

        let Some(name) = tmux_name_from_session_key(self.session_key) else {
            return hold("session key names no tmux session");
        };
        let follows_parent = fresh_follows_parent && *provider == ProviderKind::Claude;
        match TmuxHost.presence(HostSessionRef::tmux(&name)) {
            HostPresence::ProbeFailed => hold("tmux probe failed"),
            HostPresence::Missing
                if !has_tmux_selector && (via_parent.is_none() || follows_parent) =>
            {
                ThreadLaunch::Herdr {
                    endpoint: endpoint.clone(),
                    kind: HerdrLaunchKind::Fresh,
                }
            }
            HostPresence::Present | HostPresence::Missing => ThreadLaunch::Tmux,
        }
    }

    fn bound(
        &self,
        provider: &ProviderKind,
        endpoint: &ChannelEndpoint,
        record: &HostedExecution,
    ) -> ThreadLaunch {
        if !is_live_thread_endpoint(
            self.channel,
            provider,
            Some(self.session_key),
            self.row,
            endpoint,
        ) {
            return hold("Bound row is not this thread's pane");
        }
        let Some((host, location)) = herdr_endpoints()
            .host_for_execution(record)
            .zip(record.location.as_ref())
        else {
            return hold("Bound Herdr endpoint is unavailable");
        };
        match host.presence(HostSessionRef::herdr_pane(&location.pane_id)) {
            HostPresence::Present => ThreadLaunch::Herdr {
                endpoint: endpoint.clone(),
                kind: HerdrLaunchKind::Bound,
            },
            HostPresence::Missing => hold("Bound Herdr pane is missing"),
            HostPresence::ProbeFailed => hold("Herdr pane probe failed"),
        }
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
