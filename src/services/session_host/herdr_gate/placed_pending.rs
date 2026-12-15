use super::*;
use crate::domain::{atomic_write, file_sync};
use crate::services::herdr_launch::workspace_marker;
use crate::services::session_host::herdr::model::HerdrWorkspace;
use crate::services::tui_prompt_dedupe::binding_context::context_path;
use serde::{Deserialize, Serialize};
use std::{fs, io, path::PathBuf, time::SystemTime};

pub struct PlacedPendingTarget {
    target: HerdrTarget,
    record: HostedExecution,
}

pub struct PlacedPendingClose {
    target: HerdrTarget,
    witness: ServerWitness,
    path: PathBuf,
    evidence: CloseEvidence,
    admission: Option<Arc<WriteAdmission>>,
}

/// A subsequent owner, including after a restart, must re-observe the same server and root.
#[derive(Deserialize, Serialize)]
struct CloseEvidence {
    record: HostedExecution,
    server: ProcessStamp,
    root: ProcessStamp,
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

    pub fn fence(&self) -> Result<TerminationFence, HerdrGateRefusal> {
        self.target.termination_fence()
    }

    /// A missing pane proves end only when the durable close evidence also proves its root gone.
    pub fn observe(&self, created: SystemTime) -> Result<Option<PlacedPendingClose>, String> {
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
        let Some((root, started)) = gate.placed_shell(&witness)? else {
            return match prior {
                Some(old)
                    if pane_probe::recorded_process(gate.os.as_ref(), &old.root)
                        == pane_probe::RecordedProcess::ProvenAbsent =>
                {
                    Ok(None)
                }
                _ => Err("placed Pending root end unconfirmed".into()),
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
        Ok(Some(PlacedPendingClose {
            target: self.target.clone(),
            witness,
            path,
            evidence,
            admission: None,
        }))
    }
}

impl PlacedPendingClose {
    pub(crate) fn admitted(mut self, admission: Arc<WriteAdmission>) -> Self {
        self.admission = Some(admission);
        self
    }

    /// Prepare the durable proof before the final shell check and the pinned close.
    pub(crate) fn pin(
        self,
        fence: &TerminationFence,
    ) -> Result<(HerdrTarget, Option<Arc<WriteAdmission>>), HerdrGateRefusal> {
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
            .placed_shell(&witness)
            .map_err(|_| HerdrGateRefusal::PaneUnverified { transient: false })?;
        if !shell.is_some_and(|(root, _)| root == self.evidence.root) {
            return Err(HerdrGateRefusal::RootReplaced);
        }
        *gate.pinned.lock().unwrap_or_else(PoisonError::into_inner) = Some(Judged {
            witness,
            mutation,
            _permit: None,
        });
        Ok((self.target, self.admission))
    }

    fn persist(&self) -> Result<(), String> {
        let data = serde_json::to_string(&self.evidence).map_err(|error| error.to_string())?;
        atomic_write::prepare(&self.path, &data)
            .and_then(|prepared| prepared.publish())
            .map_err(|error| format!("{}: {}", error.stage.prefix(), error.error))?;
        file_sync::fsync_parent_dir(&self.path).map_err(|error| error.to_string())
    }
}

impl PaneGate {
    fn placed_shell(
        &self,
        witness: &ServerWitness,
    ) -> Result<Option<(ProcessStamp, SystemTime)>, String> {
        let snapshot = residue::snapshot_on(self.transport.as_ref(), witness, &self.next_id)?;
        let marker = workspace_marker(&self.logical_key, &self.nonce);
        let owns = |workspace: &HerdrWorkspace| {
            workspace.label == marker
                || (workspace.label == self.logical_key
                    && workspace.launch_token() == Some(self.nonce.as_str()))
        };
        if !snapshot.panes.iter().any(|pane| pane.pane_id == self.pane)
            && snapshot
                .workspaces
                .as_ref()
                .is_some_and(|spaces| !spaces.iter().any(owns))
        {
            return Ok(None);
        }
        if !residue::single_pane(&snapshot, &self.pane, owns) {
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
