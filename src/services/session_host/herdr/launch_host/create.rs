//! Sends the existing checked create and command sequence through one server witness.
use super::super::contract::CreatedPane;
use super::*;
use crate::services::session_host::model::HostMutation;

pub(super) struct PaneCommand<'a> {
    pub(super) endpoint: &'a HerdrLaunchEndpoint,
    pub(super) label: &'a str,
    pub(super) cwd: &'a Path,
    pub(super) command: &'a str,
    pub(super) witness: &'a ServerWitness,
}

/// The pane opened where asked; Herdr silently falls back to HOME for a missing cwd.
fn same_dir(requested: &Path, reported: Option<&str>) -> bool {
    let Some(reported) = reported.map(Path::new) else {
        return false;
    };
    reported == requested || std::fs::canonicalize(requested).is_ok_and(|real| real == reported)
}

impl SocketHerdrLaunchHost {
    /// Both policies share the two send sites; each supplies its own authorization fence.
    pub(super) fn create_checked(
        &self,
        request: PaneCommand<'_>,
        fence: impl Fn(
            &(HerdrEndpoint, Arc<HerdrSocketTransport>),
            &ServerWitness,
        ) -> Result<(), String>,
    ) -> HerdrCreateOutcome {
        let mut ownership = match crate::config::test_instance::begin_herdr_create(
            request.endpoint,
            request.witness,
            request.label,
            request.cwd,
        ) {
            Ok(ownership) => ownership,
            Err(detail) => return HerdrCreateOutcome::NotSent(detail),
        };
        let Some(configured) = self.endpoint(request.endpoint) else {
            return HerdrCreateOutcome::NotSent("endpoint is not configured".into());
        };
        let witness = request.witness;
        if let Err(detail) = fence(configured, witness) {
            return HerdrCreateOutcome::NotSent(detail);
        }
        let transport = &configured.1;
        let call = self.call(HerdrRequest::WorkspaceCreate {
            cwd: request.cwd.to_string_lossy().into_owned(),
            label: request.label.to_string(),
            focus: false,
        });
        let outcome = transport.call_with_witness(&call, witness);
        let pane = match contract::created_result(&call, outcome) {
            CreatedPane::Root(pane) => pane,
            CreatedPane::NotSent(detail) => return HerdrCreateOutcome::NotSent(detail),
            CreatedPane::Indeterminate(detail) => return HerdrCreateOutcome::Indeterminate(detail),
        };
        let unconfirmed = |detail: String| HerdrCreateOutcome::CreatedUnconfirmed {
            pane_id: pane.pane_id.clone(),
            detail,
        };
        if let Some(ownership) = &mut ownership
            && let Err(detail) = ownership.record_created(&pane.workspace_id, &pane.pane_id)
        {
            return unconfirmed(detail);
        }
        if !same_dir(request.cwd, pane.cwd.as_deref()) {
            return unconfirmed(format!("pane opened in {:?}", pane.cwd));
        }
        if let Err(detail) = fence(configured, witness) {
            return unconfirmed(detail);
        }
        let call = self.call(HerdrRequest::PaneSendInput {
            pane_id: pane.pane_id.clone(),
            text: request.command.to_string(),
            keys: vec!["enter".to_string()],
        });
        let outcome = transport.call_with_witness(&call, witness);
        match contract::mutation_result(&call, outcome, &pane.pane_id) {
            Ok(HostMutation::Confirmed) => HerdrCreateOutcome::Created {
                pane_id: pane.pane_id.clone(),
            },
            other => unconfirmed(format!("command input: {other:?}")),
        }
    }
    pub(super) fn create_eligible(&self, request: &HerdrCreateRequest) -> HerdrCreateOutcome {
        self.create_checked(
            PaneCommand {
                endpoint: &request.endpoint,
                label: &request.label,
                cwd: &request.cwd,
                command: &request.command,
                witness: &request.restore_off_witness,
            },
            |configured, witness| self.still_off(configured, witness),
        )
    }
}
