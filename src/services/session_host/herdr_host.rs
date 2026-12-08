#![cfg_attr(not(test), allow(dead_code))]

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use super::herdr::contract::{self, HerdrTransport, ServerWitness, Witnessed};
use super::herdr::model::{
    ControlPlane, ENDPOINT_MISSING, HerdrCall, HerdrEndpoint, HerdrObservation, HerdrRequest,
};
use super::herdr::observe::{self, RESTORE_RESUME_NOT_OFF, RestoreResume, RestoreUnverified};
use super::model::{
    HostCapabilities, HostError, HostKind, HostLiveness, HostMutation, HostPresence, HostRefusal,
    HostSessionRef,
};
use super::traits::InteractiveSessionHost;

/// Herdr pane host over an injected transport. It exists only with a
/// validated endpoint; nothing in production constructs one yet.
pub struct HerdrHost<T: HerdrTransport> {
    endpoint: HerdrEndpoint,
    transport: T,
    next_id: AtomicU64,
    /// E7 reading, taken afresh before every input.
    read_restore: fn(&T, &HerdrEndpoint) -> RestoreResume,
}

/// Paste end marker; a body holding it would close the paste early.
const PASTE_END: &str = "\x1b[201~";
const PASTE_START: &str = "\x1b[200~";

/// The executor's tmux key names mapped to Herdr's; anything else is never sent.
fn herdr_key_name(key: &str) -> Option<&'static str> {
    Some(match key {
        "Enter" => "enter",
        "Escape" => "esc",
        "C-u" => "ctrl+u",
        "C-e" => "ctrl+e",
        "Left" => "left",
        "Right" => "right",
        "BSpace" => "backspace",
        _ => return None,
    })
}

