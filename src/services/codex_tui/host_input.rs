//! Host executor for Codex TUI input: pane reads, key plans and the legacy kill
//! barrier run through one transport, and only a confirmed tmux session takes them.

use std::process::Output;
use std::time::Duration;

use super::input::{PROMPT_READY_CANCELLED_ERROR, TuiInputAction};
#[cfg(unix)]
use crate::services::claude_tui::host_input::HerdrInput;
pub(crate) use crate::services::claude_tui::host_input::InputRefusal;
pub(crate) use crate::services::claude_tui::host_input::{
    InputRun, InputTarget, LegacyTmuxGate, MutationGate, PlanRun, Protocol, StopCause,
};
use crate::services::claude_tui::host_input::{
    InputTransport, PROMPT_INPUT_BEFORE_ENTER_SETTLE, PlanAction, Step, TmuxInput,
    ensure_named_success, execute,
};
#[cfg(unix)]
use crate::services::platform::tmux;
use crate::services::process::ProcessIdentity;
use crate::services::provider::{CancelToken, cancel_requested};
#[cfg(unix)]
use crate::services::session_host::HerdrTarget;
use crate::services::session_host::{HostKey, TmuxHost};
use crate::services::tui_input::submission_tmux::SubmissionTmux;

trait CodexTransport: InputTransport {
    fn pane_size(&mut self, _session: &str) -> Option<(usize, usize)> {
        None
    }

    fn capture_ansi(&mut self, session: &str, scroll_back: i32) -> Option<String> {
        self.capture(session, scroll_back)
    }
    fn capture_bounded(
        &mut self,
        session: &str,
        scroll_back: i32,
        timeout: Duration,
    ) -> Option<String>;
    fn pane_pid(&mut self, session: &str) -> Option<u32>;
    fn kill_tree(&mut self, pid: u32, identity: ProcessIdentity) -> bool;
    fn kill_session(&mut self, session: &str, reason: &str) -> bool;
    #[cfg(unix)]
    fn pane_stopped(&mut self, session: &str, pid: u32, identity: ProcessIdentity) -> bool;
}

impl CodexTransport for SubmissionTmux {
    fn pane_size(&mut self, session: &str) -> Option<(usize, usize)> {
        SubmissionTmux::pane_size(self, session)
    }

    fn capture_bounded(
        &mut self,
        session: &str,
        scroll_back: i32,
        _timeout: Duration,
    ) -> Option<String> {
        InputTransport::capture(self, session, scroll_back)
    }

    fn pane_pid(&mut self, _session: &str) -> Option<u32> {
        None
    }

    fn kill_tree(&mut self, _pid: u32, _identity: ProcessIdentity) -> bool {
        false
    }

    fn kill_session(&mut self, _session: &str, _reason: &str) -> bool {
        false
    }

    #[cfg(unix)]
    fn pane_stopped(&mut self, _session: &str, _pid: u32, _identity: ProcessIdentity) -> bool {
        false
    }
}

impl CodexTransport for TmuxInput {
    fn capture_ansi(&mut self, session: &str, scroll_back: i32) -> Option<String> {
        TmuxHost.capture_ansi(session, scroll_back)
    }

    fn capture_bounded(
        &mut self,
        session: &str,
        scroll_back: i32,
        timeout: Duration,
    ) -> Option<String> {
        TmuxHost.capture_bounded(session, scroll_back, timeout)
    }

    fn pane_pid(&mut self, session: &str) -> Option<u32> {
        crate::services::session_host::InteractiveSessionHost::execution_pid(
            &TmuxHost,
            crate::services::session_host::HostSessionRef::tmux(session),
        )
        .ok()
        .flatten()
    }

    fn kill_tree(&mut self, pid: u32, identity: ProcessIdentity) -> bool {
        crate::services::process::kill_pid_tree_if_identity_matches(pid, identity)
    }

    fn kill_session(&mut self, session: &str, reason: &str) -> bool {
        TmuxHost.kill(session, reason)
    }

    #[cfg(unix)]
    fn pane_stopped(&mut self, session: &str, pid: u32, identity: ProcessIdentity) -> bool {
        use crate::services::process::{ProcessGroupProbe, ProcessIdentityProbe};
        let pane_stopped = matches!(
            crate::services::tmux_diagnostics::tmux_session_pane_liveness(session),
            tmux::PaneLiveness::DeadOrAbsent
        );
        let process_stopped = matches!(identity.probe(pid), ProcessIdentityProbe::GoneOrReused);
        let process_group_stopped = matches!(
            crate::services::process::process_group_probe(pid),
            ProcessGroupProbe::Gone
        );
        pane_stopped && process_stopped && process_group_stopped
    }
}

