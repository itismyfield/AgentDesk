#[cfg(unix)]
pub mod busy;
#[cfg(unix)]
pub use busy::{BusyOperation, BusyOutcome};

use super::input::{
    PASTE_STEP, POST_LITERAL_SETTLE, POST_PASTE_BUFFER_SETTLE, PromptReadinessKind, TuiInputAction,
    literal_action_needs_post_settle, prompt_marker_confirms_prompt_ready,
    prompt_readiness_snapshot_from_capture,
};
use super::startup_dialog::{TrustMenu, detect_claude_startup_dialog};
#[cfg(any(test, feature = "test-support"))]
use crate::db::dispatched_sessions::hosted_execution::HostedExecution;
use crate::services::provider::session_probe::SessionLiveness;
use crate::services::provider::{CancelToken, ProviderKind, cancel_requested};
use crate::services::session_host::{
    AuthorizedHostTarget, HERDR_UNSENT, HerdrGateRefusal, HerdrMutation, HerdrTarget, HostKey,
    HostKind, SubmitPayload,
};
#[cfg(any(test, feature = "test-support"))]
use crate::services::session_host::{ResolvedSessionTarget, TargetHost, herdr_endpoints};
use crate::services::tmux_common::tmux_capture_indicates_claude_tui_interactive_modal;
use crate::services::tui_input::plan::execute;
use std::process::Output;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputRefusal {
    Unsupported(HostKind),
    Unknown,
    Unproven(super::readiness::Unproven),
    Waits(super::readiness::WaitCause),
    Conflict,
    IdentityMismatch,
    Composer(crate::services::tui_input::submission::Refusal),
    Herdr(HerdrGateRefusal),
}

/// The running execution an input goes to, on whichever host runs it.
pub trait HostedPane: Send + Sync {
    /// The host's name, as rows and notices record it.
    fn host(&self) -> &'static str;
    /// Whether the recorded provider process still runs.
    fn alive(&self) -> bool;
    /// Whether the host still shows the pane.
    fn present(&self) -> bool {
        self.alive()
    }
    /// The screen on which an open dialog refuses an input, `Some(None)` while it is unreadable;
    /// `None` for a host that types into a blocked session too.
    fn dialog_screen(&self) -> Option<Option<String>> {
        None
    }
    /// Pastes `frame` and presses Enter, once.
    fn paste(&self, provider: &ProviderKind, frame: &str) -> InputRun;
    /// Settles what an earlier input left behind, once a busy input was typed.
    fn after_busy(&self, _session: &str) {}
}

