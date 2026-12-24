#![cfg_attr(not(test), allow(dead_code))]

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

#[cfg(unix)]
use super::herdr::contract::ServerWitness;
use super::herdr::contract::{self, HerdrTransport, Witnessed};
use super::herdr::model::{
    ControlPlane, ENDPOINT_MISSING, HerdrCall, HerdrEndpoint, HerdrObservation, HerdrRequest,
};
use super::herdr::observe::{self, RestoreUnverified};
use super::model::{
    HostCapabilities, HostError, HostKind, HostLiveness, HostMutation, HostPresence, HostRefusal,
    HostSessionRef,
};
use super::traits::InteractiveSessionHost;

pub use super::idle_cleanup::{
    CleanupHostRefusal, HostedIdleGuard, HostedIdlePolicy, HostedIdlePort,
    confirm_idle_cleanup_key_pg, eligible_hosted_pg, idle_cleanup_support,
};

pub struct HerdrHost<T: HerdrTransport> {
    endpoint: HerdrEndpoint,
    transport: T,
    next_id: AtomicU64,
    pinned_key_target: Option<super::HerdrTarget>,
}

/// Herdr writes the typed Enter key as a carriage return.
pub(super) fn typed_key_name(key: super::HostKey) -> &'static str {
    use super::HostKey;
    match key {
        HostKey::Enter => "enter",
        HostKey::Escape => "esc",
        HostKey::CtrlU => "ctrl+u",
        HostKey::CtrlE => "ctrl+e",
        HostKey::Left => "left",
        HostKey::Right => "right",
        HostKey::Up => "up",
        HostKey::Down => "down",
        HostKey::Backspace => "backspace",
    }
}

fn pane_id(session: HostSessionRef<'_>) -> Result<&str, HostError> {
    if session.kind != HostKind::Herdr || session.name.trim().is_empty() {
        return Err(HostError::Unsupported(session.kind, "herdr_pane_target"));
    }
    Ok(session.name)
}

const INPUT_GATED: &str = "herdr_input_goes_through_its_mutation_gate";

fn gated() -> Result<HostMutation, HostError> {
    Ok(HostMutation::Refused(HostRefusal::Precondition(
        INPUT_GATED.to_string(),
    )))
}

impl<T: HerdrTransport> HerdrHost<T> {
    #[cfg(any(test, feature = "test-support"))]
    pub fn new_for_test(endpoint: HerdrEndpoint, transport: T) -> Self {
        Self::new(endpoint, transport)
    }

    pub(crate) fn new(endpoint: HerdrEndpoint, transport: T) -> Self {
        Self {
            endpoint,
            transport,
            next_id: AtomicU64::new(1),
            pinned_key_target: None,
        }
    }

    #[cfg(unix)]
    pub(super) fn with_pinned_keys(
        endpoint: HerdrEndpoint,
        transport: T,
        target: super::HerdrTarget,
    ) -> Self {
        Self {
            pinned_key_target: Some(target),
            ..Self::new(endpoint, transport)
        }
    }

    fn next_call(&self, request: HerdrRequest) -> HerdrCall {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        HerdrCall {
            id: format!("adk-{id}"),
            request,
        }
    }

    /// The call, its outcome and the server whose connection answered.
    fn call(&self, request: HerdrRequest) -> (HerdrCall, contract::HerdrOutcome, Witnessed) {
        let call = self.next_call(request);
        let (outcome, witness) = self.transport.call(&call);
        (call, outcome, witness)
    }

    fn exchange<R>(
        &self,
        session: HostSessionRef<'_>,
        request: impl FnOnce(String) -> HerdrRequest,
        adapt: fn(&HerdrCall, contract::HerdrOutcome, &str) -> Result<R, HostError>,
    ) -> Result<R, HostError> {
        let pane = pane_id(session)?;
        let (call, outcome, _) = self.call(request(pane.to_string()));
        adapt(&call, outcome, pane)
    }

