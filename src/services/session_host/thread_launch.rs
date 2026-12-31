use super::host_decision::HoldReason;
use super::surface_policy::note_provider_live;
use super::terminal_choice::Mode;
use super::thread_host::{PolicyHost, parent_policy, parent_policy_for};
use crate::config::session_hosts::ChannelEndpoint;
use crate::db::dispatched_sessions::hosted_execution::{
    HostedExecution, HostedLaunch, HostedObservation, HostedRecord, HostedState,
};
use crate::domain::host_observation::HostKind;
use crate::domain::provider::ProviderKind;
use crate::services::turn_host::{RowRead, expected_owner, is_live_thread_endpoint};
#[cfg(unix)]
use crate::{
    db::dispatched_sessions::hosted_execution::HostedOwner,
    services::hosted_launch::{ChildLaunchPlan, HostedLaunchEndpoint},
    services::turn_host::launch_endpoint,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HostedLaunchKind {
    Fresh,
    ChildFresh,
    Bound,
}

#[derive(Debug)]
pub struct HostedTurnPlan {
    pub host: HostKind,
    pub endpoint: crate::services::hosted_launch::HostedLaunchEndpoint,
    pub row: Option<HostedObservation>,
    pub bootstrap: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ThreadLaunch {
    Hosted {
        endpoint: ChannelEndpoint,
        kind: HostedLaunchKind,
    },
    Unconfigured,
    Hold(HoldReason),
}

pub struct ThreadLaunchFacts<'a> {
    policy: PolicyHost,
    channel: u64,
    session_key: Option<&'a str>,
    row: Option<&'a RowRead>,
}

impl<'a> ThreadLaunchFacts<'a> {
    pub(crate) fn new(channel: u64, provider: Option<&ProviderKind>) -> Self {
        Self {
            policy: provider.map_or_else(
                || parent_policy(channel),
                |p| parent_policy_for(channel, p.as_str()),
            ),
            channel,
            session_key: None,
            row: None,
        }
    }

    pub(crate) fn with_unresolved_key(mut self, row: &'a RowRead) -> Self {
        self.row = Some(row);
        self
    }

    pub(crate) fn with_observation(
        mut self,
        provider: &ProviderKind,
        session_key: Option<&'a str>,
        row: &'a RowRead,
    ) -> Self {
        self.session_key = session_key;
        self.row = Some(row);
        if let Ok(row) = row {
            self.keep_live_host(provider, row.as_ref().map(|row| &row.record));
        }
        self
    }

    fn keep_live_host(&mut self, provider: &ProviderKind, record: Option<&HostedRecord>) {
        let live = match record {
            None | Some(HostedRecord::Legacy) => None,
            Some(HostedRecord::Known(record)) if record.owner.provider != provider.as_str() => {
                return;
            }
            Some(HostedRecord::Known(record)) if record.state == HostedState::Retired => None,
            Some(HostedRecord::Known(record)) => match host_of(record) {
                Some(host) => Some((host, running_mode(record))),
                None => return,
            },
            Some(HostedRecord::Unknown(_)) => return,
        };
        note_provider_live(self.channel, provider.as_str(), live);
        self.policy = parent_policy_for(self.channel, provider.as_str());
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
                        HostedLaunchKind::Bound
                    } else {
                        HostedLaunchKind::Fresh
                    };
                Ok(hosted(endpoint, kind))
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
        if matches!(observed.map(|row| &row.record), Some(HostedRecord::Known(record)) if record.external().is_some() && record.state != HostedState::Bound)
        {
            return hold("external_owned");
        }
        match observed.map(|row| &row.record) {
            None | Some(HostedRecord::Legacy) => {}
            Some(HostedRecord::Unknown(_)) => return hold("hosted execution record is unreadable"),
            Some(HostedRecord::Known(record)) => {
                if record.state == HostedState::Bound {
                    return if self.matches_bound(provider, endpoint) {
                        hosted(endpoint, HostedLaunchKind::Bound)
                    } else {
                        hold("hosted row is not this thread's pane")
                    };
                }
                if live_elsewhere(record, endpoint)
                    || expected_owner(provider, self.channel, self.session_key).as_ref()
                        != Some(&record.owner)
                    || record.state == HostedState::Pending
                        && placed_elsewhere(record, Some(endpoint))
                {
                    return hold("hosted row is not this thread's execution");
                }
                if record.state == HostedState::Pending {
                    return hosted(endpoint, HostedLaunchKind::Fresh);
                }
            }
        }
        match provider {
            ProviderKind::Claude | ProviderKind::Codex | ProviderKind::Antigravity => {
                hosted(endpoint, HostedLaunchKind::ChildFresh)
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

pub fn placed_elsewhere(record: &HostedExecution, endpoint: Option<&ChannelEndpoint>) -> bool {
    record.location.as_ref().is_some_and(|at| {
        endpoint.is_none_or(|ep| !at.is_at(ep.location_fields(), &ep.session_name))
    })
}

pub(crate) fn live_elsewhere(record: &HostedExecution, endpoint: &ChannelEndpoint) -> bool {
    if record.state == HostedState::Retired {
        return false;
    }
    if let Some(at) = &record.location {
        return !at.on_endpoint(endpoint.location_fields());
    }
    !launch_matches(record, endpoint)
}

fn launch_matches(record: &HostedExecution, endpoint: &ChannelEndpoint) -> bool {
    let (host, node, key, socket) = endpoint.location_fields();
    let here = |launch: &HostedLaunch| launch.on_endpoint(host, key, &socket.to_string_lossy());
    record.owner.owner_node == node && record.launch.as_ref().is_none_or(here)
}

pub fn local_for_recovery(record: &HostedExecution, endpoint: &ChannelEndpoint) -> bool {
    let retired = record.state == HostedState::Retired;
    match &record.location {
        Some(at) => {
            at.execution_node == record.owner.owner_node
                && !at.pane_id.is_empty()
                && (retired || at.is_at(endpoint.location_fields(), &endpoint.session_name))
        }
        None => {
            retired
                && record.expected.is_none()
                && (record.on_retired_host()
                    || record.launch.is_some() && launch_matches(record, endpoint))
        }
    }
}

pub(super) fn host_of(record: &HostedExecution) -> Option<HostKind> {
    HostKind::from_persisted(record.persisted_host())
}

pub(super) fn running_mode(record: &HostedExecution) -> Mode {
    Mode::running(record.is_recorded())
}

fn hosted(endpoint: &ChannelEndpoint, kind: HostedLaunchKind) -> ThreadLaunch {
    ThreadLaunch::Hosted {
        endpoint: endpoint.clone(),
        kind,
    }
}

fn hold(detail: impl Into<String>) -> ThreadLaunch {
    ThreadLaunch::Hold(HoldReason::Execution(detail.into()))
}

#[cfg(unix)]
fn fresh_predecessor(row: Option<&HostedObservation>) -> bool {
    match row.map(|row| &row.record) {
        None | Some(HostedRecord::Legacy) => true,
        Some(HostedRecord::Known(record)) => record.state == HostedState::Retired,
        _ => false,
    }
}

#[cfg(unix)]
impl HostedTurnPlan {
    pub fn child_fresh(&self, channel: u64, provider: &ProviderKind) -> bool {
        fresh_predecessor(self.row.as_ref())
            && matches!(
                parent_policy_for(channel, provider.as_str()),
                PolicyHost::Hosted {
                    via_parent: Some(_),
                    ..
                }
            )
    }
}

#[cfg(unix)]
impl HostedLaunchEndpoint {
    pub fn codex_child(
        &self,
        owner: &HostedOwner,
        (channel, key): (u64, Option<&str>),
        row: Option<&HostedObservation>,
    ) -> Result<Option<ChildLaunchPlan>, String> {
        let thread = (&ProviderKind::Codex, channel, key);
        self.child_for_execution(owner, thread, row, |parent, read| {
            let ready = crate::services::hosted_launch::o_writer_ready;
            ChildLaunchPlan::issue(owner, self, parent, read, None, |_| None, ready)
        })
    }

    pub(crate) fn child_for_execution(
        &self,
        owner: &HostedOwner,
        (provider, channel, key): (&ProviderKind, u64, Option<&str>),
        row: Option<&HostedObservation>,
        issue: impl FnOnce(
            u64,
            &Result<Option<HostedObservation>, String>,
        ) -> Result<ChildLaunchPlan, String>,
    ) -> Result<Option<ChildLaunchPlan>, String> {
        let read = Ok(row.cloned());
        let facts =
            ThreadLaunchFacts::new(channel, Some(provider)).with_observation(provider, key, &read);
        let parent = match &facts.policy {
            PolicyHost::Hosted {
                endpoint,
                via_parent,
            } if launch_endpoint(endpoint.clone()) == *self => {
                let Some(parent) = via_parent else {
                    return Ok(None);
                };
                *parent
            }
            _ => return Err("child route changed before execution".into()),
        };
        if !fresh_predecessor(row) {
            return Ok(None);
        }
        if expected_owner(provider, channel, key).as_ref() != Some(owner)
            || !matches!(
                facts.judge(provider),
                ThreadLaunch::Hosted {
                    kind: HostedLaunchKind::ChildFresh,
                    ..
                }
            )
        {
            return Err("no fresh child launch authority".into());
        }
        issue(parent, &read).map(Some)
    }
}
