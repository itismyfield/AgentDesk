//! Busy input's host boundary; the owner keeps framing, notices and settlement.
mod herdr;
mod tmux;
pub use herdr::observe as observe_herdr;
#[cfg(any(test, feature = "test-support"))]
pub use herdr::{Context, Source};
pub use tmux::{cause, loads};

use std::path::{Path, PathBuf};
use std::sync::Arc;

use super::{InputRefusal, InputTarget};
use crate::services::claude_tui::busy_inject::{self, Request, Screen, Veto};
use crate::services::provider::CancelToken;
use crate::services::session_host::HerdrTarget;

pub type BusyProbe = Box<dyn FnMut() -> Screen + Send>;

#[derive(Clone, Copy)]
pub enum BusyWait {
    Turn,
    Unproven,
    Never,
}

pub enum BusyOutcome {
    NotSent {
        refusal: BusyRefusal,
        wait: BusyWait,
        probe: Option<BusyProbe>,
    },
    Submitted,
    Failed(&'static str),
    Uncertain(&'static str),
    Stopped,
}

pub enum BusyRefusal {
    Veto(Veto),
    Target(InputRefusal),
    TargetChanged,
    Owner,
    Other(String),
}

impl BusyRefusal {
    pub fn detail(&self) -> String {
        match self {
            Self::Veto(veto) => format!("{veto:?}"),
            Self::Target(refusal) => format!("input_target_refused: {refusal:?}"),
            Self::TargetChanged => "busy_target_identity_changed".into(),
            Self::Owner => "owner_refused".into(),
            Self::Other(reason) => reason.clone(),
        }
    }
}

pub struct BusyReport {
    pub outcome: BusyOutcome,
    pub draft_unproven: bool,
}

impl BusyReport {
    fn outcome(outcome: BusyOutcome) -> Self {
        Self {
            outcome,
            draft_unproven: false,
        }
    }

    fn not_sent(veto: Veto, probe: Option<BusyProbe>) -> Self {
        Self::outcome(BusyOutcome::NotSent {
            refusal: BusyRefusal::Veto(veto),
            wait: match veto {
                Veto::Modal | Veto::CopyMode => BusyWait::Turn,
                Veto::InvalidInput => BusyWait::Never,
                Veto::LockContended
                | Veto::PaneUnavailable
                | Veto::NotBusy
                | Veto::TranscriptUnavailable
                | Veto::LoadFailed => BusyWait::Unproven,
            },
            probe,
        })
    }

    fn refused(refusal: BusyRefusal) -> Self {
        Self::outcome(BusyOutcome::NotSent {
            refusal,
            wait: BusyWait::Never,
            probe: None,
        })
    }
}

type BusySubmit = Box<dyn Fn(&Request<'_>) -> BusyReport + Send>;

/// One already-resolved host's busy transaction, ending at Enter without a resend.
pub struct BusyOperation {
    submit: BusySubmit,
    host_tag: Option<&'static str>,
}

impl BusyOperation {
    pub fn for_session(
        session: &str,
        herdr: Option<(HerdrTarget, String)>,
        program: PathBuf,
        timing: &'static busy_inject::Timing,
        declared: bool,
        cancel: Arc<CancelToken>,
    ) -> Result<Self, String> {
        let (target, writer) = herdr.map_or_else(
            || (InputTarget::Tmux(session.into()), None),
            |(target, writer)| (InputTarget::Herdr(target), Some(writer)),
        );
        Self::new(target, program, timing, declared, cancel, writer)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn new_for_test(
        target: InputTarget,
        program: PathBuf,
        timing: &'static busy_inject::Timing,
        declared: bool,
        cancel: Arc<CancelToken>,
        writer: Option<String>,
    ) -> Result<Self, String> {
        Self::new(target, program, timing, declared, cancel, writer)
    }

    pub(crate) fn new(
        target: InputTarget,
        program: PathBuf,
        timing: &'static busy_inject::Timing,
        declared: bool,
        cancel: Arc<CancelToken>,
        writer: Option<String>,
    ) -> Result<Self, String> {
        let (submit, host_tag): (BusySubmit, Option<&'static str>) = match target {
            InputTarget::Tmux(session) => {
                let adapter = tmux::Adapter {
                    pane: busy_inject::BusyTarget::with_program(&session, program)?,
                    timing,
                    declared,
                    cancel,
                };
                (Box::new(move |request| adapter.submit(request)), None)
            }
            InputTarget::Herdr(target) => {
                let adapter = herdr::Adapter {
                    target,
                    writer,
                    observation: None,
                };
                (
                    Box::new(move |request| adapter.submit(request)),
                    Some("herdr"),
                )
            }
            InputTarget::Refused(refusal) => {
                let adapter = Refused(refusal);
                (Box::new(move |request| adapter.submit(request)), None)
            }
        };
        Ok(Self { submit, host_tag })
    }

    pub fn submit(&self, request: &Request<'_>) -> BusyReport {
        #[cfg(any(test, feature = "test-support"))]
        observe(request.nonce);
        (self.submit)(request)
    }

    pub fn host_tag(&self) -> Option<&'static str> {
        self.host_tag
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BusyState {
    Legacy,
    Idle,
    Held,
    Busy,
}

enum_labels!(
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(crate) enum HeldReason {
        HostUnavailable => "host_unavailable",
        ExecutionDead => "execution_dead",
        OutputNotReady => "output_not_ready",
        PaneUnproven => "pane_unproven",
        SourceAuthorityBusy => "source_authority_busy",
        SourceMissing => "source_missing",
        SourceChanged => "source_changed",
    }
    pub(crate) fn as_str(self) -> &'static str
);

/// The immutable target read for this front and the source its later key must still name.
#[derive(Clone)]
pub struct BusyObservation {
    context: Option<Arc<herdr::Context>>,
    state: BusyState,
    held_reason: Option<HeldReason>,
    source: Option<herdr::Source>,
}

#[cfg(any(test, feature = "test-support"))]
impl BusyObservation {
    /// The Herdr read this observation captured, for tests outside this module.
    pub fn context_for_test(&self) -> Option<&herdr::Context> {
        self.context.as_deref()
    }

    pub fn admits_for_test(&self, request: &Request<'_>) -> bool {
        self.admits(request)
    }
}

impl BusyObservation {
    pub fn only(state: BusyState) -> Self {
        Self {
            context: None,
            state,
            held_reason: (state == BusyState::Held).then_some(HeldReason::HostUnavailable),
            source: None,
        }
    }

    pub fn state(&self) -> BusyState {
        self.state
    }

    /// A stable diagnostic from the captured observation, for the intake disposition log.
    pub fn held_reason(&self) -> Option<&'static str> {
        self.held_reason.map(HeldReason::as_str)
    }

    pub fn source_authority_busy(&self) -> bool {
        self.held_reason == Some(HeldReason::SourceAuthorityBusy)
    }

    pub fn output_not_ready(&self) -> bool {
        self.held_reason == Some(HeldReason::OutputNotReady)
    }

    pub fn transcript(&self) -> Option<&Path> {
        self.source.as_ref().map(|source| source.id.path.as_path())
    }

    pub fn session_id(&self) -> Option<&str> {
        self.source
            .as_ref()
            .map(|source| source.id.session_id.as_str())
    }

    pub fn target(&self) -> Option<serde_json::Value> {
        self.context
            .as_ref()
            .map(|context| context.attempt_target.clone())
    }

    pub fn source(&self) -> Option<serde_json::Value> {
        self.source.as_ref().map(|source| {
            serde_json::json!({
                "kind":"existing", "session_id":source.id.session_id,
                "transcript":source.id.path, "file":[source.id.dev, source.id.ino],
                "offset":source.offset,
            })
        })
    }

    pub fn herdr(&self) -> Option<(HerdrTarget, String)> {
        self.context
            .as_ref()
            .map(|context| (context.target.clone(), context.writer.clone()))
    }

    pub fn probe(&self) -> BusyProbe {
        let context = self.context.clone();
        Box::new(move || {
            if context.as_ref().is_some_and(|context| {
                let read = context.read();
                read.source.is_some() || read.idle_verified
            }) {
                Screen::Ready
            } else {
                Screen::Unknown
            }
        })
    }

    pub(crate) fn for_submission(mut self) -> Self {
        if self.source.is_none()
            && let Some(context) = &self.context
            && context.accepts_output()
            && !context.cleared()
        {
            self.source = context.bound_source();
        }
        self
    }

    pub fn prepare_busy(
        &self,
        program: PathBuf,
        timing: &'static busy_inject::Timing,
        declared: bool,
        cancel: Arc<CancelToken>,
    ) -> BusyOperation {
        let Some(context) = self.context.as_ref() else {
            return BusyOperation::new(
                InputTarget::Refused(InputRefusal::Unknown),
                program,
                timing,
                declared,
                cancel,
                None,
            )
            .expect("a refused operation performs no target lookup");
        };
        let adapter = herdr::Adapter {
            target: context.target.clone(),
            writer: Some(context.writer.clone()),
            observation: Some(self.clone()),
        };
        BusyOperation {
            submit: Box::new(move |request| adapter.submit(request)),
            host_tag: Some("herdr"),
        }
    }

    fn admits(&self, request: &Request<'_>) -> bool {
        let Some(expected) = self
            .source
            .as_ref()
            .filter(|source| source.id.path == request.transcript)
        else {
            return false;
        };
        let Some(context) = self.context.as_ref() else {
            return false;
        };
        request.session == context.logical && context.source_matches_before_key(expected)
    }

    fn target_changed(&self) -> BusyReport {
        BusyReport::outcome(BusyOutcome::NotSent {
            refusal: BusyRefusal::TargetChanged,
            wait: BusyWait::Unproven,
            probe: Some(self.probe()),
        })
    }
}

struct Refused(InputRefusal);

impl Refused {
    fn submit(&self, _request: &Request<'_>) -> BusyReport {
        BusyReport::refused(BusyRefusal::Target(self.0))
    }
}

#[cfg(any(test, feature = "test-support"))]
static OBSERVED: std::sync::LazyLock<std::sync::Mutex<std::collections::HashMap<String, usize>>> =
    std::sync::LazyLock::new(Default::default);

#[cfg(any(test, feature = "test-support"))]
fn observe(nonce: &str) {
    let mut observed = OBSERVED.lock().unwrap_or_else(|error| error.into_inner());
    *observed.entry(nonce.into()).or_default() += 1;
}

#[cfg(any(test, feature = "test-support"))]
pub fn observed(nonce: &str) -> usize {
    OBSERVED
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .get(nonce)
        .copied()
        .unwrap_or_default()
}
