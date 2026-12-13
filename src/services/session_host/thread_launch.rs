//! Selects the next host from a thread's checked policy and execution observations.

use super::host_decision::{HoldReason, tmux_presence};
use super::thread_host::{Execution, NextHost, PolicyHost, parent_policy};
use super::{HostPresence, herdr_endpoints};
use crate::config::session_hosts::ChannelEndpoint;
use crate::db::dispatched_sessions::hosted_execution::{
    HostedExecution, HostedObservation, HostedRecord, HostedState,
};
use crate::domain::session_identity::tmux_name_from_session_key;
use crate::services::herdr_launch::{HERDR_NOT_ADMITTED, TmuxCreatePermit};
use crate::services::provider::ProviderKind;
use crate::services::turn_host::{
    expected_owner, is_live_thread_endpoint, read_row, returned, thread_location_matches,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HerdrLaunchKind {
    /// A new execution, including a successor to a Retired execution.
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

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ThreadLaunchQuery {
    Turn,
    Command,
    Input,
    Bootstrap,
}

pub struct ThreadLaunchFacts<'a> {
    query: ThreadLaunchQuery,
    policy: PolicyHost,
    channel: u64,
    session_key: Option<&'a str>,
    row: Option<&'a Result<Option<HostedObservation>, String>>,
}

impl<'a> ThreadLaunchFacts<'a> {
    pub(crate) fn new(channel: u64, query: ThreadLaunchQuery) -> Self {
        Self {
            query,
            policy: parent_policy(channel),
            channel,
            session_key: None,
            row: None,
        }
    }

    pub(crate) fn with_observation(
        mut self,
        session_key: Option<&'a str>,
        row: &'a Result<Option<HostedObservation>, String>,
    ) -> Self {
        self.session_key = session_key;
        self.row = Some(row);
        self
    }

    pub(crate) fn needs_turn_key(&self) -> bool {
        !matches!(self.policy, PolicyHost::Tmux)
    }

    pub(crate) fn preflight(&self, provider: Option<&ProviderKind>) -> Option<ThreadLaunch> {
        self.judge_policy(provider, false).ok()
    }

    fn judge_policy(
        &self,
        provider: Option<&ProviderKind>,
        follows_parent: bool,
    ) -> Result<ThreadLaunch, &ChannelEndpoint> {
        match &self.policy {
            PolicyHost::Tmux => Ok(ThreadLaunch::Tmux),
            PolicyHost::Unknown(_)
                if self.query == ThreadLaunchQuery::Bootstrap
                    || (self.query == ThreadLaunchQuery::Turn && !follows_parent) =>
            {
                Ok(ThreadLaunch::Tmux)
            }
            PolicyHost::Unknown(_) => Ok(ThreadLaunch::Hold(HoldReason::RelationUnresolved)),
            PolicyHost::Herdr {
                endpoint,
                via_parent: None,
            } => {
                let kind =
                    if provider.is_some_and(|provider| self.matches_bound(provider, endpoint)) {
                        HerdrLaunchKind::Bound
                    } else {
                        HerdrLaunchKind::Fresh
                    };
                Ok(herdr(endpoint, kind))
            }
            PolicyHost::Herdr { .. }
                if self.query == ThreadLaunchQuery::Bootstrap && !follows_parent =>
            {
                Ok(ThreadLaunch::Tmux)
            }
            PolicyHost::Herdr { endpoint, .. } => Err(endpoint),
        }
    }

    pub fn judge(&self, provider: &ProviderKind) -> ThreadLaunch {
        self.judge_with_fresh_policy(provider, false)
    }

    pub(super) fn judge_with_fresh_policy(
        &self,
        provider: &ProviderKind,
        fresh_follows_parent: bool,
    ) -> ThreadLaunch {
        let follows_parent = fresh_follows_parent && *provider == ProviderKind::Claude;
        let endpoint = match self.judge_policy(Some(provider), follows_parent) {
            Ok(decided) => return decided,
            Err(endpoint) => endpoint,
        };
        let observed = match self.row {
            Some(Ok(row)) => row.as_ref(),
            Some(Err(detail)) => return hold(detail.clone()),
            None => return hold("no hosted execution observation"),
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
                    if expected_owner(provider, self.channel, self.session_key).as_ref()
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

        if !follows_parent && self.query != ThreadLaunchQuery::Command {
            return ThreadLaunch::Tmux;
        }
        let Some(key) = self.session_key else {
            return if follows_parent {
                hold("no planned session key")
            } else {
                ThreadLaunch::Tmux
            };
        };
        let Some(name) = tmux_name_from_session_key(key) else {
            return hold("session key names no tmux session");
        };
        match tmux_presence(&name) {
            HostPresence::ProbeFailed => hold("tmux probe failed"),
            HostPresence::Missing if follows_parent && !has_tmux_selector => {
                herdr(endpoint, HerdrLaunchKind::Fresh)
            }
            HostPresence::Present | HostPresence::Missing => ThreadLaunch::Tmux,
        }
    }

    fn matches_bound(&self, provider: &ProviderKind, endpoint: &ChannelEndpoint) -> bool {
        self.row.is_some_and(|row| {
            is_live_thread_endpoint(self.channel, provider, self.session_key, row, endpoint)
        })
    }
}

fn observe_bound(endpoint: &ChannelEndpoint, record: &HostedExecution) -> ThreadLaunch {
    match herdr_endpoints().execution_presence(record) {
        Some(HostPresence::Present) => herdr(endpoint, HerdrLaunchKind::Bound),
        Some(HostPresence::Missing) => hold("Bound Herdr pane is missing"),
        Some(HostPresence::ProbeFailed) => hold("Herdr pane probe failed"),
        None => hold("Bound Herdr endpoint is unavailable"),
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

/// The existing decision for consumers with a cached execution and a two-way result.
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

impl ThreadLaunch {
    pub fn tmux_create_permit(
        &self,
        channel_id: Option<u64>,
        provider: ProviderKind,
    ) -> Result<TmuxCreatePermit, &'static str> {
        match self {
            Self::Tmux => Ok(TmuxCreatePermit::granted(channel_id, provider)),
            Self::Herdr { .. } | Self::Hold(_) => Err(HERDR_NOT_ADMITTED),
        }
    }
}

pub fn policy_tmux_create_permit(
    channel_id: Option<u64>,
    provider: ProviderKind,
) -> Result<TmuxCreatePermit, &'static str> {
    let Some(channel) = channel_id else {
        return Ok(TmuxCreatePermit::granted(None, provider));
    };
    match parent_policy(channel) {
        PolicyHost::Tmux => Ok(TmuxCreatePermit::granted(Some(channel), provider)),
        PolicyHost::Herdr { .. } | PolicyHost::Unknown(_) => Err(HERDR_NOT_ADMITTED),
    }
}

pub fn require_tmux_create_permit(
    carried: Option<Option<&TmuxCreatePermit>>,
    channel_id: Option<u64>,
    provider: ProviderKind,
) -> Result<TmuxCreatePermit, &'static str> {
    match carried {
        Some(permit) => permit
            .filter(|permit| permit.admits(channel_id, &provider))
            .cloned()
            .ok_or(HERDR_NOT_ADMITTED),
        None => policy_tmux_create_permit(channel_id, provider),
    }
}

pub async fn turn_tmux_create_permit(
    pool: Option<&sqlx::PgPool>,
    provider: &ProviderKind,
    channel_id: u64,
    session_key: Option<&str>,
) -> Option<TmuxCreatePermit> {
    let facts = ThreadLaunchFacts::new(channel_id, ThreadLaunchQuery::Turn);
    let row = match &facts.policy {
        PolicyHost::Herdr {
            via_parent: Some(_),
            ..
        } => read_row(pool, session_key).await,
        PolicyHost::Tmux => Ok(None),
        _ => return None,
    };
    facts
        .with_observation(session_key, &row)
        .judge(provider)
        .tmux_create_permit(Some(channel_id), provider.clone())
        .ok()
}