#[cfg(any(test, feature = "test-support"))]
type Injected = (Box<dyn CodexTransport>, Box<dyn MutationGate>);

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    static INJECTED: std::cell::RefCell<Option<Injected>> = const { std::cell::RefCell::new(None) };
}

fn with_legacy<R>(operation: impl FnOnce(&mut dyn CodexTransport, &dyn MutationGate) -> R) -> R {
    with_legacy_using(&mut TmuxInput, operation)
}

fn with_legacy_using<R>(
    default_transport: &mut dyn CodexTransport,
    operation: impl FnOnce(&mut dyn CodexTransport, &dyn MutationGate) -> R,
) -> R {
    #[cfg(any(test, feature = "test-support"))]
    if let Some((mut transport, gate)) = INJECTED.with(|slot| slot.borrow_mut().take()) {
        let result = operation(transport.as_mut(), gate.as_ref());
        INJECTED.with(|slot| *slot.borrow_mut() = Some((transport, gate)));
        return result;
    }
    operation(default_transport, &LegacyTmuxGate)
}

impl PlanAction for TuiInputAction {
    fn step(&self) -> Step<'_> {
        match self {
            Self::Literal(text) => Step::Literal(text),
            Self::PasteBuffer(text) => Step::Paste(text),
            Self::Enter => Step::Key(HostKey::Enter),
            Self::Escape => Step::Key(HostKey::Escape),
        }
    }

    fn success(&self, output: Output) -> Result<(), String> {
        ensure_named_success(
            output,
            match self {
                Self::Literal(_) => "literal",
                Self::PasteBuffer(_) => "paste-buffer",
                Self::Enter => "enter",
                Self::Escape => "escape",
            },
        )
    }
}

/// Runs `actions` on `target`, admitting every pane mutation through `gate`.
/// The first failure or refusal stops the plan; nothing after it is sent.
pub(crate) fn run_plan(
    target: &InputTarget,
    gate: &dyn MutationGate,
    transport: &mut dyn InputTransport,
    actions: &[TuiInputAction],
    cancel_token: Option<&CancelToken>,
    protocol: Protocol,
) -> PlanRun {
    match target.tmux_session() {
        Ok(session) => execute(
            session,
            gate,
            transport,
            actions,
            cancel_token,
            protocol,
            |_, _, _| Ok(()),
        ),
        Err(refusal) => PlanRun::untouched(InputRun::Refused(refusal)),
    }
}

/// A plan on a Herdr pane: its own gate admits each write, and only a confirmed write succeeds.
#[cfg(unix)]
pub(crate) fn run_herdr(
    target: &HerdrTarget,
    actions: &[TuiInputAction],
    cancel_token: Option<&CancelToken>,
) -> PlanRun {
    execute(
        target.pane_id(),
        target,
        &mut HerdrInput::new(target),
        actions,
        cancel_token,
        Protocol::Codex,
        |_, _, _| Ok(()),
    )
}

/// True when the gate, not a send, stopped the run; such a stop is never retried.
pub(crate) fn refused_by_gate(run: &InputRun) -> bool {
    matches!(
        run,
        InputRun::Refused(_)
            | InputRun::Indeterminate {
                cause: StopCause::Refused(_),
                ..
            }
    )
}

pub(crate) fn refusal_error(run: &InputRun) -> String {
    match run {
        InputRun::Indeterminate { .. } => format!("codex tui input held after mutation: {run:?}"),
        _ => format!("codex tui input refused before mutation: {run:?}"),
    }
}

/// The `Result` legacy tmux callers read, with their original error text.
pub(crate) fn legacy_result(run: InputRun) -> Result<(), String> {
    match run {
        InputRun::Applied => Ok(()),
        InputRun::Cancelled { .. } => Err(PROMPT_READY_CANCELLED_ERROR.to_string()),
        InputRun::Indeterminate {
            cause: StopCause::Send(error),
            ..
        } => Err(error),
        stopped => Err(refusal_error(&stopped)),
    }
}

/// Submit one guarded prompt; the caller holds the composer lock across these steps.
pub(crate) fn run_prompt_submission_legacy(
    session_name: &str,
    actions: &[TuiInputAction],
    before: Option<&str>,
    cancel_token: Option<&CancelToken>,
) -> PlanRun {
    run_prompt_submission_guarded(session_name, actions, before, cancel_token, None)
}