    /// The snapshot observation and the server whose connection gave it.
    fn observe_pane(&self, session: HostSessionRef<'_>) -> (HerdrObservation, Witnessed) {
        let Ok(pane) = pane_id(session) else {
            let observation = HerdrObservation::failed(ControlPlane::Reachable);
            return (observation, Err(RestoreUnverified::NoPeer));
        };
        let (call, outcome, witness) = self.call(HerdrRequest::SessionSnapshot {});
        (
            contract::snapshot_observation(&call, outcome, pane),
            witness,
        )
    }

    pub(crate) fn observe(&self, session: HostSessionRef<'_>) -> HerdrObservation {
        let (observation, snapshot_witness) = self.observe_pane(session);
        let (Ok(pane), HostPresence::Present) = (pane_id(session), observation.presence()) else {
            return observation;
        };
        let (call, outcome, process_witness) = self.call(HerdrRequest::PaneProcessInfo {
            pane_id: pane.to_string(),
        });
        let observation = contract::with_process_info(observation, &call, outcome, pane);
        observe::fence_witness(observation, &snapshot_witness, &process_witness)
    }
}

impl<T: HerdrTransport> InteractiveSessionHost for HerdrHost<T> {
    fn kind(&self) -> HostKind {
        HostKind::Herdr
    }

    fn capabilities(&self) -> HostCapabilities {
        HostCapabilities {
            idle_cleanup: cfg!(unix),
            send_text: false,
            send_keys: self.pinned_key_target.is_some(),
            interrupt: false,
            capture_screen: true,
            current_working_dir: true,
            execution_pid: true,
        }
    }

    fn cleanup_idle(
        &self,
        request: super::IdleCleanupRequest<'_>,
    ) -> Result<bool, super::IdleCleanupPreserved> {
        self.idle_cleanup_support().map_err(|why| (why, None))?;
        super::with_tmux_source_authority(request.session_name, request.prove_idle)?;
        Ok(true)
    }

    fn presence(&self, session: HostSessionRef<'_>) -> HostPresence {
        self.observe_pane(session).0.presence()
    }

    fn liveness(&self, session: HostSessionRef<'_>) -> HostLiveness {
        self.observe(session).liveness()
    }

    fn send_text(&self, _: HostSessionRef<'_>, _: &str) -> Result<HostMutation, HostError> {
        gated()
    }

    fn send_keys(
        &self,
        session: HostSessionRef<'_>,
        keys: &[&str],
    ) -> Result<HostMutation, HostError> {
        if let Some(target) = &self.pinned_key_target {
            if session == HostSessionRef::herdr_pane(target.pane_id()) && keys == ["Escape"] {
                return target.interrupt();
            }
            target.discard_pin();
        }
        gated()
    }

    fn interrupt(&self, _: HostSessionRef<'_>) -> Result<HostMutation, HostError> {
        gated()
    }

    fn capture_screen(
        &self,
        session: HostSessionRef<'_>,
        scroll_back: i32,
    ) -> Result<String, HostError> {
        let request = |pane_id: String| contract::capture_request(&pane_id, scroll_back);
        self.exchange(session, request, contract::capture_result)
    }

    fn current_working_dir(
        &self,
        session: HostSessionRef<'_>,
    ) -> Result<Option<PathBuf>, HostError> {
        let request = |pane_id| HerdrRequest::PaneGet { pane_id };
        self.exchange(session, request, contract::working_dir_result)
    }

    fn execution_pid(&self, session: HostSessionRef<'_>) -> Result<Option<u32>, HostError> {
        let request = |pane_id| HerdrRequest::PaneProcessInfo { pane_id };
        self.exchange(session, request, contract::execution_pid_result)
    }

    fn window_title(&self, session: HostSessionRef<'_>) -> Result<Option<String>, HostError> {
        let request = |pane_id| HerdrRequest::PaneGet { pane_id };
        self.exchange(session, request, contract::window_title_result)
    }
    #[cfg(unix)]
    fn verify_stale_turn_execution(&self, target: &super::HerdrTarget) -> bool {
        target.execution_alive()
    }
}

