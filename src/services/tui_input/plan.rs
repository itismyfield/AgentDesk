use std::process::Output;

use crate::services::provider::{CancelToken, cancel_requested};
use crate::services::session_host::{
    AuthorizedHostTarget, HerdrGateRefusal, HostKey, HostKind, SubmitPayload,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputRefusal {
    Unsupported(HostKind),
    Unknown,
    Unproven(Unproven),
    Waits(WaitCause),
    Conflict,
    IdentityMismatch,
    Composer(super::submission::Refusal),
    Herdr(HerdrGateRefusal),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unproven {
    Retained,
    Refused,
    Lost,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WaitCause {
    NoSource,
    Observed,
    SourceMoved,
    StampRace,
    Running,
    Fenced,
    Pending,
    Compact,
    Modal,
    OwnTurn,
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

pub struct LegacyTmuxGate;

impl MutationGate for LegacyTmuxGate {
    fn admit(&self, _session: &str) -> Result<(), InputRefusal> {
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InputRun {
    Applied,
    Refused(InputRefusal),
    Cancelled {
        confirmed: usize,
    },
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

pub(crate) trait PlanAction {
    fn step(&self) -> (Step<'_>, &'static str);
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
    authority: AuthorizedHostTarget<'_>,
    actions: &[A],
    cancel_token: Option<&CancelToken>,
    protocol: Protocol,
    after: impl Fn(&A, Option<&A>, usize) -> Result<(), InputRun>,
) -> PlanRun {
    let mut plan = Plan {
        session,
        gate,
        authority,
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

struct Plan<'a> {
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
    fn step(&mut self, action: &impl PlanAction) -> Result<(), InputRun> {
        self.check_cancel()?;
        let (step, name) = action.step();
        match step {
            Step::Literal(text) => self.write(name, None, SubmitPayload::Literal(text))?,
            Step::Paste(text) => {
                let prefix = if matches!(self.protocol, Protocol::Claude { .. }) {
                    "agentdesk-tui-input"
                } else {
                    "agentdesk-codex-tui-input"
                };
                let buffer = format!("{prefix}-{}", uuid::Uuid::new_v4());
                admit_after(self.gate, self.session, self.confirmed, false)?;
                self.send(
                    name,
                    SubmitPayload::LoadText {
                        buffer: &buffer,
                        text,
                    },
                )?;
                self.check_cancel()?;
                self.write(name, None, self.authority.plan_paste(&buffer, text))?;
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
        Err(format!("tmux send {name} failed: {}", output.status))
    } else {
        Err(format!("tmux send {name} failed: {stderr}"))
    }
}
