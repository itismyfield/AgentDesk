use super::*;
use crate::services::session_host::herdr::model::HerdrSnapshot;

pub fn child_close_safe(snapshot: &HerdrSnapshot, pane: &str, marker: &str, parent: &str) -> bool {
    let Ok(Some(child)) = snapshot.exact_tab(marker) else {
        return false;
    };
    child.pane_id == pane
        && pane != parent
        && snapshot.panes.iter().any(|p| {
            p.pane_id == parent && p.workspace_id == child.workspace_id && p.tab_id != child.tab_id
        })
        && snapshot.workspaces.as_ref().is_some_and(|workspaces| {
            workspaces.iter().any(|workspace| {
                workspace.workspace_id == child.workspace_id && workspace.tab_count >= 2
            })
        })
}

impl HerdrTarget {
    pub fn check_child_close(&self, parent_pane_id: &str) -> Result<(), String> {
        let gate = &self.0;
        let witness = gate
            .restore_witness(Mutation::Terminate)
            .map_err(|why| format!("{why:?}"))?;
        let snapshot = residue::snapshot_on(gate.transport.as_ref(), &witness, &gate.next_id)?;
        let marker =
            crate::services::herdr_launch::workspace_marker(&gate.logical_key, &gate.nonce);
        if !child_close_safe(&snapshot, &gate.pane, &marker, parent_pane_id) {
            return Err("child close not proven in shared workspace".into());
        }
        Ok(())
    }
}