#[cfg(unix)]
impl<T: HerdrTransport> HerdrHost<T> {
    pub(super) fn sweep_idle_workspaces(&self, request: &super::IdleWorkspaceSweep<'_>) {
        use super::herdr_gate::residue::{close_workspace_on, snapshot_on};

        if request.dispatch_in_flight || request.witness.socket != self.endpoint.socket_path() {
            return;
        }
        let snapshot = || snapshot_on(&self.transport, request.witness, &self.next_id).ok();
        let Some(before) = snapshot() else { return };
        for workspace in before.workspaces.iter().flatten() {
            let Some(panes) = idle_workspace_panes(&before, workspace, request) else {
                continue;
            };
            let terminals: Option<Vec<_>> = panes
                .iter()
                .map(|pane| self.idle_pane_terminal(&pane.pane_id, request.witness))
                .collect();
            let Some(terminals) = terminals else { continue };
            let Some(fresh) = snapshot() else { break };
            if !fresh
                .workspaces
                .iter()
                .flatten()
                .any(|present| present == workspace)
                || idle_workspace_panes(&fresh, workspace, request).as_ref() != Some(&panes)
            {
                continue;
            }
            let Some(idle) = workspace_idle_time(&terminals, request.idle_for) else {
                continue;
            };
            if close_workspace_on(
                &self.transport,
                request.witness,
                &self.next_id,
                &workspace.workspace_id,
            ) {
                tracing::info!(workspace = %workspace.label, workspace_id = %workspace.workspace_id,
                    idle_minutes = idle.as_secs() / 60, reason = "pane_tty_idle", "Herdr workspace closed");
            }
        }
    }

    fn idle_pane_terminal(
        &self,
        pane: &str,
        witness: &ServerWitness,
    ) -> Option<(u32, Option<String>)> {
        let (call, outcome, answered) = self.call(HerdrRequest::PaneProcessInfo {
            pane_id: pane.to_owned(),
        });
        if answered.as_ref() != Ok(witness) {
            return None;
        }
        let info = contract::process_info_result(&call, outcome, pane).ok()?;
        let shell = info.shell_pid.filter(|pid| *pid > 0)?;
        let [foreground] = info.foreground_processes.as_deref()? else {
            return None;
        };
        (foreground.pid == shell).then_some((shell, info.tty))
    }
}

#[cfg(unix)]
fn idle_workspace_panes<'a>(
    snapshot: &'a super::herdr::model::HerdrSnapshot,
    workspace: &super::herdr::model::HerdrWorkspace,
    request: &super::IdleWorkspaceSweep<'_>,
) -> Option<Vec<&'a super::herdr::model::HerdrPane>> {
    use crate::services::herdr_launch::unplaced::{candidate_label, other_launch_marker};
    use crate::services::herdr_launch::workspace_marker;

    let bare = workspace.label == request.logical_key;
    let marked_label = workspace
        .launch_token()
        .filter(|_| bare)
        .map(|token| workspace_marker(&workspace.label, token));
    if !candidate_label(request.logical_key, &workspace.label)
        || snapshot.checked_tabs().ok()?.iter().any(|tab| {
            tab.workspace_id == workspace.workspace_id
                && other_launch_marker(request.logical_key, &tab.label)
        })
        || request.current.iter().any(|(id, label)| {
            label == &workspace.label
                || marked_label.as_ref() == Some(label)
                || (bare && !snapshot.panes.iter().any(|pane| &pane.pane_id == id))
        })
    {
        return None;
    }
    let panes: Vec<_> = snapshot
        .panes
        .iter()
        .filter(|pane| pane.workspace_id == workspace.workspace_id)
        .collect();
    (!panes.is_empty()
        && panes.len() == workspace.pane_count as usize
        && panes.iter().all(|pane| {
            !request.current.iter().any(|(id, _)| id == &pane.pane_id)
                && matches!(
                    pane.agent_status.as_deref(),
                    Some("idle" | "done" | "unknown")
                )
        }))
    .then_some(panes)
}

