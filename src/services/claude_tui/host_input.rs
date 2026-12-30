#[cfg(unix)]
pub mod busy;
#[cfg(unix)]
pub use busy::{BusyOperation, BusyOutcome};

use crate::domain::provider::ProviderKind;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputRefusal {
    Unknown,
    Unproven(super::readiness::Unproven),
    Waits(super::readiness::WaitCause),
    Conflict,
    IdentityMismatch,
}

pub trait HostedPane: Send + Sync {
    fn host(&self) -> &'static str;
    fn alive(&self) -> bool;
    fn present(&self) -> bool;
    fn waiting_for_choice(&self, _followup: bool) -> bool {
        false
    }
    fn paste(&self, provider: &ProviderKind, frame: &str) -> InputRun;
    fn empty_composer(&self) -> InputRun;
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

pub(crate) const EMPTY_COMPOSER_KEYS: usize = 64;
impl InputRun {
    pub fn unsent(&self) -> bool {
        matches!(self, Self::Refused(_))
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

pub(crate) fn past_completion(text: &str) -> std::borrow::Cow<'_, str> {
    let last = text.split_whitespace().next_back();
    if last.is_some_and(|word| word.starts_with(['@', '$'])) {
        format!("{text} ").into()
    } else {
        text.into()
    }
}
