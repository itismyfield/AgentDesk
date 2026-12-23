//! Selects the next host from a thread's checked policy and execution observations.

use super::host_decision::HoldReason;
use super::thread_host::{PolicyHost, parent_policy};
use super::{HostPresence, herdr_endpoints};
use crate::config::session_hosts::ChannelEndpoint;
use crate::db::dispatched_sessions::hosted_execution::{
    HostedExecution, HostedObservation, HostedRecord, HostedState,
};
use crate::domain::host_observation::HostKind;
use crate::services::provider::ProviderKind;
use crate::services::turn_host::{expected_owner, is_live_thread_endpoint};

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
    Hosted {
        endpoint: ChannelEndpoint,
        kind: HerdrLaunchKind,
    },
    Unconfigured,
    Hold(HoldReason),
}

pub struct ThreadLaunchFacts<'a> {
    policy: PolicyHost,
    channel: u64,
    session_key: Option<&'a str>,
    row: Option<&'a Result<Option<HostedObservation>, String>>,
}

impl<'a> ThreadLaunchFacts<'a> {
    pub(crate) fn new(channel: u64) -> Self {
        Self {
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

    pub(crate) fn preflight(&self, provider: Option<&ProviderKind>) -> Option<ThreadLaunch> {
        self.judge_policy(provider).ok()
    }

    pub(super) fn judge_policy(
        &self,
        provider: Option<&ProviderKind>,
    ) -> Result<ThreadLaunch, &ChannelEndpoint> {
        match &self.policy {
            PolicyHost::Unconfigured => Ok(ThreadLaunch::Unconfigured),
            PolicyHost::Unknown(_) => Ok(ThreadLaunch::Hold(HoldReason::RelationUnresolved)),
            PolicyHost::Hosted {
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
            PolicyHost::Hosted { endpoint, .. } => Err(endpoint),
        }
    }

    pub fn judge(&self, provider: &ProviderKind) -> ThreadLaunch {
        let endpoint = match self.judge_policy(Some(provider)) {
            Ok(decided) => return decided,
            Err(endpoint) => endpoint,
        };
        let observed = match self.row {
            Some(Ok(row)) => row.as_ref(),
            Some(Err(detail)) => return hold(detail.clone()),
            None => return hold("no hosted execution observation"),
        };
        let external = match observed.map(|row| &row.record) {
            Some(HostedRecord::Known(record)) => record.external().is_some(),
            _ => super::adopted::by_channel(self.channel).is_some(),
        };
        if external
            && !observed.is_some_and(|row| {
                matches!(&row.record, HostedRecord::Known(record) if record.state == HostedState::Bound)
            })
        {
            return hold("external_owned");
        }
        match observed.map(|row| &row.record) {
            None | Some(HostedRecord::Legacy) => {}
            Some(HostedRecord::Unknown(_)) => return hold("hosted execution record is unreadable"),
            Some(HostedRecord::Known(record)) => {
                if record.state == HostedState::Bound {
                    return if self.matches_bound(provider, endpoint) {
                        observe_bound(endpoint, record)
                    } else {
                        hold("hosted row is not this thread's pane")
                    };
                }
                if expected_owner(provider, self.channel, self.session_key).as_ref()
                    != Some(&record.owner)
                    || !record.ended_on_another_host(endpoint.host)
                        && record
                            .location
                            .as_ref()
                            .is_some_and(|at| !at.is_at(endpoint))
                {
                    return hold("hosted row is not this thread's execution");
                }
                if record.state == HostedState::Pending {
                    return herdr(endpoint, HerdrLaunchKind::Fresh);
                }
            }
        }
        match provider {
            ProviderKind::Claude | ProviderKind::Codex | ProviderKind::Antigravity => {
                herdr(endpoint, HerdrLaunchKind::ChildFresh)
            }
            ProviderKind::Unsupported(_) => hold("unsupported thread provider"),
        }
    }

    fn matches_bound(&self, provider: &ProviderKind, endpoint: &ChannelEndpoint) -> bool {
        self.row.is_some_and(|row| {
            is_live_thread_endpoint(self.channel, provider, self.session_key, row, endpoint)
        })
    }
}

/// A session core's own turn reads whether the execution lives and relaunches a dead one.
fn observe_bound(endpoint: &ChannelEndpoint, record: &HostedExecution) -> ThreadLaunch {
    if endpoint.host != HostKind::Herdr {
        return herdr(endpoint, HerdrLaunchKind::Bound);
    }
    match herdr_endpoints().execution_presence(record) {
        Some(HostPresence::Present) => herdr(endpoint, HerdrLaunchKind::Bound),
        Some(HostPresence::Missing) => hold("Bound Herdr pane is missing"),
        Some(HostPresence::ProbeFailed) => hold("Herdr pane probe failed"),
        None => hold("Bound Herdr endpoint is unavailable"),
    }
}

fn herdr(endpoint: &ChannelEndpoint, kind: HerdrLaunchKind) -> ThreadLaunch {
    ThreadLaunch::Hosted {
        endpoint: endpoint.clone(),
        kind,
    }
}

fn hold(detail: impl Into<String>) -> ThreadLaunch {
    ThreadLaunch::Hold(HoldReason::Execution(detail.into()))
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
                PolicyHost::Hosted {
                    via_parent: Some(_),
                    ..
                }
            )
    }

    pub fn codex_child(
        &self,
        channel: u64,
        key: Option<&str>,
        owner: &crate::db::dispatched_sessions::hosted_execution::HostedOwner,
    ) -> Result<Option<crate::services::herdr_launch::ChildLaunchPlan>, String> {
        use crate::services::herdr_launch::{ChildLaunchPlan, o_writer_ready};
        self.child_for_execution(&ProviderKind::Codex, channel, key, owner, |parent, read| {
            ChildLaunchPlan::issue(
                owner,
                &self.endpoint,
                parent,
                read,
                None,
                |_| None,
                o_writer_ready,
            )
        })
    }
    pub(crate) fn child_for_execution(
        &self,
        provider: &ProviderKind,
        channel: u64,
        key: Option<&str>,
        owner: &crate::db::dispatched_sessions::hosted_execution::HostedOwner,
        issue: impl FnOnce(
            u64,
            &Result<Option<HostedObservation>, String>,
        ) -> Result<crate::services::herdr_launch::ChildLaunchPlan, String>,
    ) -> Result<Option<crate::services::herdr_launch::ChildLaunchPlan>, String> {
        let read = Ok(self.row.clone());
        let facts = ThreadLaunchFacts::new(channel).with_observation(key, &read);
        let parent = match &facts.policy {
            PolicyHost::Hosted {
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
            || expected_owner(provider, channel, key).as_ref() != Some(owner)
            || !matches!(
                facts.judge(provider),
                ThreadLaunch::Hosted {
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