pub(crate) type VerifiedEffect<'a> = dyn Fn(&mut dyn FnMut() -> InputRun) -> InputRun + 'a;

pub(crate) fn run_prompt_submission_guarded(
    session_name: &str,
    actions: &[TuiInputAction],
    before: Option<&str>,
    cancel_token: Option<&CancelToken>,
    effect: Option<&VerifiedEffect<'_>>,
) -> PlanRun {
    use std::cell::{Cell, RefCell};

    use crate::services::tui_input::submission::{
        Refusal, Submission, run_prompt_submission_using,
    };
    use crate::services::tui_o::shadow::ShadowProvider;

    let invalid = || {
        PlanRun::untouched(InputRun::Refused(InputRefusal::Composer(
            Refusal::InvalidPrompt,
        )))
    };
    let Some((TuiInputAction::Enter, payload)) = actions.split_last() else {
        return invalid();
    };
    let mut frame = String::new();
    for action in payload {
        match action {
            TuiInputAction::Literal(text) | TuiInputAction::PasteBuffer(text) => {
                frame.push_str(text);
            }
            _ => return invalid(),
        }
    }
    let target = InputTarget::legacy_tmux(session_name);
    with_legacy_using(&mut SubmissionTmux, |transport, gate| {
        let transport = RefCell::new(transport);
        let stopped = RefCell::new(None);
        let composer_mutated = Cell::new(false);
        let enter_attempted = Cell::new(false);
        let write = |transport: &mut dyn InputTransport, plan: &[TuiInputAction]| {
            let mut send = || {
                let result = run_plan(
                    &target,
                    gate,
                    transport,
                    plan,
                    cancel_token,
                    Protocol::GuardedCodex,
                );
                composer_mutated.set(composer_mutated.get() || result.composer_mutated);
                enter_attempted.set(enter_attempted.get() || result.enter_attempted);
                result.run
            };
            match effect {
                Some(effect) => effect(&mut send),
                None => send(),
            }
        };
        let size = Cell::new(None);
        let run = run_prompt_submission_using(
            Submission {
                provider: ShadowProvider::Codex,
                frame: &frame,
                before,
                mutations: payload.len(),
            },
            cancel_token,
            || {
                let mut transport = transport.borrow_mut();
                let current_size = transport.pane_size(session_name);
                size.set(current_size);
                if cancel_requested(cancel_token) {
                    return InputRun::Cancelled { confirmed: 0 };
                }
                let uses_paste = payload
                    .iter()
                    .any(|action| matches!(action, TuiInputAction::PasteBuffer(_)));
                if !super::input::prompt_submission_fits_pane(&frame, uses_paste, current_size) {
                    return InputRun::Refused(InputRefusal::Composer(Refusal::UnpredictableRender));
                }
                write(&mut **transport, payload)
            },
            || {
                // Settle before the fresh capture, so no delay separates its guard from Enter.
                std::thread::sleep(PROMPT_INPUT_BEFORE_ENTER_SETTLE);
                if cancel_requested(cancel_token) {
                    *stopped.borrow_mut() = Some(InputRun::Cancelled {
                        confirmed: payload.len(),
                    });
                    return None;
                }
                if let Err(refusal) = gate.admit(session_name) {
                    *stopped.borrow_mut() = Some(if cancel_requested(cancel_token) {
                        InputRun::Cancelled {
                            confirmed: payload.len(),
                        }
                    } else {
                        InputRun::Indeterminate {
                            confirmed: payload.len(),
                            cause: StopCause::Refused(refusal),
                        }
                    });
                    return None;
                }
                let mut transport = transport.borrow_mut();
                if transport.pane_size(session_name) != size.get()
                    || !transport.pane_alive(session_name)
                {
                    return None;
                }
                transport.capture_ansi(session_name, -80)
            },
            || write(&mut **transport.borrow_mut(), &[TuiInputAction::Enter]),
        );
        PlanRun {
            run: stopped.into_inner().unwrap_or(run),
            composer_mutated: composer_mutated.get(),
            enter_attempted: enter_attempted.get(),
        }
    })
}

/// One key write on the legacy tmux session, admitted by the gate first.
pub(crate) fn legacy_keys(session_name: &str, keys: &[HostKey]) -> Result<Output, String> {
    with_legacy(|transport, gate| {
        gate.admit(session_name)
            .map_err(|refusal| refusal_error(&InputRun::Refused(refusal)))?;
        transport.send_keys(session_name, keys)
    })
}

