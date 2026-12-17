use super::*;
use crate::domain::{atomic_write, file_sync};
use crate::services::herdr_launch::{relay_inactive, workspace_marker};
use crate::services::session_host::herdr::model::HerdrWorkspace;
use crate::services::tui_prompt_dedupe::binding_context::context_path;
use serde::{Deserialize, Serialize};
use std::{
    fs, io,
    path::PathBuf,
    time::{Instant, SystemTime},
};

pub struct PlacedPendingTarget {
    target: HerdrTarget,
    parent_pane: Option<String>,
    record: HostedExecution,
}

pub struct PlacedPendingClose {
    target: HerdrTarget,
    parent_pane: Option<String>,
    witness: ServerWitness,
    path: PathBuf,
    evidence: CloseEvidence,
}

pub(crate) struct PlacedPendingRecovery {
    proof: PlacedPendingClose,
    admission: Arc<WriteAdmission>,
}

enum Observation {
    Ended,
    Pending(Box<PlacedPendingClose>),
    RootEndUnconfirmed,
}

const END_WINDOW: Duration = Duration::from_millis(80);
const END_POLL: Duration = Duration::from_millis(10);

/// A subsequent owner, including after a restart, must re-observe the same server and root.
#[derive(Deserialize, Serialize)]
struct CloseEvidence {
    record: HostedExecution,
    server: ProcessStamp,
    root: ProcessStamp,
}

impl HerdrTarget {
    pub fn check_child_close(&self, parent_pane_id: &str) -> Result<(), String> {
        let gate = &self.0;
        let witness = gate
            .restore_witness(Mutation::Terminate)
            .map_err(|why| format!("{why:?}"))?;
        let snapshot = residue::snapshot_on(gate.transport.as_ref(), &witness, &gate.next_id)?;
        let marker = workspace_marker(&gate.logical_key, &gate.nonce);
        if !snapshot.child_close_safe(&gate.pane, &marker, parent_pane_id) {
            return Err("child close not proven in shared workspace".into());
        }
        Ok(())
    }
}

