//! Host executor for Claude TUI input: the target, a gate checked before every
//! pane mutation, and typed outcomes. A confirmed tmux session takes keys; a recorded
//! Herdr pane takes them only through its own gate.

#[cfg(unix)]
pub mod busy;
#[cfg(unix)]
pub use busy::{BusyOperation, BusyOutcome};
mod transport;
pub use transport::InputTransport;

use super::input::{
    POST_LITERAL_SETTLE, POST_PASTE_BUFFER_SETTLE, PROMPT_READY_CANCELLED_ERROR,
    PromptReadinessKind, TuiInputAction, ensure_tmux_success, literal_action_needs_post_settle,
    prompt_marker_confirms_prompt_ready, prompt_readiness_snapshot_from_capture,
};
use super::startup_dialog::detect_claude_startup_dialog;
#[cfg(any(test, feature = "test-support"))]
use crate::db::dispatched_sessions::hosted_execution::HostedExecution;
use crate::services::provider::session_probe::SessionLiveness;
use crate::services::provider::{CancelToken, cancel_requested};
use crate::services::session_host::{
    AuthorizedHostTarget, HerdrGateRefusal, HerdrMutation, HerdrTarget, HostError, HostKey,
    HostKind, HostMutation, SubmitPayload, TmuxHost, host_for,
};
#[cfg(any(test, feature = "test-support"))]
use crate::services::session_host::{ResolvedSessionTarget, TargetHost, herdr_endpoints};
use crate::services::tmux_common::tmux_capture_indicates_claude_tui_interactive_modal;
use std::process::Output;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InputTarget {
    /// A confirmed tmux session.
    Tmux(String),
    /// A recorded Herdr pane; it takes keys only through its own gate.
    Herdr(HerdrTarget),
    Refused(InputRefusal),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputRefusal {
    Unsupported(HostKind),
    Unknown,
    /// The readiness budget ended on an idle source that proves no boundary; no look clears it.
    Unproven(super::readiness::Unproven),
    /// The readiness budget ended on a wait a later look may clear, and why.
    Waits(super::readiness::WaitCause),
    Conflict,
    IdentityMismatch,
    Composer(crate::services::tui_input::submission::Refusal),
    Herdr(HerdrGateRefusal),
}

impl InputTarget {
    #[cfg(any(test, feature = "test-support"))]
    pub fn legacy_tmux_for_test(session_name: &str) -> Self {
        Self::legacy_tmux(session_name)
    }

    /// A legacy tmux caller already confirmed the session's host.
    pub(crate) fn legacy_tmux(session_name: &str) -> Self {
        Self::Tmux(session_name.to_string())
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn from_hosted_target_for_test(
        target: &ResolvedSessionTarget,
        stored: &HostedExecution,
    ) -> Self {
        Self::from_host(&target.host, Some(stored))
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn from_host(host: &TargetHost, stored: Option<&HostedExecution>) -> Self {
        match host {
            TargetHost::Known {
                kind: HostKind::Tmux,
                name,
                ..
            } => Self::Tmux(name.clone()),
            TargetHost::Known {
                kind: HostKind::Herdr,
                name,
                ..
            } => match stored.and_then(|record| herdr_endpoints().target(record)) {
                Some(herdr) if herdr.pane_id() == name.as_str() => Self::Herdr(herdr),
                Some(_) => Self::Refused(InputRefusal::Conflict),
                None => Self::Refused(InputRefusal::Unsupported(HostKind::Herdr)),
            },
            TargetHost::Known { kind, .. } => Self::Refused(InputRefusal::Unsupported(*kind)),
            TargetHost::Unknown(_) => Self::Refused(InputRefusal::Unknown),
            TargetHost::Conflict { .. } => Self::Refused(InputRefusal::Conflict),
        }
    }

    /// The session a tmux-only path may drive; a Herdr pane is not one.
    pub(crate) fn tmux_session(&self) -> Result<&str, InputRefusal> {
        match self {
            Self::Tmux(session) => Ok(session),
            Self::Herdr(_) => Err(InputRefusal::Unsupported(HostKind::Herdr)),
            Self::Refused(refusal) => Err(*refusal),
        }
    }

    /// Legacy keys may follow a stopped plan only on a confirmed tmux target
    /// that no gate refused; anywhere else nothing more is sent.
    pub(crate) fn keys_may_follow(&self, run: &InputRun) -> bool {
        matches!(self, Self::Tmux(_))
            && !matches!(
                run,
                InputRun::Refused(_)
                    | InputRun::Indeterminate {
                        cause: StopCause::Refused(_),
                        ..
                    }
            )
    }
}

/// Checked before every pane mutation; the execution validator implements it.
pub trait MutationGate {
    fn admit(&self, session: &str) -> Result<(), InputRefusal>;
    /// A cancel key only stops work; a gate may admit it where it admits no other input.
    fn admit_cancel(&self, session: &str) -> Result<(), InputRefusal> {
        self.admit(session)
    }
    /// The whole judgment again for a retried Enter; it stands only if `writes`, the gate's
    /// write count the plan's last write made, is still the latest write and went to that server.
    fn readmit(&self, session: &str, _writes: u64) -> Result<(), InputRefusal> {
        self.admit(session)
    }
    /// How many writes this gate has sent; read under an admission, before its send.
    fn writes(&self) -> u64 {
        0
    }
    /// Drops an admission no send will use.
    fn discard(&self) {}
}

/// Herdr's gate judges each write and pins the judgment for the send right after it.
impl MutationGate for HerdrTarget {
    fn admit(&self, session: &str) -> Result<(), InputRefusal> {
        self.admit_as(session, HerdrMutation::Input)
    }

    fn admit_cancel(&self, session: &str) -> Result<(), InputRefusal> {
        self.admit_as(session, HerdrMutation::Cancel)
    }

    fn readmit(&self, session: &str, writes: u64) -> Result<(), InputRefusal> {
        if session != self.pane_id() {
            self.discard_pin();
            return Err(InputRefusal::Conflict);
        }
        self.pin_after_write(writes).map_err(InputRefusal::Herdr)
    }

    fn writes(&self) -> u64 {
        self.writes_sent()
    }

    fn discard(&self) {
        self.discard_pin();
    }
}

impl HerdrTarget {
    fn admit_as(&self, session: &str, mutation: HerdrMutation) -> Result<(), InputRefusal> {
        if session != self.pane_id() {
            self.discard_pin();
            return Err(InputRefusal::Conflict);
        }
        self.pin(mutation).map_err(InputRefusal::Herdr)
    }
}

/// Legacy tmux keeps no stored execution evidence to re-check, so it admits.
pub struct LegacyTmuxGate;

impl MutationGate for LegacyTmuxGate {
    fn admit(&self, _session: &str) -> Result<(), InputRefusal> {
        Ok(())
    }
}

pub(crate) struct TmuxInput;

impl InputTransport for TmuxInput {
    fn send_literal(&mut self, session: &str, text: &str) -> Result<Output, String> {
        TmuxHost.send_literal(session, text)
    }

    fn load_buffer(&mut self, buffer: &str, text: &str) -> Result<Output, String> {
        TmuxHost.load_buffer(buffer, text)
    }

    fn paste_buffer(
        &mut self,
        session: &str,
        buffer: &str,
        delete: bool,
    ) -> Result<Output, String> {
        TmuxHost.paste_buffer(session, buffer, delete)
    }

    fn send_keys(&mut self, session: &str, keys: &[HostKey]) -> Result<Output, String> {
        TmuxHost.send_host_keys(session, keys)
    }

    fn capture(&mut self, session: &str, scroll_back: i32) -> Option<String> {
        TmuxHost.capture_raw(session, scroll_back)
    }

    fn capture_draft(&mut self, session: &str) -> Option<String> {
        #[cfg(any(test, feature = "test-support"))]
        if let Some(program) = spy::draft_route(session) {
            return capture_draft_with(program, session, DRAFT_CAPTURE_TIMEOUT);
        }
        capture_draft_with("tmux", session, DRAFT_CAPTURE_TIMEOUT)
    }

    fn pane_alive(&mut self, session: &str) -> bool {
        crate::services::tmux_diagnostics::tmux_session_has_live_pane(session)
    }

    fn present(&mut self, session: &str) -> bool {
        TmuxHost.legacy_has_session(session)
    }

    fn retire(&mut self, session: &str, reason_code: &str, reason: &str) {
        crate::services::termination_audit::record_termination_for_tmux(
            session,
            None,
            "claude_tui_provider",
            reason_code,
            Some(reason),
            None,
        );
        crate::services::tmux_diagnostics::record_tmux_exit_reason(session, reason);
        TmuxHost.kill(session, reason);
    }
}

/// Input to a Herdr pane: each write goes out under the judgment its gate pinned just
/// before it, and retire kills nothing.
pub struct HerdrInput<'a> {
    target: &'a HerdrTarget,
    buffers: std::collections::HashMap<String, String>,
}

impl<'a> HerdrInput<'a> {
    #[cfg(any(test, feature = "test-support"))]
    pub fn new_for_test(target: &'a HerdrTarget) -> Self {
        Self::new(target)
    }

    pub(crate) fn new(target: &'a HerdrTarget) -> Self {
        Self {
            target,
            buffers: Default::default(),
        }
    }
    fn submit(&self, payload: SubmitPayload<'_>) -> Result<Output, String> {
        herdr_written(
            host_for(HostKind::Herdr)
                .submit(AuthorizedHostTarget::herdr(self.target), payload)
                .into_herdr(),
        )
    }
}

/// How a Herdr write failure begins when no byte reached the pane.
const HERDR_UNSENT: &str = "herdr input not sent";

/// A Herdr write as the executor's process-shaped result: only a confirmed write succeeds.
fn herdr_written(result: Result<HostMutation, HostError>) -> Result<Output, String> {
    match result {
        Ok(HostMutation::Confirmed) => Ok(Output {
            status: Default::default(),
            stdout: Vec::new(),
            stderr: Vec::new(),
        }),
        Ok(HostMutation::Refused(refusal)) => Err(format!("{HERDR_UNSENT}: refused {refusal:?}")),
        Ok(HostMutation::Indeterminate(detail)) => {
            Err(format!("herdr input may have landed: {detail}"))
        }
        Err(HostError::Transport(error)) => Err(format!("{HERDR_UNSENT}: {error}")),
        Err(error) => Err(format!("herdr input failed: {error:?}")),
    }
}

impl InputTransport for HerdrInput<'_> {
    fn send_literal(&mut self, _session: &str, text: &str) -> Result<Output, String> {
        self.submit(SubmitPayload::Literal(text))
    }

    /// Kept here until its paste, which is judged again; nothing reaches the pane.
    fn load_buffer(&mut self, buffer: &str, text: &str) -> Result<Output, String> {
        self.target.discard_pin();
        self.buffers.insert(buffer.to_string(), text.to_string());
        herdr_written(Ok(HostMutation::Confirmed))
    }

    fn paste_buffer(&mut self, _s: &str, buffer: &str, _delete: bool) -> Result<Output, String> {
        let text = self.buffers.remove(buffer);
        let text = text.ok_or_else(|| format!("herdr paste of unknown buffer {buffer}"))?;
        self.submit(SubmitPayload::BracketedText(&text))
    }

    fn send_keys(&mut self, _session: &str, keys: &[HostKey]) -> Result<Output, String> {
        self.submit(SubmitPayload::Keys(keys))
    }

    fn capture(&mut self, _session: &str, scroll_back: i32) -> Option<String> {
        self.target.capture(scroll_back)
    }

    fn pane_alive(&mut self, _session: &str) -> bool {
        self.target.execution_alive()
    }

    fn present(&mut self, _session: &str) -> bool {
        self.target.present()
    }

    /// Herdr has no kill here; the pane and its execution stay as they are.
    fn retire(&mut self, session: &str, reason_code: &str, _reason: &str) {
        tracing::warn!(pane = session, reason_code, "herdr pane retire refused");
    }
}

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    static INJECTED: std::cell::RefCell<Option<Box<dyn InputTransport>>> =
        const { std::cell::RefCell::new(None) };
}

