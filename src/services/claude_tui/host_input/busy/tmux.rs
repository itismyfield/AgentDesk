//! The existing tmux transaction and the cause its held watch reads.
use std::sync::Arc;

use super::{BusyOutcome, BusyProbe, BusyReport};
use crate::services::claude_tui::busy_inject::{
    self, Outcome, Request, Screen, Veto, WriteFailure,
};
use crate::services::claude_tui::{guarded_outcome, owner_input};
use crate::services::provider::CancelToken;
use crate::services::session_host::TmuxHost;

pub(super) struct Adapter {
    pub(super) pane: busy_inject::BusyTarget,
    pub(super) timing: &'static busy_inject::Timing,
    pub(super) declared: bool,
    pub(super) cancel: Arc<CancelToken>,
}

impl Adapter {
    pub(super) fn submit(&self, request: &Request<'_>) -> BusyReport {
        let report = guarded_outcome::with_receipt_sink(Some(&self.cancel), || {
            busy_inject::inject_owned(&self.pane, request, self.timing, self.declared)
        });
        if matches!(report.outcome, Outcome::NotSent(_))
            && self.cancel.native_stop.receipt_sink().stopped_before_key()
        {
            return BusyReport::outcome(BusyOutcome::Stopped);
        }
        let outcome = match report.outcome {
            Outcome::NotSent(veto) => {
                let probe = self.probe(veto, request);
                let mut stopped = BusyReport::not_sent(veto, probe);
                stopped.draft_unproven = report.draft_unproven;
                return stopped;
            }
            Outcome::Injected => match busy_inject::confirm(request, &report, self.timing) {
                Ok(()) => BusyOutcome::Submitted,
                Err(error) => BusyOutcome::Uncertain(error.reason()),
            },
            Outcome::Failed(WriteFailure::Stash) => BusyOutcome::Failed("stash_failed"),
            Outcome::Failed(WriteFailure::Paste) => BusyOutcome::Uncertain("paste_failed"),
            Outcome::Failed(WriteFailure::Enter) => BusyOutcome::Uncertain("enter_failed"),
        };
        BusyReport {
            outcome,
            draft_unproven: report.draft_unproven,
        }
    }
}

impl Adapter {
    fn probe(&self, veto: Veto, request: &Request<'_>) -> Option<BusyProbe> {
        let pane = self.pane.clone();
        match veto {
            Veto::Modal | Veto::CopyMode => {
                Some(Box::new(move || busy_inject::screen_submits(&pane)))
            }
            Veto::LoadFailed if owner_input::buffer_failed() => {
                Some(cause(pane.clone(), loads(pane)))
            }
            Veto::TranscriptUnavailable => {
                let transcript = request.transcript.to_path_buf();
                Some(cause(pane, move || transcript.exists()))
            }
            _ => None,
        }
    }
}

pub fn cause(
    pane: busy_inject::BusyTarget,
    mut clear: impl FnMut() -> bool + Send + 'static,
) -> BusyProbe {
    Box::new(move || match clear() {
        true => Screen::Ready,
        false => busy_inject::lost(&pane),
    })
}

pub fn loads(pane: busy_inject::BusyTarget) -> impl FnMut() -> bool + Send + 'static {
    move || {
        let buffer = "agentdesk-owner-load-probe";
        let loaded = TmuxHost.load_busy_text(&pane, buffer, "probe");
        if loaded {
            TmuxHost.discard_busy_buffer(&pane, buffer);
        }
        loaded
    }
}
