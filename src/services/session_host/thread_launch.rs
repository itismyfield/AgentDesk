//! Selects the next host from a thread's checked policy and execution observations.

use super::host_decision::{HoldReason, tmux_presence};
use super::thread_host::{Execution, NextHost, PolicyHost, parent_policy};
use super::{HostPresence, herdr_endpoints};
use crate::config::session_hosts::ChannelEndpoint;
use crate::db::dispatched_sessions::hosted_execution::{
    HostedExecution, HostedObservation, HostedRecord, HostedState,
};
use crate::domain::session_identity::tmux_name_from_session_key;
use crate::services::herdr_launch::TmuxCreatePermit;
use crate::services::provider::ProviderKind;
use crate::services::turn_host::{
    expected_owner, is_live_thread_endpoint, returned, thread_location_matches,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HerdrLaunchKind {
    /// A new execution, including a successor to a Retired execution.
    Fresh,
    ChildFresh,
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

impl ThreadLaunch {
    fn tmux_create_permit(self, channel: u64, provider: &ProviderKind) -> Option<TmuxCreatePermit> {
        match self {
            Self::Tmux => Some(TmuxCreatePermit::issued(Some(channel), provider.clone())),
            Self::Herdr { .. } | Self::Hold(_) => None,
        }
    }
}

pub async fn turn_tmux_create_permit(
    pool: Option<&sqlx::PgPool>,
    provider: &ProviderKind,
    channel: u64,
    session_key: Option<&str>,
) -> Option<TmuxCreatePermit> {
    if !matches!(provider, ProviderKind::Claude | ProviderKind::Codex) {
        return None;
    }
    let facts = ThreadLaunchFacts::new(channel, ThreadLaunchQuery::Turn);
    let launch = match facts.preflight(Some(provider)) {
        Some(launch) => launch,
        None => {
            let row = crate::services::turn_host::read_row(pool, session_key).await;
            facts.with_observation(session_key, &row).judge(provider)
        }
    };
    launch.tmux_create_permit(channel, provider)
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ThreadLaunchQuery {
    Turn,
    Command,
    Input,
    Bootstrap,
}

pub fn thread_fresh_enabled() -> bool {
    crate::config_live_reload::current()
        .is_some_and(|config| config.runtime.herdr_thread_fresh_enabled == Some(true))
        && crate::services::turn_host::herdr_turn_switched_on()
}

pub struct ThreadLaunchFacts<'a> {
    query: ThreadLaunchQuery,
    policy: PolicyHost,
    fresh_enabled: bool,
    channel: u64,
    session_key: Option<&'a str>,
    row: Option<&'a Result<Option<HostedObservation>, String>>,
}

impl<'a> ThreadLaunchFacts<'a> {
    pub(crate) fn new(channel: u64, query: ThreadLaunchQuery) -> Self {
        Self {
            query,
            policy: parent_policy(channel),
            fresh_enabled: thread_fresh_enabled(),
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
        let follows_parent = self.fresh_enabled && provider == Some(&ProviderKind::Claude);
        self.judge_policy(provider, follows_parent).ok()
    }

    fn judge_policy(
        &self,
        provider: Option<&ProviderKind>,
        follows_parent: bool,
    ) -> Result<ThreadLaunch, &ChannelEndpoint> {
        match &self.policy {
            PolicyHost::Tmux => Ok(ThreadLaunch::Tmux),
            PolicyHost::Unknown(_)
                if !follows_parent
                    && matches!(
                        self.query,
                        ThreadLaunchQuery::Bootstrap | ThreadLaunchQuery::Turn
                    ) =>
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
        if self.fresh_enabled {
            return self.judge_with_fresh_policy(provider, true);
        }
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
                herdr(endpoint, HerdrLaunchKind::ChildFresh)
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

#[cfg(unix)]
impl crate::services::turn_host::HerdrTurnPlan {
    fn fresh_predecessor(&self) -> bool {
        match self.row.as_ref().map(|row| &row.record) {
            None | Some(HostedRecord::Legacy) => true,
            Some(HostedRecord::Known(record)) => record.state == HostedState::Retired,
            _ => false,
        }
    }

    pub fn child_fresh(&self, channel: u64) -> bool {
        self.fresh_predecessor()
            && matches!(
                parent_policy(channel),
                PolicyHost::Herdr {
                    via_parent: Some(_),
                    ..
                }
            )
    }

    pub(crate) fn child_for_execution(
        &self,
        channel: u64,
        key: Option<&str>,
        owner: &crate::db::dispatched_sessions::hosted_execution::HostedOwner,
        issue: impl FnOnce(
            u64,
            &Result<Option<HostedObservation>, String>,
        ) -> Result<crate::services::herdr_launch::ChildLaunchPlan, String>,
    ) -> Result<Option<crate::services::herdr_launch::ChildLaunchPlan>, String> {
        let read = Ok(self.row.clone());
        let facts =
            ThreadLaunchFacts::new(channel, ThreadLaunchQuery::Turn).with_observation(key, &read);
        let parent = match &facts.policy {
            PolicyHost::Herdr {
                endpoint,
                via_parent,
            } if crate::services::turn_host::launch_endpoint(endpoint.clone()) == self.endpoint => {
                let Some(parent) = via_parent else {
                    return Ok(None);
                };
                *parent
            }
            _ => return Err("child route changed before execution".into()),
        };
        if !self.fresh_predecessor() {
            return Ok(None);
        }
        if self.bootstrap
            || expected_owner(&ProviderKind::Claude, channel, key).as_ref() != Some(owner)
            || !matches!(
                facts.judge(&ProviderKind::Claude),
                ThreadLaunch::Herdr {
                    kind: HerdrLaunchKind::ChildFresh,
                    ..
                }
            )
        {
            return Err("no fresh child launch authority".into());
        }
        issue(parent, &read).map(Some)
    }
}