fn with_transport<R>(operation: impl FnOnce(&mut dyn InputTransport) -> R) -> R {
    #[cfg(any(test, feature = "test-support"))]
    if let Some(mut injected) = INJECTED.with(|slot| slot.borrow_mut().take()) {
        let result = operation(injected.as_mut());
        INJECTED.with(|slot| *slot.borrow_mut() = Some(injected));
        return result;
    }
    operation(&mut TmuxInput)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InputRun {
    Applied,
    /// Nothing reached the pane.
    Refused(InputRefusal),
    Cancelled {
        confirmed: usize,
    },
    /// The submit fence was crossed or a send may have landed; no retry or cleanup follows.
    Indeterminate {
        confirmed: usize,
        cause: StopCause,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StopCause {
    Refused(InputRefusal),
    Send(String),
}

impl InputRun {
    /// No byte reached the pane: refused before any write, or a first Herdr write never sent.
    pub fn unsent(&self) -> bool {
        match self {
            Self::Refused(_) => true,
            Self::Indeterminate {
                confirmed: 0,
                cause: StopCause::Send(error),
            } => error.starts_with(HERDR_UNSENT),
            _ => false,
        }
    }

    /// The `Result` legacy tmux callers return, with their original error text.
    pub fn into_legacy(self) -> Result<(), String> {
        match self {
            Self::Applied => Ok(()),
            Self::Cancelled { .. } => Err(PROMPT_READY_CANCELLED_ERROR.to_string()),
            Self::Indeterminate {
                cause: StopCause::Send(error),
                ..
            } => Err(error),
            Self::Refused(refusal)
            | Self::Indeterminate {
                cause: StopCause::Refused(refusal),
                ..
            } => Err(refused_message(refusal)),
        }
    }
}

fn refused_message(refusal: InputRefusal) -> String {
    format!("claude tui input refused before mutation: {refusal:?}")
}

/// Runs `actions` on `target`, admitting every pane mutation through `gate`.
pub fn run_plan(
    target: &InputTarget,
    gate: &dyn MutationGate,
    transport: &mut dyn InputTransport,
    actions: &[TuiInputAction],
    cancel_token: Option<&CancelToken>,
) -> InputRun {
    let session = match target {
        InputTarget::Tmux(session) => session.as_str(),
        InputTarget::Herdr(herdr) => herdr.pane_id(),
        InputTarget::Refused(refusal) => return InputRun::Refused(*refusal),
    };
    execute(
        session,
        gate,
        transport,
        actions,
        cancel_token,
        Protocol::Claude,
        |action, next, confirmed| {
            if literal_action_needs_post_settle(action, next) {
                check_cancel(cancel_token, confirmed)?;
                std::thread::sleep(POST_LITERAL_SETTLE);
            }
            #[cfg(any(test, feature = "test-support"))]
            spy::after_action(target, action);
            Ok(())
        },
    )
    .run
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Protocol {
    Claude,
    Codex,
    GuardedCodex,
}

pub(crate) enum Step<'a> {
    Literal(&'a str),
    Paste(&'a str),
    Key(HostKey),
    Backspace(usize),
}

pub(crate) trait PlanAction {
    fn step(&self) -> Step<'_>;
    fn success(&self, output: Output) -> Result<(), String>;
}

impl PlanAction for TuiInputAction {
    fn step(&self) -> Step<'_> {
        match self {
            Self::Literal(text) => Step::Literal(text),
            Self::PasteBuffer(text) => Step::Paste(text),
            Self::Enter => Step::Key(HostKey::Enter),
            Self::Escape => Step::Key(HostKey::Escape),
            Self::CtrlU => Step::Key(HostKey::CtrlU),
            Self::Left => Step::Key(HostKey::Left),
            Self::Right => Step::Key(HostKey::Right),
            Self::Backspace(count) => Step::Backspace(*count),
        }
    }

    fn success(&self, output: Output) -> Result<(), String> {
        ensure_tmux_success(output, self)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PlanRun {
    pub(crate) run: InputRun,
    pub(crate) composer_mutated: bool,
    pub(crate) enter_attempted: bool,
}

impl PlanRun {
    pub(crate) fn untouched(run: InputRun) -> Self {
        Self {
            run,
            composer_mutated: false,
            enter_attempted: false,
        }
    }
}

pub(crate) fn execute<A: PlanAction>(
    session: &str,
    gate: &dyn MutationGate,
    transport: &mut dyn InputTransport,
    actions: &[A],
    cancel_token: Option<&CancelToken>,
    protocol: Protocol,
    after: impl Fn(&A, Option<&A>, usize) -> Result<(), InputRun>,
) -> PlanRun {
    let mut plan = Plan {
        session,
        gate,
        transport,
        cancel_token,
        protocol,
        confirmed: 0,
        written: 0,
        outcome: PlanRun::untouched(InputRun::Applied),
    };
    for (index, action) in actions.iter().enumerate() {
        if let Err(stopped) = plan
            .step(action)
            .and_then(|()| after(action, actions.get(index + 1), plan.confirmed))
        {
            plan.outcome.run = stopped;
            break;
        }
    }
    plan.outcome
}

fn check_cancel(cancel_token: Option<&CancelToken>, confirmed: usize) -> Result<(), InputRun> {
    if cancel_requested(cancel_token) {
        Err(InputRun::Cancelled { confirmed })
    } else {
        Ok(())
    }
}

struct Plan<'a> {
    session: &'a str,
    gate: &'a dyn MutationGate,
    transport: &'a mut dyn InputTransport,
    cancel_token: Option<&'a CancelToken>,
    protocol: Protocol,
    confirmed: usize,
    written: u64,
    outcome: PlanRun,
}

impl Plan<'_> {
    fn step(&mut self, action: &impl PlanAction) -> Result<(), InputRun> {
        self.check_cancel()?;
        let session = self.session;
        match action.step() {
            Step::Literal(text) => self.write(action, None, |t| t.send_literal(session, text))?,
            Step::Paste(text) => {
                let prefix = if self.protocol == Protocol::Claude {
                    "agentdesk-tui-input"
                } else {
                    "agentdesk-codex-tui-input"
                };
                let buffer = format!("{prefix}-{}", uuid::Uuid::new_v4());
                admit_after(self.gate, self.session, self.confirmed, false)?;
                self.send(action, |t| t.load_buffer(&buffer, text))?;
                self.check_cancel()?;
                self.write(action, None, |t| t.paste_buffer(session, &buffer, true))?;
                if self.protocol == Protocol::Claude {
                    std::thread::sleep(POST_PASTE_BUFFER_SETTLE);
                    self.check_cancel()?;
                }
            }
            Step::Key(key) => {
                if key == HostKey::Enter && self.protocol == Protocol::Codex {
                    std::thread::sleep(PROMPT_INPUT_BEFORE_ENTER_SETTLE);
                    self.check_cancel()?;
                }
                self.write(action, Some(key), |t| t.send_keys(session, &[key]))?;
            }
            Step::Backspace(mut remaining) => {
                while remaining > 0 {
                    let batch = [HostKey::Backspace; 32];
                    let count = remaining.min(batch.len());
                    remaining -= count;
                    self.write(action, Some(HostKey::Backspace), |t| {
                        t.send_keys(session, &batch[..count])
                    })?;
                }
            }
        }
        Ok(())
    }

    fn check_cancel(&self) -> Result<(), InputRun> {
        check_cancel(self.cancel_token, self.confirmed)
    }

    fn send(
        &mut self,
        action: &impl PlanAction,
        op: impl FnOnce(&mut dyn InputTransport) -> Result<Output, String>,
    ) -> Result<(), InputRun> {
        op(self.transport)
            .and_then(|output| action.success(output))
            .map_err(|error| InputRun::Indeterminate {
                confirmed: self.confirmed,
                cause: StopCause::Send(error),
            })
    }

    fn write(
        &mut self,
        action: &impl PlanAction,
        key: Option<HostKey>,
        op: impl FnOnce(&mut dyn InputTransport) -> Result<Output, String>,
    ) -> Result<(), InputRun> {
        let enter = key == Some(HostKey::Enter);
        let claude = self.protocol == Protocol::Claude;
        if claude && enter {
            if let Err(refusal) = self.gate.admit(self.session) {
                self.readmit_enter(refusal)?;
            }
        } else {
            admit_after(
                self.gate,
                self.session,
                self.confirmed,
                claude && key == Some(HostKey::Escape),
            )?;
        }
        self.outcome.enter_attempted |= enter;
        self.outcome.composer_mutated |= self.protocol == Protocol::GuardedCodex && key.is_none();
        if claude {
            self.written = self.gate.writes() + 1;
        }
        self.send(action, op)?;
        self.outcome.composer_mutated |= key.is_none();
        self.confirmed += 1;
        Ok(())
    }

    /// After a write, an Enter refused on a transient pane gap is judged whole again a few
    /// times within a short budget; every earlier attempt was refused unsent.
    fn readmit_enter(&self, first: InputRefusal) -> Result<(), InputRun> {
        let started = std::time::Instant::now();
        let (mut refusal, mut attempts) = (first, 0);
        while self.confirmed > 0
            && transient_pane_gap(refusal)
            && attempts < ENTER_READMITS
            && started.elapsed() + ENTER_READMIT_GAP < ENTER_READMIT_BUDGET
        {
            self.check_cancel()?;
            std::thread::sleep(ENTER_READMIT_GAP);
            self.check_cancel()?;
            attempts += 1;
            if let Err(next) = self.gate.readmit(self.session, self.written) {
                refusal = next;
                continue;
            }
            // A judgment that came back past the budget is not used, however it ended.
            if started.elapsed() > ENTER_READMIT_BUDGET {
                self.gate.discard();
                break;
            }
            tracing::info!(session = self.session, ?first, attempts, "enter readmitted");
            return self.check_cancel().inspect_err(|_| self.gate.discard());
        }
        tracing::info!(
            session = self.session,
            ?first,
            ?refusal,
            attempts,
            "enter refused"
        );
        Err(refused_after(refusal, self.confirmed))
    }
}

pub(crate) const PROMPT_INPUT_BEFORE_ENTER_SETTLE: std::time::Duration =
    std::time::Duration::from_millis(200);

/// Enter re-admission: attempts, the pause before each, and the bound from the first refusal.
const ENTER_READMITS: usize = 3;
const ENTER_READMIT_GAP: std::time::Duration = std::time::Duration::from_millis(250);
const ENTER_READMIT_BUDGET: std::time::Duration = std::time::Duration::from_secs(1);

fn transient_pane_gap(refusal: InputRefusal) -> bool {
    matches!(
        refusal,
        InputRefusal::Herdr(HerdrGateRefusal::PaneUnverified { transient: true })
    )
}

fn admit_after(
    gate: &dyn MutationGate,
    session: &str,
    confirmed: usize,
    cancel: bool,
) -> Result<(), InputRun> {
    let admitted = if cancel {
        gate.admit_cancel(session)
    } else {
        gate.admit(session)
    };
    admitted.map_err(|refusal| refused_after(refusal, confirmed))
}

fn refused_after(refusal: InputRefusal, confirmed: usize) -> InputRun {
    match confirmed {
        0 => InputRun::Refused(refusal),
        confirmed => InputRun::Indeterminate {
            confirmed,
            cause: StopCause::Refused(refusal),
        },
    }
}

/// Gated multi-key sends: each group is one send and keeps its legacy error name.
#[cfg(unix)]
pub(crate) struct KeyGroups<'a> {
    pub(crate) session: &'a str,
    gate: &'a dyn MutationGate,
    cancel_token: Option<&'a CancelToken>,
    confirmed: usize,
}

#[cfg(unix)]
impl<'a> KeyGroups<'a> {
    pub(crate) fn new(
        session: &'a str,
        gate: &'a dyn MutationGate,
        cancel_token: Option<&'a CancelToken>,
    ) -> Self {
        Self {
            session,
            gate,
            cancel_token,
            confirmed: 0,
        }
    }

    pub(crate) fn check_cancel(&self) -> Result<(), InputRun> {
        check_cancel(self.cancel_token, self.confirmed)
    }

    pub(crate) fn send(&mut self, keys: &[HostKey], name: &str) -> Result<(), InputRun> {
        let cancel = !keys.is_empty() && keys.iter().all(|key| *key == HostKey::Escape);
        admit_after(self.gate, self.session, self.confirmed, cancel)?;
        let session = self.session;
        with_transport(|transport| transport.send_keys(session, keys))
            .and_then(|output| ensure_named_success(output, name))
            .map_err(|error| InputRun::Indeterminate {
                confirmed: self.confirmed,
                cause: StopCause::Send(error),
            })?;
        self.confirmed += 1;
        Ok(())
    }
}

pub(crate) fn ensure_named_success(output: Output, name: &str) -> Result<(), String> {
    if output.status.success() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
    if stderr.is_empty() {
        Err(format!("tmux send {name} failed: {}", output.status))
    } else {
        Err(format!("tmux send {name} failed: {stderr}"))
    }
}

/// A plan on a Herdr pane: its own gate admits each write and pins the server for it.
#[cfg_attr(not(test), allow(dead_code))]
pub fn run_herdr(
    target: &HerdrTarget,
    actions: &[TuiInputAction],
    cancel_token: Option<&CancelToken>,
) -> InputRun {
    let mut input = HerdrInput::new(target);
    let plan_target = InputTarget::Herdr(target.clone());
    run_plan(&plan_target, target, &mut input, actions, cancel_token)
}

/// A plan on the legacy tmux session of `session_name`.
pub(crate) fn run_legacy(
    session_name: &str,
    actions: &[TuiInputAction],
    cancel_token: Option<&CancelToken>,
) -> InputRun {
    let target = InputTarget::legacy_tmux(session_name);
    with_transport(|transport| run_plan(&target, &LegacyTmuxGate, transport, actions, cancel_token))
}

/// Bounds the draft-protection capture of a pane.
const DRAFT_CAPTURE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

/// The last 80 rows with `-e`, so a faint placeholder stays apart from typed text; `program` is
/// tmux outside tests.
pub(crate) fn capture_draft_with(
    program: impl AsRef<std::ffi::OsStr>,
    session: &str,
    timeout: std::time::Duration,
) -> Option<String> {
    TmuxHost.capture_draft_with(program, session, timeout)
}

/// The legacy tmux session as the draft-protection reader needs it.
pub fn observe_draft(session_name: &str) -> Option<String> {
    with_transport(|transport| transport.capture_draft(session_name))
}

/// Capture, then liveness, of the legacy tmux session: the order input reads them.
pub(crate) fn observe_legacy(session_name: &str, scroll_back: i32) -> (Option<String>, bool) {
    with_transport(|transport| {
        let capture = transport.capture(session_name, scroll_back);
        (capture, transport.pane_alive(session_name))
    })
}

pub(crate) fn legacy_pane_alive(session_name: &str) -> bool {
    with_transport(|transport| transport.pane_alive(session_name))
}

pub(crate) fn legacy_present(session_name: &str) -> bool {
    with_transport(|transport| transport.present(session_name))
}

#[cfg(unix)]
pub(crate) fn legacy_retire(session_name: &str, reason_code: &str, reason: &str) {
    with_transport(|transport| transport.retire(session_name, reason_code, reason));
}

pub(crate) fn legacy_load_buffer(buffer: &str, text: &str) -> Result<Output, String> {
    with_transport(|transport| transport.load_buffer(buffer, text))
}

/// One pane write on the legacy tmux session, admitted by the gate first.
pub(crate) fn legacy_write(
    session_name: &str,
    write: impl FnOnce(&mut dyn InputTransport) -> Result<Output, String>,
) -> Result<Output, String> {
    LegacyTmuxGate
        .admit(session_name)
        .map_err(refused_message)?;
    with_transport(write)
}

/// A pane read; `Truncated` is a host saying it cut the text.
#[cfg_attr(not(test), allow(dead_code))]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostCapture {
    Complete(String),
    Truncated,
    Unavailable,
}

/// Executor result a follow-up consumes; never folded into a generic error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostInputOutcome {
    Cleared,
    ReadySameExecution,
    Busy,
    PersistentDraft,
    UnknownTranscript,
    Refused(InputRefusal),
    Indeterminate {
        confirmed: usize,
    },
    Cancelled,
    /// Only a confirmed tmux session that reads dead.
    LegacyRecreateEligible,
}

#[cfg_attr(not(test), allow(dead_code))]
impl HostInputOutcome {
    pub(crate) fn allows_submit(&self) -> bool {
        matches!(self, Self::Cleared | Self::ReadySameExecution)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn allows_recreate_for_test(&self) -> bool {
        self.allows_recreate()
    }

    /// Only this hands recreation to the existing launch owner.
    pub(crate) fn allows_recreate(&self) -> bool {
        matches!(self, Self::LegacyRecreateEligible)
    }

    /// The outcome of a plan that stopped before applying every step.
    pub(crate) fn from_stopped_run(run: &InputRun) -> Option<Self> {
        match run {
            InputRun::Applied => None,
            InputRun::Refused(refusal) => Some(Self::Refused(*refusal)),
            InputRun::Cancelled { .. } => Some(Self::Cancelled),
            InputRun::Indeterminate { confirmed, .. } => Some(Self::Indeterminate {
                confirmed: *confirmed,
            }),
        }
    }
}

/// Readiness from one observation. A blind, truncated or failed read is never
/// ready, and only a confirmed tmux session that reads dead may be recreated.
#[cfg_attr(not(test), allow(dead_code))]
pub fn classify(
    target: &InputTarget,
    liveness: SessionLiveness,
    capture: &HostCapture,
) -> HostInputOutcome {
    if let InputTarget::Refused(refusal) = target {
        return HostInputOutcome::Refused(*refusal);
    }
    match liveness {
        SessionLiveness::Alive => {}
        SessionLiveness::Missing if matches!(target, InputTarget::Tmux(_)) => {
            return HostInputOutcome::LegacyRecreateEligible;
        }
        SessionLiveness::Missing => {
            return HostInputOutcome::Refused(InputRefusal::Herdr(
                HerdrGateRefusal::PaneUnverified { transient: false },
            ));
        }
        SessionLiveness::Unknown | SessionLiveness::ProbeFailed => {
            return HostInputOutcome::Refused(InputRefusal::Unknown);
        }
    }
    let HostCapture::Complete(text) = capture else {
        return HostInputOutcome::UnknownTranscript;
    };
    let snapshot = prompt_readiness_snapshot_from_capture(Some(text), true);
    // A mounted dialog takes Enter as its answer, whatever else the pane shows.
    if tmux_capture_indicates_claude_tui_interactive_modal(&snapshot.pane_tail)
        || detect_claude_startup_dialog(&snapshot.pane_tail).is_some()
    {
        HostInputOutcome::Busy
    } else if snapshot.prompt_draft_detected {
        HostInputOutcome::PersistentDraft
    } else if prompt_marker_confirms_prompt_ready(PromptReadinessKind::Followup, &snapshot) {
        HostInputOutcome::ReadySameExecution
    } else {
        HostInputOutcome::Busy
    }
}

#[cfg(any(test, feature = "test-support"))]
pub(crate) use spy::exit;
#[cfg(all(any(test, feature = "test-support"), unix))]
pub use spy::{FakeDraftPane, watch_actions};
#[cfg(any(test, feature = "test-support"))]
pub use spy::{SpyGuard, SpyState};

/// Recording transport the Claude TUI input tests install in place of tmux.
#[cfg(any(test, feature = "test-support"))]
mod spy {
    use std::cell::RefCell;
    use std::collections::VecDeque;
    use std::rc::Rc;

    use super::*;
    use crate::services::session_host::tmux_key_name;

    type ActionHook = std::sync::Arc<dyn Fn(&TuiInputAction) + Send + Sync>;
    type ActionHooks = Vec<(HerdrTarget, ActionHook)>;
    static ACTION_HOOKS: std::sync::LazyLock<std::sync::Mutex<ActionHooks>> =
        std::sync::LazyLock::new(Default::default);

    #[cfg(unix)]
    pub struct ActionWatch(HerdrTarget);
    #[cfg(unix)]
    impl Drop for ActionWatch {
        fn drop(&mut self) {
            ACTION_HOOKS
                .lock()
                .unwrap()
                .retain(|(pane, _)| pane != &self.0);
        }
    }
    #[cfg(unix)]
    pub fn watch_actions(
        target: HerdrTarget,
        hook: impl Fn(&TuiInputAction) + Send + Sync + 'static,
    ) -> ActionWatch {
        ACTION_HOOKS
            .lock()
            .unwrap()
            .push((target.clone(), std::sync::Arc::new(hook)));
        ActionWatch(target)
    }
    pub(super) fn after_action(target: &InputTarget, action: &TuiInputAction) {
        let InputTarget::Herdr(target) = target else {
            return;
        };
        let hook = ACTION_HOOKS
            .lock()
            .unwrap()
            .iter()
            .find(|(pane, _)| pane == target)
            .map(|(_, hook)| hook.clone());
        if let Some(hook) = hook {
            hook(action);
        }
    }

    #[derive(Default)]
    pub struct SpyState {
        pub calls: Vec<String>,
        /// Answer for the n-th send (load, literal, paste or keys), counted from 0.
        pub fail_send: Option<(usize, Result<Output, String>)>,
        pub captures: VecDeque<Option<String>>,
        /// Captures after the first payload send, independent of readiness's read count.
        pub captures_after_send: Option<VecDeque<Option<String>>>,
        pub draft_capture_at: Option<(usize, Option<String>)>,
        pub dead: bool,
        pub absent: bool,
        pub sends: usize,
        /// Cancels this token when the n-th (from 1) call with this prefix is recorded.
        pub cancel_on: Option<(&'static str, usize, std::sync::Arc<CancelToken>)>,
        /// Sees each send (load, literal, paste or keys) just before the pane would receive it.
        pub on_send: Option<SendHook>,
        /// The fixture may publish its provider startup before the first input liveness read.
        pub on_alive: Option<SendHook>,
    }

    pub(crate) type SendHook = Box<dyn FnMut(&str)>;

    pub(crate) struct Spy(pub Rc<RefCell<SpyState>>);

    impl SpyState {
        fn capture(&mut self) -> Option<String> {
            if self.sends > 0
                && let Some(after) = &mut self.captures_after_send
            {
                return after.pop_front().flatten();
            }
            self.captures.pop_front().flatten()
        }

        fn record(&mut self, call: String) {
            self.calls.push(call);
            if let Some((prefix, nth, token)) = &self.cancel_on
                && self.calls.iter().filter(|c| c.starts_with(prefix)).count() == *nth
                && self.calls.last().is_some_and(|c| c.starts_with(prefix))
            {
                token
                    .cancelled
                    .store(true, std::sync::atomic::Ordering::Relaxed);
            }
        }
    }

    impl Spy {
        fn send(&mut self, call: String) -> Result<Output, String> {
            let mut state = self.0.borrow_mut();
            if let Some(on_send) = state.on_send.as_mut() {
                on_send(&call);
            }
            state.record(call);
            let index = state.sends;
            state.sends += 1;
            match state.fail_send.take() {
                Some((at, answer)) if at == index => answer,
                other => {
                    state.fail_send = other;
                    Ok(exit(0, ""))
                }
            }
        }
    }

    fn without_escapes(capture: &str) -> String {
        let (mut out, mut chars) = (String::new(), capture.chars());
        while let Some(c) = chars.next() {
            if c != '\x1b' {
                out.push(c);
            } else if chars.next() == Some('[') {
                chars.by_ref().find(|c| ('\x40'..='\x7e').contains(c));
            }
        }
        out
    }

    pub(crate) fn exit(code: i32, stderr: &str) -> Output {
        #[cfg(unix)]
        let status = std::os::unix::process::ExitStatusExt::from_raw(code << 8);
        #[cfg(windows)]
        let status = std::os::windows::process::ExitStatusExt::from_raw(code as u32);
        Output {
            status,
            stdout: Vec::new(),
            stderr: stderr.as_bytes().to_vec(),
        }
    }

    impl InputTransport for Spy {
        fn send_literal(&mut self, _session: &str, text: &str) -> Result<Output, String> {
            self.send(format!("literal:{text}"))
        }

        fn load_buffer(&mut self, _buffer: &str, text: &str) -> Result<Output, String> {
            self.send(format!("load:{text}"))
        }

        fn paste_buffer(&mut self, _s: &str, _b: &str, delete: bool) -> Result<Output, String> {
            self.send(format!("paste:delete={delete}"))
        }

        fn send_keys(&mut self, _session: &str, keys: &[HostKey]) -> Result<Output, String> {
            let names: Vec<&str> = keys.iter().map(|key| tmux_key_name(*key)).collect();
            self.send(format!("keys:{}", names.join("+")))
        }

        /// Like tmux without `-e`: attributes are dropped.
        fn capture(&mut self, _session: &str, _scroll_back: i32) -> Option<String> {
            let mut state = self.0.borrow_mut();
            state.record("capture".to_string());
            state.capture().map(|c| without_escapes(&c))
        }

        fn capture_draft(&mut self, _session: &str) -> Option<String> {
            let mut state = self.0.borrow_mut();
            state.record("capture:draft".to_string());
            let count = state.calls.iter().filter(|c| *c == "capture:draft").count();
            if let Some((at, capture)) = &state.draft_capture_at
                && *at == count
            {
                return capture.clone();
            }
            state.capture()
        }

        fn pane_alive(&mut self, session: &str) -> bool {
            let mut state = self.0.borrow_mut();
            state.record("alive".to_string());
            if let Some(hook) = state.on_alive.as_mut() {
                hook(session);
            }
            !state.dead
        }

        fn present(&mut self, _session: &str) -> bool {
            let mut state = self.0.borrow_mut();
            state.record("present".to_string());
            !state.absent
        }

        fn retire(&mut self, _session: &str, reason_code: &str, reason: &str) {
            self.0
                .borrow_mut()
                .record(format!("retire:{reason_code}:{reason}"));
        }
    }

    static DRAFT_ROUTES: std::sync::LazyLock<
        std::sync::Mutex<std::collections::HashMap<String, std::path::PathBuf>>,
    > = std::sync::LazyLock::new(Default::default);

    fn draft_routes()
    -> std::sync::MutexGuard<'static, std::collections::HashMap<String, std::path::PathBuf>> {
        DRAFT_ROUTES.lock().unwrap_or_else(|p| p.into_inner())
    }

    pub(super) fn draft_route(session: &str) -> Option<std::path::PathBuf> {
        draft_routes().get(session).cloned()
    }

    /// A tmux stand-in for one session's draft capture on any thread: `-e` prints the `pane` file
    /// as written, a capture without it drops attributes, and every call is logged.
    #[cfg(unix)]
    pub struct FakeDraftPane {
        dir: tempfile::TempDir,
        session: String,
    }

    #[cfg(unix)]
    impl FakeDraftPane {
        pub fn new(session: &str) -> Self {
            use std::os::unix::fs::PermissionsExt;
            let dir = tempfile::tempdir().unwrap();
            let d = dir.path().display();
            let script = format!(
                "#!/bin/sh\necho \"$*\" >> '{d}/log'\ncase \" $* \" in *\" -e \"*) cat '{d}/pane' ;; \
                 *) sed \"s/$(printf '\\033')\\[[0-9;]*m//g\" '{d}/pane' ;; esac\n"
            );
            let program = dir.path().join("tmux");
            std::fs::write(&program, script).unwrap();
            std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
            std::fs::write(dir.path().join("pane"), "").unwrap();
            draft_routes().insert(session.to_string(), program);
            Self {
                dir,
                session: session.to_string(),
            }
        }

        pub fn show(&self, pane: &str) {
            std::fs::write(self.dir.path().join("pane"), pane).unwrap();
        }

        /// How many `-e` captures read this pane.
        pub fn draft_reads(&self) -> usize {
            let log = std::fs::read_to_string(self.dir.path().join("log")).unwrap_or_default();
            log.lines().filter(|line| line.contains(" -e ")).count()
        }
    }

    #[cfg(unix)]
    impl Drop for FakeDraftPane {
        fn drop(&mut self) {
            draft_routes().remove(&self.session);
        }
    }

    /// Routes this thread's legacy input through a spy until dropped.
    pub struct SpyGuard(pub Rc<RefCell<SpyState>>);

    impl SpyGuard {
        pub fn install(state: SpyState) -> Self {
            let state = Rc::new(RefCell::new(state));
            let spy: Box<dyn InputTransport> = Box::new(Spy(state.clone()));
            INJECTED.with(|slot| *slot.borrow_mut() = Some(spy));
            Self(state)
        }

        pub fn calls(&self) -> Vec<String> {
            self.0.borrow().calls.clone()
        }
    }

    impl Drop for SpyGuard {
        fn drop(&mut self) {
            INJECTED.with(|slot| slot.borrow_mut().take());
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::spy::{Spy, SpyState};
    use super::*;

    /// Only a refusal or an unsent transport error proves a failed first Herdr write left nothing.
    #[test]
    fn herdr_write_reads_unsent_only_when_no_byte_left() {
        use crate::services::session_host::HostRefusal;
        let run = |result| InputRun::Indeterminate {
            confirmed: 0,
            cause: StopCause::Send(herdr_written(result).unwrap_err()),
        };
        assert!(run(Ok(HostMutation::Refused(HostRefusal::TargetMissing))).unsent());
        assert!(run(Err(HostError::Transport("socket".into()))).unsent());
        assert!(!run(Ok(HostMutation::Indeterminate("reply lost".into()))).unsent());
        assert!(!run(Err(HostError::Timeout)).unsent());
    }

    fn run(spy: &mut Spy, gate: &dyn MutationGate, actions: &[TuiInputAction]) -> InputRun {
        let target = InputTarget::legacy_tmux("p6a1-spy-session");
        run_plan(&target, gate, spy, actions, None)
    }

    fn spy(state: SpyState) -> (Spy, std::rc::Rc<std::cell::RefCell<SpyState>>) {
        let shared = std::rc::Rc::new(std::cell::RefCell::new(state));
        (Spy(shared.clone()), shared)
    }

    #[test]
    fn a_send_that_may_have_landed_is_indeterminate_and_nothing_follows() {
        let paste = [
            TuiInputAction::PasteBuffer("한글\n줄바꿈".to_string()),
            TuiInputAction::Enter,
        ];
        let literal = [
            TuiInputAction::Literal("x".to_string()),
            TuiInputAction::Enter,
        ];
        type SendFailure<'a> = (
            &'a [TuiInputAction],
            usize,
            Result<Output, String>,
            usize,
            &'a str,
        );
        let cases: [SendFailure<'_>; 4] = [
            // ACK lost after the paste write.
            (&paste, 1, Err("ack lost".to_string()), 0, "ack lost"),
            (
                &paste,
                0,
                Ok(exit(1, "")),
                0,
                "tmux send paste-buffer failed:",
            ),
            // Enter itself fails after the literal landed.
            (
                &literal,
                1,
                Ok(exit(1, "no pane")),
                1,
                "tmux send enter failed: no pane",
            ),
            // The second backspace batch fails after the first landed.
            (
                &[TuiInputAction::Backspace(40), TuiInputAction::Enter],
                1,
                Ok(exit(1, "gone")),
                1,
                "tmux send backspace failed: gone",
            ),
        ];
        for (plan, at, answer, confirmed, error) in cases {
            let (mut transport, calls) = spy(SpyState {
                fail_send: Some((at, answer)),
                ..SpyState::default()
            });
            let stopped = run(&mut transport, &LegacyTmuxGate, plan);
            let InputRun::Indeterminate { confirmed: got, .. } = &stopped else {
                panic!("{plan:?}: {stopped:?}");
            };
            assert_eq!(*got, confirmed, "{plan:?}");
            assert_eq!(
                calls.borrow().calls.len(),
                at + 1,
                "{plan:?}: nothing after the failure"
            );
            let calls = calls.borrow().calls.clone();
            let enter = calls.iter().position(|c| c == "keys:Enter");
            assert!(enter.is_none_or(|at| at + 1 == calls.len()), "{calls:?}");
            let outcome = HostInputOutcome::from_stopped_run(&stopped).unwrap();
            assert_eq!(outcome, HostInputOutcome::Indeterminate { confirmed });
            assert!(!outcome.allows_submit() && !outcome.allows_recreate());
            assert!(stopped.into_legacy().unwrap_err().starts_with(error));
        }

        // Cancel observed after the first literal keeps the partial count.
        let token = Arc::new(CancelToken::new());
        let (mut transport, calls) = spy(SpyState {
            cancel_on: Some(("literal:", 1, token.clone())),
            ..SpyState::default()
        });
        let target = InputTarget::legacy_tmux("p6a1-spy-cancel");
        let plan = [
            TuiInputAction::Literal("a".to_string()),
            TuiInputAction::Literal("b".to_string()),
        ];
        let stopped = run_plan(
            &target,
            &LegacyTmuxGate,
            &mut transport,
            &plan,
            Some(&token),
        );
        assert_eq!(stopped, InputRun::Cancelled { confirmed: 1 });
        assert_eq!(calls.borrow().calls, ["literal:a"]);
        assert_eq!(
            HostInputOutcome::from_stopped_run(&stopped),
            Some(HostInputOutcome::Cancelled)
        );
        assert_eq!(
            stopped.into_legacy(),
            Err(PROMPT_READY_CANCELLED_ERROR.to_string())
        );
    }
}
