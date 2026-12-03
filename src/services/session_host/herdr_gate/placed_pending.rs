//! Termination evidence for a recorded Claude pane whose provider was never verified.
use super::*;
use crate::services::herdr_launch::workspace_marker;
use crate::services::tui_prompt_dedupe::binding_context::context_path;
use serde::{Deserialize, Serialize};
use std::{fs, io, path::PathBuf, time::SystemTime};

pub struct PlacedPendingTarget {
    target: HerdrTarget,
    record: HostedExecution,
}

/// A close can only be warranted for a lone root in the workspace named by this nonce.
pub struct PlacedPendingClose {
    pub(crate) target: HerdrTarget,
    witness: ServerWitness,
    path: PathBuf,
    evidence: CloseEvidence,
}

/// A crash after sending the close must be able to check the same server and root again.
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
        if stored.state != HostedState::Pending
            || stored.expected.is_some()
            || stored.owner.provider != "claude"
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

    /// None means the pane and the root of an earlier warranted close are both gone.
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
        let path = context_path("claude", &gate.nonce)
            .map_err(|error| error.to_string())?
            .with_extension("placed-close");
        let evidence: Option<CloseEvidence> = match fs::read(&path) {
            Ok(bytes) => Some(serde_json::from_slice(&bytes).map_err(|error| error.to_string())?),
            Err(error) if error.kind() == io::ErrorKind::NotFound => None,
            Err(error) => return Err(error.to_string()),
        };
        if evidence
            .as_ref()
            .is_some_and(|old| old.record != self.record || old.server != server)
        {
            return Err("placed Pending close evidence changed".into());
        }
        let Some((root, started)) = gate.placed_shell(&witness)? else {
            return match evidence {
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
            || evidence.as_ref().is_some_and(|old| old.root != root)
        {
            return Err("placed Pending root changed".into());
        }
        let evidence = evidence.unwrap_or_else(|| CloseEvidence {
            record: self.record.clone(),
            server,
            root,
        });
        Ok(Some(PlacedPendingClose {
            target: self.target.clone(),
            witness,
            path,
            evidence,
        }))
    }
}

impl PlacedPendingClose {
    pub(crate) fn pin(&self, fence: &TerminationFence) -> Result<(), HerdrGateRefusal> {
        let gate = &self.target.0;
        if !Arc::ptr_eq(&gate.fence, &fence.0.fence) {
            return Err(HerdrGateRefusal::OtherNonce);
        }
        let mutation = Mutation::Terminate;
        let witness = gate.restore_witness(mutation)?;
        if witness != self.witness {
            return Err(HerdrGateRefusal::ServerChanged);
        }
        let shell = gate
            .placed_shell(&witness)
            .map_err(|_| HerdrGateRefusal::PaneUnverified { transient: false })?;
        if !shell.is_some_and(|(root, _)| root == self.evidence.root) {
            return Err(HerdrGateRefusal::RootReplaced);
        }
        let persist = || -> Result<(), String> {
            let data = serde_json::to_string(&self.evidence).map_err(|error| error.to_string())?;
            crate::services::discord::runtime_store::atomic_write(&self.path, &data)?;
            crate::domain::file_sync::fsync_parent_dir(&self.path)
                .map_err(|error| error.to_string())
        };
        if let Err(error) = persist() {
            tracing::warn!(%error, nonce = %gate.nonce, "placed Pending close evidence not durable");
            return Err(HerdrGateRefusal::PaneUnverified { transient: false });
        }
        *gate.pinned.lock().unwrap_or_else(PoisonError::into_inner) = Some(Judged {
            witness,
            mutation,
            _permit: None,
        });
        Ok(())
    }
}

impl PaneGate {
    fn placed_shell(
        &self,
        witness: &ServerWitness,
    ) -> Result<Option<(ProcessStamp, SystemTime)>, String> {
        let snapshot = residue::snapshot_on(self.transport.as_ref(), witness, &self.next_id)?;
        let label = workspace_marker(&self.logical_key, &self.nonce);
        if !snapshot.panes.iter().any(|pane| pane.pane_id == self.pane)
            && snapshot
                .workspaces
                .as_ref()
                .is_some_and(|workspaces| workspaces.iter().all(|space| space.label != label))
        {
            return Ok(None);
        }
        if !residue::untouched(&snapshot, &label, &self.pane) {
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

/// Foreground information alone misses a suspended or background child of the shell.
pub(crate) fn has_children(root: u32) -> Result<bool, RestoreUnverified> {
    use crate::services::process;
    use std::process::{Command, Stdio};
    let unreadable = |_| RestoreUnverified::ProcessUnreadable;
    let mut command = Command::new("ps");
    command
        .args(["-eo", "pid=,ppid="])
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    process::configure_child_process_group(&mut command);
    let child = command.spawn().map_err(unreadable)?;
    let output =
        process::wait_with_output_timeout(child, Duration::from_secs(2), "Herdr shell children")
            .map_err(|_| RestoreUnverified::ProcessUnreadable)?;
    let mut root_seen = false;
    if !output.status.success() {
        return Err(RestoreUnverified::ProcessUnreadable);
    }
    for line in String::from_utf8_lossy(&output.stdout).lines() {
        let mut fields = line.split_whitespace().map(str::parse::<u32>);
        match (fields.next(), fields.next(), fields.next()) {
            (Some(Ok(pid)), Some(Ok(parent)), None) if pid != root && parent == root => {
                return Ok(true);
            }
            (Some(Ok(pid)), Some(Ok(_)), None) => root_seen |= pid == root,
            _ => return Err(RestoreUnverified::ProcessUnreadable),
        }
    }
    root_seen
        .then_some(false)
        .ok_or(RestoreUnverified::ProcessUnreadable)
}