/// ANSI capture, then pane liveness: the order the readiness snapshot reads them.
pub(crate) fn observe_legacy(session_name: &str, scroll_back: i32) -> (Option<String>, bool) {
    with_legacy(|transport, _| {
        let capture = transport.capture_ansi(session_name, scroll_back);
        (capture, transport.pane_alive(session_name))
    })
}

pub(crate) fn observe_prompt_submission(
    session_name: &str,
    scroll_back: i32,
) -> (Option<String>, bool) {
    with_legacy_using(&mut SubmissionTmux, |transport, _| {
        let capture = transport.capture_ansi(session_name, scroll_back);
        (capture, transport.pane_alive(session_name))
    })
}

pub(crate) fn capture_bounded(
    session_name: &str,
    scroll_back: i32,
    timeout: Duration,
) -> Option<String> {
    with_legacy(|transport, _| transport.capture_bounded(session_name, scroll_back, timeout))
}

pub(crate) fn legacy_pane_alive(session_name: &str) -> bool {
    with_legacy(|transport, _| transport.pane_alive(session_name))
}

/// Kill barrier for a stranded draft: pin the pane PID, kill its tree and the
/// session, then wait for pane, process and group death. Only tmux is killed.
#[cfg(unix)]
pub(crate) fn kill_legacy_pane(target: &InputTarget, reason_text: &str) -> Result<(), String> {
    let InputTarget::Tmux(session) = target else {
        return Err(format!(
            "Codex TUI warm follow-up refused to kill a non-tmux target: {target:?}"
        ));
    };
    with_legacy(|transport, _| kill_and_confirm_stopped(transport, session, reason_text))
}