pub trait MutationGate {
    fn admit(&self, session: &str) -> Result<(), InputRefusal>;
    fn admit_cancel(&self, session: &str) -> Result<(), InputRefusal> {
        self.admit(session)
    }
    fn readmit(&self, session: &str, _writes: u64) -> Result<(), InputRefusal> {
        self.admit(session)
    }
    fn writes(&self) -> u64 {
        0
    }
    fn discard(&self) {}
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InputRun {
    Applied,
    Refused(InputRefusal),
    Cancelled { confirmed: usize },
    Indeterminate { confirmed: usize, cause: StopCause },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StopCause {
    Refused(InputRefusal),
    Send(String),
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Protocol {
    Claude {
        post_paste_settle: std::time::Duration,
    },
    Codex,
    GuardedCodex,
}

pub(crate) enum Step<'a> {
    Literal(&'a str),
    Paste(&'a str),
    Key(HostKey),
    Backspace(usize),
}

impl Step<'_> {
    fn label(&self) -> &'static str {
        match self {
            Self::Literal(_) => "literal",
            Self::Paste(_) => PASTE_STEP,
            Self::Key(HostKey::Enter) => "enter",
            Self::Key(HostKey::Escape) => "escape",
            Self::Key(HostKey::CtrlU) => "ctrl-u",
            Self::Key(HostKey::Left | HostKey::Right) => "horizontal",
            Self::Key(_) => "key",
            Self::Backspace(_) => "backspace",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PlanRun {
    pub(crate) run: InputRun,
    pub(crate) composer_mutated: bool,
    pub(crate) enter_attempted: bool,
}

impl PlanRun {
    #[cfg(unix)]
    pub(crate) fn composer_untouched(&self) -> bool {
        matches!(self.run, InputRun::Refused(_) | InputRun::Cancelled { .. })
            && !self.enter_attempted
            && !self.composer_mutated
    }

    pub(crate) fn untouched(run: InputRun) -> Self {
        Self {
            run,
            composer_mutated: false,
            enter_attempted: false,
        }
    }
}

pub(crate) fn writer<'a>(
    session: &'a str,
    gate: &'a dyn MutationGate,
    authority: AuthorizedHostTarget<'a>,
    cancel_token: Option<&'a CancelToken>,
    protocol: Protocol,
) -> Plan<'a> {
    Plan {
        session,
        gate,
        authority,
        cancel_token,
        protocol,
        confirmed: 0,
        written: 0,
        outcome: PlanRun::untouched(InputRun::Applied),
    }
}

pub(crate) fn check_cancel(
    cancel_token: Option<&CancelToken>,
    confirmed: usize,
) -> Result<(), InputRun> {
    if cancel_requested(cancel_token) {
        Err(InputRun::Cancelled { confirmed })
    } else {
        Ok(())
    }
}

pub(crate) struct Plan<'a> {
    session: &'a str,
    gate: &'a dyn MutationGate,
    authority: AuthorizedHostTarget<'a>,
    cancel_token: Option<&'a CancelToken>,
    protocol: Protocol,
    confirmed: usize,
    written: u64,
    outcome: PlanRun,
}

impl Plan<'_> {
    pub(crate) fn run(
        mut self,
        actions: &[TuiInputAction],
        after: impl Fn(&TuiInputAction, Option<&TuiInputAction>, usize) -> Result<(), InputRun>,
    ) -> PlanRun {
        let step = |action: &TuiInputAction| self.apply(action.step()).map(|()| self.confirmed);
        if let Err(run) = execute(actions, step, after) {
            self.outcome.run = run;
        }
        self.outcome
    }

    fn apply(&mut self, step: Step<'_>) -> Result<(), InputRun> {
        self.check_cancel()?;
        let name = step.label();
        match step {
            Step::Literal(text) => self.write(name, None, SubmitPayload::Literal(text))?,
            Step::Paste(text) => {
                admit_after(self.gate, self.session, self.confirmed, false)?;
                self.send(name, SubmitPayload::LoadText)?;
                self.check_cancel()?;
                self.write(name, None, SubmitPayload::BracketedText(text))?;
                if let Protocol::Claude { post_paste_settle } = self.protocol {
                    std::thread::sleep(post_paste_settle);
                    self.check_cancel()?;
                }
            }
            Step::Key(key) => {
                if key == HostKey::Enter && self.protocol == Protocol::Codex {
                    std::thread::sleep(PROMPT_INPUT_BEFORE_ENTER_SETTLE);
                    self.check_cancel()?;
                }
                self.write(name, Some(key), SubmitPayload::Keys(&[key]))?;
            }
            Step::Backspace(mut remaining) => {
                while remaining > 0 {
                    let batch = [HostKey::Backspace; 32];
                    let count = remaining.min(batch.len());
                    remaining -= count;
                    self.write(
                        name,
                        Some(HostKey::Backspace),
                        SubmitPayload::Keys(&batch[..count]),
                    )?;
                }
            }
        }
        Ok(())
    }

    fn check_cancel(&self) -> Result<(), InputRun> {
        check_cancel(self.cancel_token, self.confirmed)
    }

    fn send(&mut self, name: &str, payload: SubmitPayload<'_>) -> Result<(), InputRun> {
        self.authority
            .submit_plan(payload)
            .and_then(|output| ensure_named_success(output, name))
            .map_err(|error| InputRun::Indeterminate {
                confirmed: self.confirmed,
                cause: StopCause::Send(error),
            })
    }

    fn write(
        &mut self,
        name: &str,
        key: Option<HostKey>,
        payload: SubmitPayload<'_>,
    ) -> Result<(), InputRun> {
        let enter = key == Some(HostKey::Enter);
        let claude = matches!(self.protocol, Protocol::Claude { .. });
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
        if claude
            && self.confirmed == 0
            && self
                .cancel_token
                .is_some_and(|token| !token.native_stop.receipt_sink().writer_first_key())
        {
            self.gate.discard();
            return Err(InputRun::Cancelled { confirmed: 0 });
        }
        self.outcome.enter_attempted |= enter;
        self.outcome.composer_mutated |= self.protocol == Protocol::GuardedCodex && key.is_none();
        if claude {
            self.written = self.gate.writes() + 1;
        }
        self.send(name, payload)?;
        self.outcome.composer_mutated |= key.is_none();
        self.confirmed += 1;
        Ok(())
    }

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

fn ensure_named_success(output: Output, name: &str) -> Result<(), String> {
    if output.status.success() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
    if stderr.is_empty() {
        Err(format!("pane write {name} failed: {}", output.status))
    } else {
        Err(format!("pane write {name} failed: {stderr}"))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InputTarget {
    Herdr(HerdrTarget),
    Refused(InputRefusal),
}

impl InputTarget {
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
}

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

#[cfg(any(test, feature = "test-support"))]
pub fn prepare_for_test(target: &HerdrTarget) -> Result<Output, String> {
    AuthorizedHostTarget::herdr(target).submit_plan(SubmitPayload::LoadText)
}

impl InputRun {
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

    pub(crate) fn gate_refusal(&self) -> Option<&InputRefusal> {
        match self {
            Self::Refused(reason)
            | Self::Indeterminate {
                cause: StopCause::Refused(reason),
                ..
            } => Some(reason),
            _ => None,
        }
    }

    pub fn into_legacy(self) -> Result<(), String> {
        LegacyInput::Claude.result(self)
    }
}

#[derive(Clone, Copy)]
pub(crate) enum LegacyInput {
    Claude,
    Codex,
}

impl LegacyInput {
    pub(crate) const fn cancelled(self) -> &'static str {
        match self {
            Self::Claude => "claude tui prompt readiness wait cancelled",
            Self::Codex => "codex tui prompt readiness wait cancelled",
        }
    }

    pub(crate) fn refusal(self, run: &InputRun) -> String {
        let (provider, detail): (_, &dyn std::fmt::Debug) = match (self, run.gate_refusal()) {
            (Self::Claude, Some(reason)) => ("claude", reason),
            (Self::Claude, None) => ("claude", run),
            (Self::Codex, _) => ("codex", run),
        };
        let stage = if matches!((self, run), (Self::Codex, InputRun::Indeterminate { .. })) {
            "held after mutation"
        } else {
            "refused before mutation"
        };
        format!("{provider} tui input {stage}: {detail:?}")
    }

    pub(crate) fn result(self, run: InputRun) -> Result<(), String> {
        match run {
            InputRun::Applied => Ok(()),
            InputRun::Cancelled { .. } => Err(self.cancelled().into()),
            InputRun::Indeterminate {
                cause: StopCause::Send(error),
                ..
            } => Err(error),
            InputRun::Refused(_) | InputRun::Indeterminate { .. } => Err(self.refusal(&run)),
        }
    }
}

pub fn run_plan(
    target: &InputTarget,
    gate: &dyn MutationGate,
    actions: &[TuiInputAction],
    cancel_token: Option<&CancelToken>,
) -> InputRun {
    let (session, authority) = match target {
        InputTarget::Herdr(herdr) => (herdr.pane_id(), AuthorizedHostTarget::herdr(herdr)),
        InputTarget::Refused(refusal) => return InputRun::Refused(*refusal),
    };
    let protocol = Protocol::Claude {
        post_paste_settle: POST_PASTE_BUFFER_SETTLE,
    };
    writer(session, gate, authority, cancel_token, protocol)
        .run(actions, |action, next, confirmed| {
            if literal_action_needs_post_settle(action, next) {
                check_cancel(cancel_token, confirmed)?;
                std::thread::sleep(POST_LITERAL_SETTLE);
            }
            #[cfg(any(test, feature = "test-support"))]
            spy::after_action(target, action);
            Ok(())
        })
        .run
}

impl TuiInputAction {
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
}

pub(super) fn confirm_selection(
    menu: &TrustMenu<'_>,
    read: impl Fn() -> Option<String>,
    send: impl Fn(HostKey) -> Result<bool, String>,
    settle: std::time::Duration,
) -> Result<bool, String> {
    let changed = || "Claude workspace trust menu or pane changed before confirmation".to_owned();
    let shown = read().ok_or_else(changed)?;
    if TrustMenu::read(&shown).as_ref() != Some(menu) {
        return Err(changed());
    }
    let direction = match menu.selection_order() {
        std::cmp::Ordering::Less => Some(HostKey::Down),
        std::cmp::Ordering::Greater => Some(HostKey::Up),
        std::cmp::Ordering::Equal => None,
    };
    if let Some(direction) = direction {
        if !send(direction)? {
            return Ok(false);
        }
        std::thread::sleep(settle);
        let shown = read().ok_or_else(changed)?;
        let shown = TrustMenu::read(&shown).ok_or_else(changed)?;
        if &shown == menu {
            return Ok(false);
        }
        if !menu.confirmed_by(&shown) {
            return Err(changed());
        }
    }
    send(HostKey::Enter)
}

#[cfg(unix)]
#[derive(Default)]
pub(crate) struct HerdrTrust {
    original: Option<super::startup_dialog::ClaudeStartupDialog>,
    attempts: usize,
    confirmed: bool,
}

#[cfg(unix)]
impl HerdrTrust {
    pub(crate) fn finished(&self) -> bool {
        self.confirmed || self.attempts >= super::startup_dialog::MAX_DISMISSALS
    }

    pub(crate) fn poll(
        &mut self,
        target: &HerdrTarget,
        cancel: Option<&CancelToken>,
    ) -> Result<(), String> {
        self.poll_with(
            || target.capture(-80),
            |key| herdr_trust_key(target, key, cancel),
        )
    }

    /// [`Self::poll`] over any host's screen and keys; `send` is `Ok(false)` when nothing was sent.
    pub(crate) fn poll_with(
        &mut self,
        capture: impl Fn() -> Option<String>,
        send: impl Fn(HostKey) -> Result<bool, String>,
    ) -> Result<(), String> {
        use crate::services::claude_tui::startup_dialog::{
            ClaudeStartupDialog, workspace_trust_auto_accept_allowed,
        };
        let Some(shown) = capture() else {
            return Ok(());
        };
        let Some(dialog) = detect_claude_startup_dialog(&shown) else {
            return Ok(());
        };
        let ClaudeStartupDialog::WorkspaceTrust { workspace } = &dialog else {
            return Ok(());
        };
        if !workspace_trust_auto_accept_allowed(workspace, dirs::home_dir().as_deref()) {
            return Err("Claude refused workspace trust outside the operator home".into());
        }
        let Some(menu) = TrustMenu::read(&shown) else {
            return Ok(());
        };
        if self.original.get_or_insert_with(|| dialog.clone()) != &dialog {
            return Err("Claude workspace changed during trust confirmation".into());
        }
        let read =
            || capture().filter(|now| detect_claude_startup_dialog(now).as_ref() == Some(&dialog));
        self.attempts += 1;
        self.confirmed = confirm_selection(&menu, read, send, super::startup_dialog::SETTLE)?;
        Ok(())
    }
}

#[cfg(unix)]
fn herdr_trust_key(
    target: &HerdrTarget,
    key: HostKey,
    cancel: Option<&CancelToken>,
) -> Result<bool, String> {
    match writer(
        target.pane_id(),
        target,
        AuthorizedHostTarget::herdr(target),
        cancel,
        Protocol::Claude {
            post_paste_settle: POST_PASTE_BUFFER_SETTLE,
        },
    )
    .apply(Step::Key(key))
    {
        Ok(()) => Ok(true),
        Err(InputRun::Refused(refusal)) if transient_pane_gap(refusal) => Ok(false),
        Err(run) => Err(format!("Claude trust key failed: {run:?}")),
    }
}

/// A plan on a Herdr pane: its own gate admits each write and pins the server for it.
#[cfg_attr(not(test), allow(dead_code))]
pub fn run_herdr(
    target: &HerdrTarget,
    actions: &[TuiInputAction],
    cancel_token: Option<&CancelToken>,
) -> InputRun {
    let plan_target = InputTarget::Herdr(target.clone());
    run_plan(&plan_target, target, actions, cancel_token)
}

/// A Codex plan on a Herdr pane; only a confirmed write succeeds.
#[cfg(unix)]
pub(crate) fn run_codex_herdr(
    target: &HerdrTarget,
    actions: &[TuiInputAction],
    cancel_token: Option<&CancelToken>,
) -> PlanRun {
    writer(
        target.pane_id(),
        target,
        AuthorizedHostTarget::herdr(target),
        cancel_token,
        Protocol::Codex,
    )
    .run(actions, |_, _, _| Ok(()))
}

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
    UnknownTranscript,
    Refused(InputRefusal),
    Indeterminate { confirmed: usize },
    Cancelled,
}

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
    } else if prompt_marker_confirms_prompt_ready(PromptReadinessKind::Followup, &snapshot) {
        HostInputOutcome::ReadySameExecution
    } else {
        HostInputOutcome::Busy
    }
}

#[cfg(all(any(test, feature = "test-support"), unix))]
pub use spy::watch_actions;
#[cfg(any(test, feature = "test-support"))]
mod spy {
    use super::*;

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
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::session_host::{HostError, HostMutation, herdr_written};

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
}

pub struct CompactPane(pub HerdrTarget);
pub(crate) struct CurrentPane<'a> {
    pub(crate) pane: &'a HerdrTarget,
    pub(crate) current: &'a dyn Fn() -> bool,
}

impl MutationGate for CurrentPane<'_> {
    fn admit(&self, session: &str) -> Result<(), InputRefusal> {
        if !(self.current)() {
            return Err(InputRefusal::IdentityMismatch);
        }
        match self.pane.writes() {
            0 => self.pane.admit(session),
            written => self.pane.readmit(session, written),
        }
    }

    fn readmit(&self, session: &str, _writes: u64) -> Result<(), InputRefusal> {
        self.admit(session)
    }

    fn writes(&self) -> u64 {
        self.pane.writes()
    }

    fn discard(&self) {
        self.pane.discard();
    }
}