/// Herdr writes the typed Enter key as a carriage return.
pub(super) fn typed_key_name(key: super::HostKey) -> &'static str {
    use super::HostKey;
    match key {
        HostKey::Enter => "enter",
        HostKey::Escape => "esc",
        HostKey::CtrlU => "ctrl+u",
        HostKey::CtrlE => "ctrl+e",
        HostKey::CtrlS => "ctrl+s",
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

fn refused(op: &'static str) -> Result<HostMutation, HostError> {
    Ok(HostMutation::Refused(HostRefusal::Unsupported {
        kind: HostKind::Herdr,
        op,
    }))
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
            read_restore: observe::read_restore_resume,
        }
    }

    #[cfg(test)]
    pub(crate) fn with_restore_reader(
        self,
        read_restore: fn(&T, &HerdrEndpoint) -> RestoreResume,
    ) -> Self {
        Self {
            read_restore,
            ..self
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

    /// E7 before any input: only a fresh read of resume-on-restore off admits it, and only
    /// to the server that reading named, so a replaced server gets nothing.
    fn restore_off(&self) -> Result<ServerWitness, HostMutation> {
        (self.read_restore)(&self.transport, &self.endpoint)
            .admitted_witness()
            .ok_or_else(|| {
                HostMutation::Refused(HostRefusal::Precondition(
                    RESTORE_RESUME_NOT_OFF.to_string(),
                ))
            })
    }

    /// One mutation, after E7, to the server E7 named; `request` is checked first.
    /// Content passes the owner fence first; a refused write sends nothing.
    fn mutate_content(&self, pane: &str, request: HerdrRequest) -> Result<HostMutation, HostError> {
        let mut sent = None;
        let physical = format!("{}#{pane}", self.endpoint.socket_path().display());
        let fence = crate::services::tui_input::writer_lease::content("herdr", &physical, || {
            sent = Some(self.mutate(pane, request));
            Ok(())
        });
        match (fence, sent) {
            (Ok(()), Some(sent)) => sent,
            _ => Ok(HostMutation::Refused(HostRefusal::Precondition(
                "owner_content_fence".to_string(),
            ))),
        }
    }

    fn mutate(&self, pane: &str, request: HerdrRequest) -> Result<HostMutation, HostError> {
        let witness = match self.restore_off() {
            Ok(witness) => witness,
            Err(refusal) => return Ok(refusal),
        };
        let call = self.next_call(request);
        let outcome = self.transport.call_with_witness(&call, &witness);
        contract::mutation_result(&call, outcome, pane)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn send_paste_for_test(
        &self,
        session: HostSessionRef<'_>,
        text: &str,
    ) -> Result<HostMutation, HostError> {
        self.send_paste(session, text)
    }

    /// Prompt text as one bracketed paste, as tmux `paste-buffer -p` delivers it; Herdr
    /// does not bracket `send_text` itself. A body holding the end marker is refused.
    pub(crate) fn send_paste(
        &self,
        session: HostSessionRef<'_>,
        text: &str,
    ) -> Result<HostMutation, HostError> {
        let pane = pane_id(session)?;
        if text.contains(PASTE_END) {
            return Ok(HostMutation::Refused(HostRefusal::Precondition(
                "paste_end_marker_in_text".to_string(),
            )));
        }
        let text = format!("{PASTE_START}{text}{PASTE_END}");
        let pane_id = pane.to_string();
        self.mutate_content(pane, HerdrRequest::PaneSendText { pane_id, text })
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn send_line_for_test(
        &self,
        session: HostSessionRef<'_>,
        text: &str,
    ) -> Result<HostMutation, HostError> {
        self.send_line(session, text)
    }

    /// One line and Enter in a single input, so the text never lands without its Enter.
    /// Herdr brackets the text as a paste when the pane's program turned bracketed paste on.
    pub(crate) fn send_line(
        &self,
        session: HostSessionRef<'_>,
        text: &str,
    ) -> Result<HostMutation, HostError> {
        let pane = pane_id(session)?;
        if text.is_empty() || text.chars().any(char::is_control) {
            return Ok(HostMutation::Refused(HostRefusal::Precondition(
                "line_not_single".to_string(),
            )));
        }
        let request = HerdrRequest::PaneSendInput {
            pane_id: pane.to_string(),
            text: text.to_string(),
            keys: vec!["enter".to_string()],
        };
        self.mutate_content(pane, request)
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
    fn launch_awaits_o_writer(&self) -> bool {
        true
    }

    fn kind(&self) -> HostKind {
        HostKind::Herdr
    }

    // Supported operations, not admission: no production path selects Herdr.
    fn capabilities(&self) -> HostCapabilities {
        HostCapabilities {
            idle_cleanup: false,
            send_text: true,
            send_keys: true,
            interrupt: true,
            capture_screen: true,
            current_working_dir: true,
            execution_pid: true,
        }
    }

    #[cfg(unix)]
    fn sweep_idle_workspaces(&self, request: &super::IdleWorkspaceSweep<'_>) {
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

    fn presence(&self, session: HostSessionRef<'_>) -> HostPresence {
        self.observe_pane(session).0.presence()
    }

    fn liveness(&self, session: HostSessionRef<'_>) -> HostLiveness {
        self.observe(session).liveness()
    }

    fn send_text(
        &self,
        session: HostSessionRef<'_>,
        text: &str,
    ) -> Result<HostMutation, HostError> {
        let pane = pane_id(session)?;
        let request = HerdrRequest::PaneSendText {
            pane_id: pane.to_string(),
            text: text.to_string(),
        };
        self.mutate_content(pane, request)
    }

    /// Every key is mapped before any I/O; one unknown key sends none of them.
    fn send_keys(
        &self,
        session: HostSessionRef<'_>,
        keys: &[&str],
    ) -> Result<HostMutation, HostError> {
        let pane = pane_id(session)?;
        let mapped: Option<Vec<String>> = keys
            .iter()
            .map(|key| herdr_key_name(key).map(str::to_string))
            .collect();
        let Some(keys) = mapped.filter(|keys| !keys.is_empty()) else {
            return refused("send_keys");
        };
        let pane_id = pane.to_string();
        self.mutate(pane, HerdrRequest::PaneSendKeys { pane_id, keys })
    }

    fn interrupt(&self, session: HostSessionRef<'_>) -> Result<HostMutation, HostError> {
        let pane = pane_id(session)?;
        let request = HerdrRequest::PaneSendKeys {
            pane_id: pane.to_string(),
            keys: vec!["ctrl+c".to_string()],
        };
        self.mutate(pane, request)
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
}

#[cfg(unix)]
impl<T: HerdrTransport> HerdrHost<T> {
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
    use crate::services::herdr_launch::unplaced::candidate_label;
    use crate::services::herdr_launch::workspace_marker;

    let bare = workspace.label == request.logical_key;
    let marked_label = workspace
        .launch_token()
        .filter(|_| bare)
        .map(|token| workspace_marker(&workspace.label, token));
    if !candidate_label(request.logical_key, &workspace.label)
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
    fn launch_awaits_o_writer(&self) -> bool {
        true
    }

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