impl PlacedPendingTarget {
    pub(crate) fn new(
        endpoint: HerdrEndpoint,
        transport: Arc<dyn HerdrTransport>,
        stored: &HostedExecution,
        evidence: Result<ExistingMutationEvidence, Unverified>,
    ) -> Option<Self> {
        if !matches!(stored.owner.provider.as_str(), "claude" | "antigravity")
            || stored.state != HostedState::Pending
            || stored.expected.is_some()
        {
            return None;
        }
        Some(Self {
            target: HerdrTarget::from_location(endpoint, transport, stored, evidence)?,
            record: stored.clone(),
            parent_pane: None,
        })
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn with_reads(
        mut self,
        restore: fn(&dyn HerdrTransport, &HerdrEndpoint) -> RestoreResume,
        os: Arc<dyn ProcessOs>,
    ) -> Self {
        self.target = self.target.with_reads(restore, os);
        self
    }

    pub fn with_parent(mut self, parent: &HostedExecution) -> Result<Self, String> {
        let child = &self.record;
        let at = parent
            .location
            .as_ref()
            .ok_or("parent location unavailable")?;
        let mut expected = child.location.clone().ok_or("child location unavailable")?;
        expected.pane_id.clone_from(&at.pane_id);
        let context = crate::services::tui_prompt_dedupe::binding_context::execution_context(
            &child.owner.provider,
            &child.execution_nonce,
        )?;
        if parent.state != HostedState::Bound
            || parent.expected.is_none()
            || child.owner.provider != parent.owner.provider
            || child.owner.owner_node != parent.owner.owner_node
            || child.owner.discord_token_hash != parent.owner.discord_token_hash
            || child.owner.runtime_root != parent.owner.runtime_root
            || context
                .claude_thread_writer_parent()
                .map(|id| id.to_string())
                .as_ref()
                != Some(&parent.owner.channel_id)
            || context.channel_id.map(|id| id.to_string()).as_ref() != Some(&child.owner.channel_id)
            || context.tmux_session != child.owner.logical_key
            || expected != *at
        {
            return Err("child close parent mismatch".into());
        }
        self.parent_pane = Some(at.pane_id.clone());
        Ok(self)
    }

    pub fn fence(&self) -> Result<TerminationFence, HerdrGateRefusal> {
        self.target.termination_fence()
    }

    /// A missing pane proves end only when the durable close evidence also proves its root gone.
    pub fn observe(&self, created: SystemTime) -> Result<Option<PlacedPendingClose>, String> {
        match self.observe_state(created)? {
            Observation::Ended => Ok(None),
            Observation::Pending(close) => Ok(Some(*close)),
            Observation::RootEndUnconfirmed => Err("placed Pending root end unconfirmed".into()),
        }
    }

    pub(crate) fn confirm_recovery_end(&self, created: SystemTime) -> Result<(), String> {
        let deadline = Instant::now() + END_WINDOW;
        loop {
            match self.observe_state(created)? {
                Observation::Ended => return Ok(()),
                Observation::Pending(_) | Observation::RootEndUnconfirmed => {
                    let remaining = deadline.saturating_duration_since(Instant::now());
                    if remaining.is_zero() {
                        return Err("placed Pending root end unconfirmed".into());
                    }
                    std::thread::sleep(END_POLL.min(remaining));
                }
            }
        }
    }

    fn observe_state(&self, created: SystemTime) -> Result<Observation, String> {
        let gate = &self.target.0;
        let witness = gate
            .restore_witness(Mutation::Terminate)
            .map_err(|why| format!("{why:?}"))?;
        let hello = gate.transport.hello().map_err(|why| format!("{why:?}"))?;
        if hello.witness != witness || hello.started > created + pane_probe::START_SLACK {
            return Err("placed Pending server changed".into());
        }
        let server = ProcessStamp {
            pid: witness.pid,
            start: pane_probe::start_text(witness.start),
        };
        let path = context_path(&self.record.owner.provider, &gate.nonce)
            .map_err(|error| error.to_string())?
            .with_extension("placed-close");
        let prior: Option<CloseEvidence> = match fs::read(&path) {
            Ok(bytes) => Some(serde_json::from_slice(&bytes).map_err(|error| error.to_string())?),
            Err(error) if error.kind() == io::ErrorKind::NotFound => None,
            Err(error) => return Err(error.to_string()),
        };
        if prior
            .as_ref()
            .is_some_and(|old| old.record != self.record || old.server != server)
        {
            return Err("placed Pending close evidence changed".into());
        }
        let Some((root, started)) = gate.placed_shell(&witness, self.parent_pane.as_deref())?
        else {
            return match prior {
                Some(old)
                    if pane_probe::recorded_process(gate.os.as_ref(), &old.root)
                        == pane_probe::RecordedProcess::ProvenAbsent =>
                {
                    Ok(Observation::Ended)
                }
                _ => Ok(Observation::RootEndUnconfirmed),
            };
        };
        if started + pane_probe::START_SLACK < created
            || prior.as_ref().is_some_and(|old| old.root != root)
        {
            return Err("placed Pending root changed".into());
        }
        let evidence = CloseEvidence {
            record: self.record.clone(),
            server,
            root,
        };
        Ok(Observation::Pending(Box::new(PlacedPendingClose {
            target: self.target.clone(),
            parent_pane: self.parent_pane.clone(),
            witness,
            path,
            evidence,
        })))
    }
}

impl PlacedPendingClose {
    pub(crate) fn recovery(self, admission: Arc<WriteAdmission>) -> PlacedPendingRecovery {
        PlacedPendingRecovery {
            proof: self,
            admission,
        }
    }

