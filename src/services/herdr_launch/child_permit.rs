use super::{placement, policy::HerdrLaunchEndpoint};
use crate::db::dispatched_sessions::hosted_execution::{
    HostedExecution, HostedObservation, HostedOwner, HostedRecord, HostedState,
};
use crate::services::agent_protocol::RuntimeHandoffKind;
use crate::services::session_host;
use crate::services::tui_prompt_dedupe::binding_context::{BindingContext, execution_context};
type Ready = fn(u64, RuntimeHandoffKind) -> bool;
pub struct ChildLaunchPermit(Fresh);

struct Fresh {
    parent: u64,
}

pub(crate) struct UnsentChild {
    record: HostedExecution,
}

#[cfg(unix)]
impl UnsentChild {
    pub(crate) fn from_unplaced(record: &HostedExecution, parent: u64) -> Result<Self, String> {
        let nonce = &record.execution_nonce;
        let context = execution_context("claude", nonce)?;
        if record.state != HostedState::Retired
            || record.location.is_some()
            || record.expected.is_some()
            || context.claude_thread_writer_parent() != Some(parent)
            || context.tmux_session != record.owner.logical_key
            || context
                .channel_id
                .map(|channel| channel.to_string())
                .as_ref()
                != Some(&record.owner.channel_id)
            || context.owner_runtime_root != session_host::current_tmux_owner_marker()
            || context.expected_native_session_id.is_none()
        {
            return Err("no proof of an unsent child".into());
        }
        Ok(Self {
            record: record.clone(),
        })
    }
}

pub type WriterPolicy = fn(u64) -> Option<String>;

pub struct ChildLaunchPlan {
    writer_policy: WriterPolicy,
    ready: Ready,
    owner: HostedOwner,
    endpoint: HerdrLaunchEndpoint,
    parent: u64,
    permit: Option<ChildLaunchPermit>,
    prior: HostedRecord,
}

impl ChildLaunchPermit {
    #[cfg(unix)]
    pub(crate) fn eligible(
        channel: u64,
        parent: u64,
        execution: bool,
        read: &Result<Option<HostedObservation>, String>,
        writer_policy: WriterPolicy,
        ready: Ready,
    ) -> bool {
        execution
            && matches!(
                read,
                Ok(None)
                    | Ok(Some(HostedObservation {
                        record: HostedRecord::Legacy,
                        ..
                    }))
            )
            && Self::late(channel, parent, writer_policy, ready)
    }

    #[cfg(unix)]
    fn late(channel: u64, parent: u64, writer_policy: WriterPolicy, ready: Ready) -> bool {
        writer_policy(channel) == Some(BindingContext::claude_thread_writer_policy(parent))
            && !ready(channel, RuntimeHandoffKind::ClaudeTui)
            && ready(parent, RuntimeHandoffKind::ClaudeTui)
    }
}

impl ChildLaunchPlan {
    #[cfg(unix)]
    pub(crate) fn issue(
        owner: &HostedOwner,
        endpoint: &HerdrLaunchEndpoint,
        parent: u64,
        read: &Result<Option<HostedObservation>, String>,
        unsent: Option<UnsentChild>,
        writer_policy: WriterPolicy,
        ready: Ready,
    ) -> Result<Self, String> {
        placement::verify_parent(owner, endpoint, parent)?;
        let channel = owner.channel_id.parse::<u64>().map_err(|e| e.to_string())?;
        let prior = match read {
            Ok(None) => HostedRecord::Legacy,
            Ok(Some(row)) => row.record.clone(),
            Err(error) => return Err(error.clone()),
        };
        match &prior {
            HostedRecord::Legacy if unsent.is_none() => {}
            HostedRecord::Known(record)
                if record.state == HostedState::Retired
                    && record.owner == *owner
                    && unsent.as_ref().is_none_or(|proof| &proof.record == record) => {}
            _ => return Err("child predecessor is not eligible".into()),
        }
        let permit = if ready(
            channel,
            if owner.provider == "codex" {
                RuntimeHandoffKind::CodexTui
            } else {
                RuntimeHandoffKind::ClaudeTui
            },
        ) {
            None
        } else if owner.provider == "claude"
            && (ChildLaunchPermit::eligible(channel, parent, true, read, writer_policy, ready)
                || (unsent.is_some()
                    && ChildLaunchPermit::late(channel, parent, writer_policy, ready)))
        {
            Some(ChildLaunchPermit(Fresh { parent }))
        } else {
            return Err("child writer is neither ready nor eligible for first launch".into());
        };
        Ok(Self {
            writer_policy,
            ready,
            owner: owner.clone(),
            endpoint: endpoint.clone(),
            parent,
            permit,
            prior,
        })
    }

    pub(crate) fn admits(&self, record: &HostedRecord) -> bool {
        &self.prior == record
    }

    pub(crate) fn check(
        &self,
        owner: &HostedOwner,
        endpoint: &HerdrLaunchEndpoint,
    ) -> Result<u64, String> {
        if self.owner != *owner || self.endpoint != *endpoint {
            return Err("child launch identity changed".into());
        }
        placement::verify_parent(owner, endpoint, self.parent)?;
        let channel = owner.channel_id.parse::<u64>().map_err(|e| e.to_string())?;
        let authorized = match &self.permit {
            None => (self.ready)(
                channel,
                if owner.provider == "codex" {
                    RuntimeHandoffKind::CodexTui
                } else {
                    RuntimeHandoffKind::ClaudeTui
                },
            ),
            #[cfg(unix)]
            Some(ChildLaunchPermit(fresh)) => {
                fresh.parent == self.parent
                    && ChildLaunchPermit::late(channel, self.parent, self.writer_policy, self.ready)
            }
            #[cfg(not(unix))]
            Some(_) => false,
        };
        authorized
            .then_some(self.parent)
            .ok_or_else(|| "child writer admission changed".into())
    }
}