#[cfg(unix)]
fn workspace_idle_time(
    terminals: &[(u32, Option<String>)],
    minimum_idle: std::time::Duration,
) -> Option<std::time::Duration> {
    use std::os::unix::fs::FileTypeExt;
    use std::time::SystemTime;

    let now = SystemTime::now();
    let mut idle = std::time::Duration::MAX;
    for (pid, tty) in terminals {
        let path = tty
            .as_ref()
            .map(PathBuf::from)
            .or_else(|| super::herdr::provenance::shell_tty(*pid))
            .filter(|path| path.starts_with("/dev"))?;
        let meta = std::fs::metadata(path)
            .ok()
            .filter(|meta| meta.file_type().is_char_device())?;
        let youngest = meta.accessed().ok()?.max(meta.modified().ok()?);
        idle = idle.min(now.duration_since(youngest).ok()?);
    }
    (idle > minimum_idle).then_some(idle)
}

/// What `host_for(Herdr)` returns: no endpoint, so every call fails without I/O.
pub(crate) struct UnconfiguredHerdrHost;

fn no_endpoint<R>() -> Result<R, HostError> {
    Err(HostError::Unsupported(HostKind::Herdr, ENDPOINT_MISSING))
}

impl InteractiveSessionHost for UnconfiguredHerdrHost {
    fn kind(&self) -> HostKind {
        HostKind::Herdr
    }

    fn capabilities(&self) -> HostCapabilities {
        HostCapabilities::default()
    }

    fn presence(&self, _session: HostSessionRef<'_>) -> HostPresence {
        HostPresence::ProbeFailed
    }

    fn liveness(&self, _session: HostSessionRef<'_>) -> HostLiveness {
        HostLiveness::ProbeError
    }

    fn send_text(
        &self,
        _session: HostSessionRef<'_>,
        _text: &str,
    ) -> Result<HostMutation, HostError> {
        no_endpoint()
    }

    fn send_keys(
        &self,
        _session: HostSessionRef<'_>,
        _keys: &[&str],
    ) -> Result<HostMutation, HostError> {
        no_endpoint()
    }

    fn interrupt(&self, _session: HostSessionRef<'_>) -> Result<HostMutation, HostError> {
        no_endpoint()
    }

    fn capture_screen(
        &self,
        _session: HostSessionRef<'_>,
        _scroll_back: i32,
    ) -> Result<String, HostError> {
        no_endpoint()
    }

    fn current_working_dir(
        &self,
        _session: HostSessionRef<'_>,
    ) -> Result<Option<PathBuf>, HostError> {
        no_endpoint()
    }

    fn execution_pid(&self, _session: HostSessionRef<'_>) -> Result<Option<u32>, HostError> {
        no_endpoint()
    }
}

#[cfg(test)]
#[path = "herdr_host_tests.rs"]
mod tests;

#[cfg(test)]
#[cfg(windows)]
mod windows_tests {
    use super::*;

    #[test]
    fn an_unconfigured_herdr_host_refuses_every_operation() {
        let host = UnconfiguredHerdrHost;
        let pane = HostSessionRef::herdr_pane("w1-1");
        let missing = || HostError::Unsupported(HostKind::Herdr, ENDPOINT_MISSING);
        assert_eq!(host.capabilities(), HostCapabilities::default());
        assert_eq!(host.presence(pane), HostPresence::ProbeFailed);
        assert_eq!(host.liveness(pane), HostLiveness::ProbeError);
        assert_eq!(host.send_text(pane, "x"), Err(missing()));
        assert_eq!(host.send_keys(pane, &["C-c"]), Err(missing()));
        assert_eq!(host.interrupt(pane), Err(missing()));
        assert_eq!(host.capture_screen(pane, 0), Err(missing()));
        assert_eq!(host.current_working_dir(pane), Err(missing()));
        assert_eq!(host.execution_pid(pane), Err(missing()));
    }
}
