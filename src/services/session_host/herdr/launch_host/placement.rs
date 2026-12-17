use super::*;
use crate::services::session_host::herdr::model::{HerdrPane, HerdrSnapshot};
use std::time::SystemTime;

impl SocketHerdrLaunchHost {
    pub(super) fn resolve_parent(
        snapshot: &HerdrSnapshot,
        parent_pane_id: &str,
        witness: &ServerWitness,
    ) -> Result<String, String> {
        let parent = snapshot
            .panes
            .iter()
            .find(|pane| pane.pane_id == parent_pane_id)
            .ok_or("parent Herdr pane unavailable")?;
        if let Some(owner) = crate::config::test_instance::owned_herdr(&witness.socket)?
            && !owner.owns_root(&parent.workspace_id, parent_pane_id)
        {
            return Err("parent is not the test Herdr workspace root".into());
        }
        Ok(parent.workspace_id.clone())
    }

    pub(super) fn placement(
        &self,
        transport: &HerdrSocketTransport,
        request: &PaneCommand<'_>,
        label: String,
    ) -> Result<(HerdrRequest, Option<HerdrSnapshot>), String> {
        let cwd = request.cwd.to_string_lossy().into_owned();
        match request.placement {
            HerdrPlacement::Workspace => Ok((
                HerdrRequest::WorkspaceCreate {
                    cwd,
                    label,
                    focus: false,
                },
                None,
            )),
            HerdrPlacement::ParentTab {
                workspace_id,
                parent_pane_id,
            } => {
                if !candidate_label(request.label, &label) {
                    return Err("invalid child Herdr launch marker".into());
                }
                let snapshot = residue::snapshot_on(transport, request.witness, &self.next_id)?;
                if snapshot.exact_tab(&label)?.is_some() {
                    return Err("child Herdr tab already exists".into());
                }
                if Self::resolve_parent(&snapshot, parent_pane_id, request.witness)?
                    != *workspace_id
                {
                    return Err("parent Herdr workspace changed".into());
                }
                let create = HerdrRequest::TabCreate {
                    workspace_id: workspace_id.clone(),
                    cwd,
                    label,
                    focus: false,
                };
                Ok((create, Some(snapshot)))
            }
        }
    }

    pub(super) fn create_once(
        &self,
        transport: &HerdrSocketTransport,
        request: &PaneCommand<'_>,
        create: HerdrRequest,
        before: Option<HerdrSnapshot>,
    ) -> Result<(HerdrPane, Option<SystemTime>), HerdrCreateOutcome> {
        let call = self.call(create);
        let sent_at = SystemTime::now();
        let outcome = transport.call_with_witness(&call, request.witness);
        let (pane, lost_at) = match (request.placement, outcome) {
            (
                HerdrPlacement::ParentTab {
                    workspace_id,
                    parent_pane_id,
                },
                Err(contract::HerdrTransportError::AfterWrite(detail)),
            ) => {
                let held =
                    |why: String| HerdrCreateOutcome::Indeterminate(format!("{detail}: {why}"));
                let snapshot = residue::snapshot_on(transport, request.witness, &self.next_id)
                    .map_err(held)?;
                let marker = workspace_marker(request.label, request.nonce);
                let pane = snapshot
                    .exact_tab(&marker)
                    .map_err(held)?
                    .ok_or_else(|| held("child tab marker missing".into()))?;
                if &pane.workspace_id != workspace_id
                    || Self::resolve_parent(&snapshot, parent_pane_id, request.witness)
                        .map_err(held)?
                        != *workspace_id
                    || !same_dir(request.cwd, pane.cwd.as_deref())
                {
                    return Err(held("lost child tab placement unproven".into()));
                }
                (pane.clone(), Some(sent_at))
            }
            (_, outcome) => match contract::created_result(&call, outcome) {
                CreatedPane::Root(pane) => (pane, None),
                CreatedPane::NotSent(detail) => return Err(HerdrCreateOutcome::NotSent(detail)),
                CreatedPane::Indeterminate(detail) => {
                    return Err(HerdrCreateOutcome::Indeterminate(detail));
                }
            },
        };
        if let Some(snapshot) = before
            && snapshot.panes.iter().any(|prior| {
                prior.pane_id == pane.pane_id
                    || (prior.workspace_id == pane.workspace_id && prior.tab_id == pane.tab_id)
            })
        {
            return Err(HerdrCreateOutcome::Indeterminate(
                "tab create returned an existing pane or tab".into(),
            ));
        }
        Ok((pane, lost_at))
    }

    pub(super) fn fresh_shell(
        &self,
        transport: &HerdrSocketTransport,
        pane_id: &str,
        witness: &ServerWitness,
        sent_at: SystemTime,
    ) -> bool {
        let read = self.read_processes(transport, pane_id);
        let pane_probe::PaneOccupant::LoneShell { root, root_started } =
            pane_probe::occupant(read, self.os.as_ref(), witness)
        else {
            return false;
        };
        root_started + pane_probe::START_SLACK >= sent_at
            && self.os.has_children(root.pid) == Ok(false)
            && pane_probe::recorded_process(self.os.as_ref(), &root)
                == pane_probe::RecordedProcess::ExactAlive
    }
}