    /// Prepare the durable proof before the final shell check and the pinned close.
    pub(crate) fn pin(self, fence: &TerminationFence) -> Result<HerdrTarget, HerdrGateRefusal> {
        let gate = &self.target.0;
        if !Arc::ptr_eq(&gate.fence, &fence.0.fence) {
            return Err(HerdrGateRefusal::OtherNonce);
        }
        let mutation = Mutation::Terminate;
        let witness = gate.restore_witness(mutation)?;
        if witness != self.witness {
            return Err(HerdrGateRefusal::ServerChanged);
        }
        if let Err(error) = self.persist() {
            tracing::warn!(%error, nonce = %gate.nonce, "placed Pending close evidence not durable");
            return Err(HerdrGateRefusal::PaneUnverified { transient: false });
        }
        let shell = gate
            .placed_shell(&witness, self.parent_pane.as_deref())
            .map_err(|_| HerdrGateRefusal::PaneUnverified { transient: false })?;
        if !shell.is_some_and(|(root, _)| root == self.evidence.root) {
            return Err(HerdrGateRefusal::RootReplaced);
        }
        *gate.pinned.lock().unwrap_or_else(PoisonError::into_inner) = Some(Judged {
            witness,
            mutation,
            _permit: None,
        });
        Ok(self.target)
    }

    fn persist(&self) -> Result<(), String> {
        let data = serde_json::to_string(&self.evidence).map_err(|error| error.to_string())?;
        atomic_write::prepare(&self.path, &data)
            .and_then(|prepared| prepared.publish())
            .map_err(|error| format!("{}: {}", error.stage.prefix(), error.error))?;
        file_sync::fsync_parent_dir(&self.path).map_err(|error| error.to_string())
    }
}

impl PlacedPendingRecovery {
    pub(crate) fn close(self, fence: &TerminationFence) -> Result<CloseEffect, HerdrGateRefusal> {
        let Self { proof, admission } = self;
        let record = proof.evidence.record.clone();
        if record.owner.provider != "antigravity" {
            return Err(HerdrGateRefusal::PaneUnverified { transient: false });
        }
        let target = proof.pin(fence)?;
        let admitted = move |write: contract::FrameWrite<'_>| {
            if !matches!(relay_inactive(&record), Ok(true)) {
                return Err(contract::HerdrTransportError::NotSent(
                    "agy relay end unconfirmed".into(),
                ));
            }
            admission(write)
        };
        Ok(target.write_pinned_close(PinnedClose::PlacedRecovery(&admitted)))
    }
}

impl PaneGate {
    fn placed_shell(
        &self,
        witness: &ServerWitness,
        parent: Option<&str>,
    ) -> Result<Option<(ProcessStamp, SystemTime)>, String> {
        let snapshot = residue::snapshot_on(self.transport.as_ref(), witness, &self.next_id)?;
        let marker = workspace_marker(&self.logical_key, &self.nonce);
        let owns = |workspace: &HerdrWorkspace| {
            workspace.label == marker
                || (workspace.label == self.logical_key
                    && workspace.launch_token() == Some(self.nonce.as_str()))
        };
        let absent = !snapshot.panes.iter().any(|pane| pane.pane_id == self.pane);
        if let Some(parent) = parent {
            if absent && snapshot.exact_tab(&marker)?.is_none() {
                return Ok(None);
            }
            if !snapshot.child_close_safe(&self.pane, &marker, parent) {
                return Err("placed child no longer names one safe tab".into());
            }
        } else if absent
            && snapshot
                .workspaces
                .as_ref()
                .is_some_and(|spaces| !spaces.iter().any(owns))
        {
            return Ok(None);
        } else if !residue::single_pane(&snapshot, &self.pane, owns) {
            return Err("placed Pending workspace no longer names its single pane".into());
        }
        let reads = Reads {
            transport: self.transport.as_ref(),
            next_id: &self.next_id,
            pane: &self.pane,
        };
        let pane_probe::PaneOccupant::LoneShell { root, root_started } =
            pane_probe::occupant(reads.processes(), self.os.as_ref(), witness)
        else {
            return Err("placed Pending pane is not an observed lone shell".into());
        };
        if self.os.has_children(root.pid) != Ok(false)
            || !self
                .os
                .start(root.pid)
                .is_ok_and(|now| pane_probe::start_text(now.identity) == root.start)
        {
            return Err("placed Pending root has children or changed".into());
        }
        Ok(Some((root, root_started)))
    }
}