#[cfg(unix)]
fn kill_and_confirm_stopped(
    transport: &mut dyn CodexTransport,
    tmux_session_name: &str,
    reason_text: &str,
) -> Result<(), String> {
    let pane_pid = transport.pane_pid(tmux_session_name).ok_or_else(|| {
        "Codex TUI warm follow-up could not pin the pane PID before kill".to_string()
    })?;
    let pane_identity = ProcessIdentity::capture(pane_pid);
    let process_tree_kill_started = transport.kill_tree(pane_pid, pane_identity);
    let kill_succeeded = transport.kill_session(tmux_session_name, reason_text);
    if !process_tree_kill_started || !kill_succeeded {
        tracing::warn!(
            tmux_session_name,
            pane_pid,
            process_tree_kill_started,
            kill_succeeded,
            "Codex TUI warm follow-up kill command was incomplete; requiring independent pane, PID, and process-group death proof"
        );
    }
    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    loop {
        if transport.pane_stopped(tmux_session_name, pane_pid, pane_identity) {
            return Ok(());
        }
        if std::time::Instant::now() >= deadline {
            break;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    Err("Codex TUI warm follow-up could not prove pane, process, and process-group termination after fallback kill barrier".to_string())
}

/// Recording transport and gate the Codex TUI tests install in place of tmux.
#[cfg(any(test, feature = "test-support"))]
pub mod spy {
    use std::cell::RefCell;
    use std::collections::VecDeque;
    use std::rc::Rc;
    use std::sync::Arc;
    use std::sync::atomic::Ordering;

    use super::*;
    pub(crate) use crate::services::claude_tui::host_input::exit;
    use crate::services::session_host::{
        HostKind, TargetHost, TargetSource, UnknownHost, tmux_key_name,
    };

    pub struct SpyState {
        pub calls: Vec<String>,
        /// Answer for the n-th send (load, literal, paste or keys), counted from 0.
        pub fail_send: Option<(usize, Result<Output, String>)>,
        /// Token flipped right after the n-th send.
        pub cancel_after_send: Option<(usize, Arc<CancelToken>)>,
        /// Gate admissions granted before the gate refuses.
        pub refuse_after: Option<(usize, InputRefusal)>,
        pub captures: VecDeque<Option<String>>,
        pub buffers: Vec<String>,
        pub dead: bool,
        pub dead_after_send: Option<usize>,
        pub pane_size: Option<(usize, usize)>,
        /// Geometry read once a payload send happened, as when the pane resizes mid-submit.
        pub pane_size_after_send: Option<Option<(usize, usize)>>,
        pub cancel_after_size: Option<Arc<CancelToken>>,
        pub pane_pid: Option<u32>,
        pub sends: usize,
        pub assert_composer_lock: Option<String>,
        pub on_enter: Option<Box<dyn FnMut()>>,
    }

    impl Default for SpyState {
        fn default() -> Self {
            Self {
                calls: Vec::new(),
                fail_send: None,
                cancel_after_send: None,
                refuse_after: None,
                captures: VecDeque::new(),
                buffers: Vec::new(),
                dead: false,
                dead_after_send: None,
                pane_size: Some((80, 24)),
                pane_size_after_send: None,
                cancel_after_size: None,
                pane_pid: None,
                sends: 0,
                assert_composer_lock: None,
                on_enter: None,
            }
        }
    }

    pub(crate) struct Spy(pub Rc<RefCell<SpyState>>);

    impl Spy {
        fn assert_lock(&self) {
            if let Some(session) = self.0.borrow().assert_composer_lock.as_deref() {
                std::thread::scope(|scope| {
                    assert!(
                        scope
                            .spawn(|| {
                                crate::services::codex_tui::input::try_with_composer_mutation_lock(
                                    session,
                                    || (),
                                )
                            })
                            .join()
                            .unwrap()
                            .is_none(),
                        "competing writer entered during submission"
                    );
                });
            }
        }

        fn send(&mut self, call: String) -> Result<Output, String> {
            self.assert_lock();
            let mut state = self.0.borrow_mut();
            state.calls.push(call);
            let index = state.sends;
            state.sends += 1;
            if let Some((at, token)) = &state.cancel_after_send
                && *at == index
            {
                token.cancelled.store(true, Ordering::Relaxed);
            }
            match state.fail_send.take() {
                Some((at, answer)) if at == index => answer,
                other => {
                    state.fail_send = other;
                    Ok(exit(0, ""))
                }
            }
        }

        fn read(&mut self, call: &str) -> Option<String> {
            self.assert_lock();
            let mut state = self.0.borrow_mut();
            state.calls.push(call.to_string());
            state.captures.pop_front().flatten()
        }

        fn record(&mut self, call: &str) -> std::cell::RefMut<'_, SpyState> {
            self.assert_lock();
            let mut state = self.0.borrow_mut();
            state.calls.push(call.to_string());
            state
        }
    }

    impl InputTransport for Spy {
        fn send_literal(&mut self, _session: &str, text: &str) -> Result<Output, String> {
            self.send(format!("literal:{text}"))
        }

        fn load_buffer(&mut self, buffer: &str, text: &str) -> Result<Output, String> {
            self.0.borrow_mut().buffers.push(buffer.to_string());
            self.send(format!("load:{text}"))
        }

        fn paste_buffer(&mut self, _s: &str, buffer: &str, delete: bool) -> Result<Output, String> {
            self.0.borrow_mut().buffers.push(buffer.to_string());
            self.send(format!("paste:delete={delete}"))
        }

        fn send_keys(&mut self, _session: &str, keys: &[HostKey]) -> Result<Output, String> {
            let names: Vec<&str> = keys.iter().map(|key| tmux_key_name(*key)).collect();
            let result = self.send(format!("keys:{}", names.join("+")));
            if keys == [HostKey::Enter] {
                let action = self.0.borrow_mut().on_enter.take();
                if let Some(mut action) = action {
                    action();
                    self.0.borrow_mut().on_enter = Some(action);
                }
            }
            result
        }

        fn capture(&mut self, _: &str, _: i32) -> Option<String> {
            self.read("capture_ansi")
        }

        fn pane_alive(&mut self, _: &str) -> bool {
            let state = self.record("alive");
            !state.dead && state.dead_after_send.is_none_or(|at| state.sends <= at)
        }

        fn present(&mut self, session: &str) -> bool {
            self.pane_alive(session)
        }

        fn retire(&mut self, _: &str, _: &str, _: &str) {
            panic!("Codex must not retire a Claude session")
        }
    }

    impl CodexTransport for Spy {
        fn pane_size(&mut self, _session: &str) -> Option<(usize, usize)> {
            let state = self.record("pane_size");
            if let Some(token) = &state.cancel_after_size {
                token.cancelled.store(true, Ordering::Relaxed);
            }
            match state.pane_size_after_send {
                Some(after) if state.sends > 0 => after,
                _ => state.pane_size,
            }
        }

        fn capture_bounded(&mut self, _s: &str, _b: i32, _timeout: Duration) -> Option<String> {
            self.read("capture_bounded")
        }

        fn pane_pid(&mut self, _session: &str) -> Option<u32> {
            self.record("pane_pid").pane_pid
        }

        fn kill_tree(&mut self, _pid: u32, _identity: ProcessIdentity) -> bool {
            self.record("kill_tree");
            true
        }

        fn kill_session(&mut self, _session: &str, reason: &str) -> bool {
            self.record(&format!("kill_session:{reason}"));
            true
        }

        #[cfg(unix)]
        fn pane_stopped(&mut self, _s: &str, _pid: u32, _identity: ProcessIdentity) -> bool {
            self.record("stopped");
            true
        }
    }

    struct SpyGate(Rc<RefCell<SpyState>>);

    impl MutationGate for SpyGate {
        fn admit(&self, _session: &str) -> Result<(), InputRefusal> {
            match &mut self.0.borrow_mut().refuse_after {
                Some((0, refusal)) => Err(*refusal),
                Some((left, _)) => {
                    *left -= 1;
                    Ok(())
                }
                None => Ok(()),
            }
        }
    }

    pub fn resolved(host: TargetHost) -> InputTarget {
        InputTarget::from_host(&host, None)
    }

    pub fn known(kind: HostKind) -> TargetHost {
        TargetHost::Known {
            kind,
            source: TargetSource::SessionRecord,
            name: "AgentDesk-codex-p6b".to_string(),
        }
    }

    /// Every resolved host that is not a confirmed tmux session.
    pub(crate) fn non_tmux_targets() -> Vec<(InputTarget, InputRefusal)> {
        let conflict = TargetHost::Conflict {
            first: (HostKind::Herdr, TargetSource::SessionRecord),
            second: (HostKind::Tmux, TargetSource::InflightLocator),
        };
        [
            (
                known(HostKind::Herdr),
                InputRefusal::Unsupported(HostKind::Herdr),
            ),
            (
                known(HostKind::Process),
                InputRefusal::Unsupported(HostKind::Process),
            ),
            (
                TargetHost::Unknown(UnknownHost::NoHostEvidence),
                InputRefusal::Unknown,
            ),
            (conflict, InputRefusal::Conflict),
        ]
        .into_iter()
        .map(|(host, refusal)| (resolved(host), refusal))
        .collect()
    }

    /// Routes this thread's legacy Codex input through a spy until dropped.
    pub struct SpyGuard(pub Rc<RefCell<SpyState>>);

    impl SpyGuard {
        pub fn install(state: SpyState) -> Self {
            let state = Rc::new(RefCell::new(state));
            let injected: Injected = (
                Box::new(Spy(state.clone())),
                Box::new(SpyGate(state.clone())),
            );
            INJECTED.with(|slot| *slot.borrow_mut() = Some(injected));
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
    use super::spy::{Spy, SpyGuard, SpyState, exit, non_tmux_targets};
    use super::*;
    use crate::services::codex_tui::input::{
        CodexFollowupPromptSubmitOutcome, submit_codex_followup_prompt,
    };

    const READY: &str = "\
╭──────────────────────────────────────────────────────────────╮
│ ▌                                                            │
╰──────────────────────────────────────────────────────────────╯
  Esc to interrupt   Ctrl+J newline   ⏎ send";

    fn draft_pane(draft: &str) -> String {
        format!(
            "╭──────────────────────────────────────────────╮\n\
             │ {draft} ▌                                  │\n\
             ╰──────────────────────────────────────────────╯\n  \
             Esc to interrupt   Ctrl+J newline   ⏎ send"
        )
    }

    fn state(captures: &[&str]) -> SpyState {
        SpyState {
            captures: captures.iter().map(|c| Some(c.to_string())).collect(),
            ..SpyState::default()
        }
    }

    fn calls(names: &[&str]) -> Vec<String> {
        names.iter().map(|name| name.to_string()).collect()
    }

    #[test]
    fn a_send_that_may_have_landed_stops_and_is_never_resent() {
        let chunks = [
            TuiInputAction::Literal("첫".to_string()),
            TuiInputAction::Literal("둘".to_string()),
            TuiInputAction::Enter,
        ];
        let paste = [
            TuiInputAction::PasteBuffer("한글\n줄바꿈".to_string()),
            TuiInputAction::Enter,
        ];
        let literal = [
            TuiInputAction::Literal("x".to_string()),
            TuiInputAction::Enter,
        ];
        type Case<'a> = (
            &'a [TuiInputAction],
            usize,
            Result<Output, String>,
            usize,
            bool,
            &'a str,
        );
        let cases: [Case; 4] = [
            // ACK lost on the second chunk after the first landed.
            (
                &chunks,
                1,
                Err("ack lost".to_string()),
                1,
                false,
                "ack lost",
            ),
            // The buffer load fails before anything reaches the pane.
            (
                &paste,
                0,
                Err("load failed".to_string()),
                0,
                false,
                "load failed",
            ),
            (
                &paste,
                1,
                Ok(exit(1, "no buffer")),
                0,
                false,
                "tmux send paste-buffer failed: no buffer",
            ),
            // Enter itself fails after the literal landed.
            (
                &literal,
                1,
                Ok(exit(1, "no pane")),
                1,
                true,
                "tmux send enter failed: no pane",
            ),
        ];
        let target = InputTarget::legacy_tmux("p6b-spy-partial");
        for (plan, at, answer, confirmed, enter_attempted, error) in cases {
            let shared = std::rc::Rc::new(std::cell::RefCell::new(SpyState {
                fail_send: Some((at, answer)),
                ..SpyState::default()
            }));
            let stopped = run_plan(
                &target,
                &LegacyTmuxGate,
                &mut Spy(shared.clone()),
                plan,
                None,
                Protocol::Codex,
            );
            let InputRun::Indeterminate { confirmed: got, .. } = &stopped.run else {
                panic!("{plan:?}: {stopped:?}");
            };
            assert_eq!(*got, confirmed, "{plan:?}");
            assert_eq!(stopped.enter_attempted, enter_attempted, "{plan:?}");
            assert_eq!(stopped.composer_mutated, confirmed > 0, "{plan:?}");
            assert_eq!(shared.borrow().sends, at + 1, "{plan:?}: nothing after it");
            assert!(!refused_by_gate(&stopped.run));
            assert_eq!(legacy_result(stopped.run), Err(error.to_string()));
        }

        // Production submit: a lost literal ACK is reported before Enter, with no Enter.
        let mut lost = state(&[READY]);
        lost.fail_send = Some((0, Err("ack lost".to_string())));
        let guard = SpyGuard::install(lost);
        let outcome = submit_codex_followup_prompt("p6b-spy-lost", "x", None);
        assert!(
            matches!(&outcome, CodexFollowupPromptSubmitOutcome::Refused {
                run: InputRun::Indeterminate {
                    confirmed: 0,
                    cause: StopCause::Send(error),
                },
            } if error == "ack lost"),
            "{outcome:?}"
        );
        assert_eq!(
            guard.calls(),
            calls(&["capture_ansi", "alive", "pane_size", "literal:x"])
        );
        drop(guard);

        // A load failure proves no pane effect, so the existing fallback remains legal.
        let mut load = state(&[READY]);
        load.fail_send = Some((0, Err("load failed".to_string())));
        let guard = SpyGuard::install(load);
        let outcome = submit_codex_followup_prompt("load-no-pane-effect", "first\nsecond", None);
        assert!(
            matches!(outcome, CodexFollowupPromptSubmitOutcome::NotSubmitted { error } if error == "load failed")
        );
        assert_eq!(
            guard.calls(),
            calls(&["capture_ansi", "alive", "pane_size", "load:first\nsecond"])
        );
        drop(guard);

        // A lost paste ACK cannot prove no effect even with zero confirmed writes.
        let mut paste = state(&[READY]);
        paste.fail_send = Some((1, Err("paste ack lost".to_string())));
        let guard = SpyGuard::install(paste);
        let outcome = submit_codex_followup_prompt("paste-may-have-landed", "first\nsecond", None);
        assert!(
            matches!(&outcome, CodexFollowupPromptSubmitOutcome::Refused {
            run: InputRun::Indeterminate { confirmed: 0, cause: StopCause::Send(error) },
        } if error == "paste ack lost")
        );
        assert_eq!(
            guard.calls(),
            calls(&[
                "capture_ansi",
                "alive",
                "pane_size",
                "load:first\nsecond",
                "paste:delete=true"
            ])
        );
        drop(guard);

        // A failed Enter is sent once and only confirmed by reading the pane.
        let own_x = draft_pane("x");
        let mut enter = state(&[READY, &own_x, READY]);
        enter.fail_send = Some((1, Ok(exit(1, "no pane"))));
        let guard = SpyGuard::install(enter);
        let outcome = submit_codex_followup_prompt("p6b-spy-enter", "x", None);
        assert!(
            matches!(&outcome, CodexFollowupPromptSubmitOutcome::Unconfirmed { error, .. } if error == "tmux send enter failed: no pane"),
            "{outcome:?}"
        );
        let expected = [
            "capture_ansi",
            "alive",
            "pane_size",
            "literal:x",
            "pane_size",
            "alive",
            "capture_ansi",
            "keys:Enter",
            "capture_ansi",
            "alive",
        ];
        assert_eq!(guard.calls(), calls(&expected));
    }

    #[test]
    fn shared_plan_keeps_escape_authority_provider_specific() {
        use crate::services::claude_tui::{
            host_input as claude, input::TuiInputAction as ClaudeAction,
        };
        struct CancelOnly;
        impl MutationGate for CancelOnly {
            fn admit(&self, _: &str) -> Result<(), InputRefusal> {
                Err(InputRefusal::Unknown)
            }
            fn admit_cancel(&self, _: &str) -> Result<(), InputRefusal> {
                Ok(())
            }
        }
        let target = InputTarget::legacy_tmux("escape-authority");
        let mut spy = Spy(Default::default());
        let denied = run_plan(
            &target,
            &CancelOnly,
            &mut spy,
            &[TuiInputAction::Escape],
            None,
            Protocol::Codex,
        );
        assert_eq!(
            denied,
            PlanRun::untouched(InputRun::Refused(InputRefusal::Unknown))
        );
        assert!(spy.0.borrow().calls.is_empty());
        let applied = claude::run_plan(
            &target,
            &CancelOnly,
            &mut spy,
            &[ClaudeAction::Escape],
            None,
        );
        assert_eq!(applied, InputRun::Applied);
        assert_eq!(spy.0.borrow().calls, ["keys:Escape"]);
    }

    #[test]
    fn non_tmux_targets_get_no_keys_and_no_kill() {
        let plan = [
            TuiInputAction::Literal("x".to_string()),
            TuiInputAction::Enter,
        ];
        for (target, refusal) in non_tmux_targets() {
            assert_eq!(target, InputTarget::Refused(refusal));
            let shared = std::rc::Rc::new(std::cell::RefCell::new(SpyState::default()));
            let run = run_plan(
                &target,
                &LegacyTmuxGate,
                &mut Spy(shared.clone()),
                &plan,
                None,
                Protocol::Codex,
            );
            assert_eq!(run.run, InputRun::Refused(refusal));
            assert!(shared.borrow().calls.is_empty(), "{refusal:?}: no key");

            #[cfg(unix)]
            {
                let guard = SpyGuard::install(SpyState {
                    pane_pid: Some(4242),
                    ..SpyState::default()
                });
                assert!(kill_legacy_pane(&target, "p6b").is_err());
                assert!(
                    guard.calls().is_empty(),
                    "{refusal:?}: no pane_pid, no kill"
                );
            }
        }

        // Positive control: a confirmed tmux session keeps the legacy kill order.
        #[cfg(unix)]
        {
            use super::spy::{known, resolved};
            use crate::services::session_host::HostKind;

            let tmux = resolved(known(HostKind::Tmux));
            assert_eq!(tmux, InputTarget::Tmux("AgentDesk-codex-p6b".to_string()));
            let guard = SpyGuard::install(SpyState {
                pane_pid: Some(4242),
                ..SpyState::default()
            });
            assert_eq!(kill_legacy_pane(&tmux, "stale draft"), Ok(()));
            let order = [
                "pane_pid",
                "kill_tree",
                "kill_session:stale draft",
                "stopped",
            ];
            assert_eq!(guard.calls(), calls(&order));
            drop(guard);

            let guard = SpyGuard::install(SpyState::default());
            assert_eq!(
                kill_legacy_pane(&tmux, "stale draft"),
                Err("Codex TUI warm follow-up could not pin the pane PID before kill".to_string())
            );
            assert_eq!(guard.calls(), calls(&["pane_pid"]));
        }
    }
}

pub(crate) fn submit_codex_followup_prompt(
    session_name: &str,
    prompt: &str,
    cancel_token: Option<&CancelToken>,
) -> super::input::CodexFollowupPromptSubmitOutcome {
    super::input::with_submission_lock(session_name, || {
        super::input::submit_codex_followup_prompt_under_lock(
            session_name,
            prompt,
            cancel_token,
            None,
        )
    })
}

pub(crate) fn submit_verified_followup(
    session_name: &str,
    prompt: &str,
    cancel_token: &CancelToken,
    effect: &VerifiedEffect<'_>,
) -> super::input::CodexFollowupPromptSubmitOutcome {
    super::input::with_submission_lock(session_name, || {
        super::input::submit_codex_followup_prompt_under_lock(
            session_name,
            prompt,
            Some(cancel_token),
            Some(effect),
        )
    })
}
