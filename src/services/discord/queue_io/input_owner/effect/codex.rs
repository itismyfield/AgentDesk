//! Owned Codex delivery on either host, with physical refusals kept apart from uncertain writes.
use std::path::PathBuf;
use std::sync::Arc;

use super::{Cause, Completion, Leaf, NoKey, Wait, refused};
use crate::services::claude_tui::busy_inject::Screen;
use crate::services::claude_tui::host_input::HostedPane;
use crate::services::claude_tui::{busy_inject, owner_input};
use crate::services::codex_tui::busy_inject as codex_inject;
use crate::services::discord::queue_io::human_input::CodexLedger;

/// One input as main's Codex busy transaction takes it, whichever host the pane runs on.
pub struct CodexInput {
    /// The logical session the history and the legacy ledger name.
    pub session: String,
    pub rollout: PathBuf,
    /// An observed model turn for diagnostics; empty when the readable rollout has none.
    pub target_turn: String,
    pub channel: u64,
    pub message: Option<u64>,
    pub source: String,
    pub author: String,
    pub name: String,
    pub nonce: String,
    pub text: String,
}

impl CodexInput {
    /// A reserved frame that is not main's busy frame of this input is refused before any key.
    fn frame_refused(&self, frame: &str) -> Option<Completion> {
        let (source, author, name) = (&self.source, &self.author, &self.name);
        if busy_inject::frame(source, author, name, &self.nonce, &self.text) == frame {
            return None;
        }
        owner_input::vetoed("frame_mismatch");
        Some(Completion::NotSent(NoKey::new(
            Cause::FrameMismatch,
            "frame_mismatch",
        )))
    }

    /// `inject` on main's request and ledger, its outcome or panic mapped as `run_codex` maps it;
    /// `probe` reads the pane once a modal refused it.
    fn run(
        &self,
        inject: impl FnOnce(
            &codex_inject::Request<'_>,
            &dyn codex_inject::Ledger,
        ) -> codex_inject::Outcome,
        probe: impl FnMut() -> Screen + Send + 'static,
    ) -> Completion {
        let pre_key_hold = owner_input::pre_key_hold_enabled(self.channel);
        let request = codex_inject::Request {
            session: &self.session,
            rollout: &self.rollout,
            source: &self.source,
            author: &self.author,
            name: &self.name,
            nonce: &self.nonce,
            text: &self.text,
            target_turn: &self.target_turn,
        };
        let ledger = CodexLedger {
            session: &self.session,
            nonce: &self.nonce,
            target_turn: &self.target_turn,
            message: self.message.map(poise::serenity_prelude::MessageId::new),
        };
        let inject = || inject(&request, &ledger);
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(inject));
        if let Ok(codex_inject::Outcome::NotSent(codex_inject::Veto::Modal)) = outcome {
            super::super::held_watch::arm(self.channel, Box::new(probe));
        }
        map(outcome, pre_key_hold, |detail| {
            unconfirmed(self.channel, &self.session, &self.nonce, detail)
        })
    }
}

/// A busy Codex pane: the owner's adapter on its execution, held to the physical pane it runs on.
pub struct BusyCodexHerdr {
    pub target: Arc<dyn HostedPane>,
    /// The pane's physical writer `socket_path#pane_id`, as its host names it.
    pub writer: String,
    pub input: CodexInput,
}

impl BusyCodexHerdr {
    pub fn leaf(self) -> Leaf {
        Box::new(move |frame| {
            if let Some(refused) = self.input.frame_refused(&frame) {
                return Ok(refused);
            }
            // The owner's first ready pins this pane, so it is bound before the adapter runs.
            if let Err(refused) = owner_input::bind_writer(&self.writer) {
                owner_input::vetoed(&refused);
                return Ok(Completion::NotSent(NoKey::new(Cause::Other, refused)));
            }
            let busy = crate::services::codex::herdr_turn::busy::inject;
            let target = self.target.clone();
            let vetoed = |screen: &str| codex_inject::screen::delivery_veto(screen).is_some();
            let probe = move || match target.dialog_screen() {
                Some(Some(capture)) if vetoed(&capture) => Screen::Blocked,
                Some(None) => Screen::Unknown,
                Some(Some(_)) | None => Screen::Ready,
            };
            Ok(self.input.run(
                |request, ledger| busy(self.target.as_ref(), request, ledger),
                probe,
            ))
        })
    }
}

fn refuse_veto(veto: codex_inject::Veto, pre_key_hold: bool) -> Completion {
    use codex_inject::Veto::*;
    let cause = match veto {
        InvalidInput => Cause::Other,
        Modal => Cause::Modal,
        LockContended => Cause::WriterBusy,
        PaneUnavailable => Cause::PaneUnavailable,
        NotSteerable => Cause::NotSteerable,
        NotBusy => Cause::NotBusy,
        TurnUnknown => Cause::TurnUnknown,
        TurnChanged => Cause::TurnChanged,
        TranscriptUnavailable => Cause::TranscriptUnavailable,
        LoadFailed => Cause::BufferUnavailable,
        LedgerFull => Cause::LedgerUnavailable,
        AmbiguousIdenticalPending => Cause::PriorPending,
    };
    let wait = match veto {
        InvalidInput => Wait::Never,
        Modal => Wait::Turn,
        _ => Wait::Unproven,
    };
    refused(NoKey::new(cause, format!("{veto:?}")), wait, pre_key_hold)
}

/// Main's `run_codex` mapping: a veto proves nothing reached the pane, a paste or Enter failure
/// and a panic may have, and a local paste and Enter is the submission.
fn map(
    outcome: std::thread::Result<codex_inject::Outcome>,
    pre_key_hold: bool,
    alert: impl Fn(&'static str) -> String,
) -> Completion {
    use codex_inject::{Outcome, Unconfirmed};
    match outcome {
        Ok(Outcome::NotSent(veto)) => refuse_veto(veto, pre_key_hold),
        Ok(Outcome::Injected) => Completion::Submitted,
        Ok(Outcome::Unconfirmed(Unconfirmed::PasteFailed)) => {
            Completion::WriteUncertain(alert("paste_failed"))
        }
        Ok(Outcome::Unconfirmed(Unconfirmed::EnterFailed)) => {
            Completion::WriteUncertain(alert("enter_failed"))
        }
        Err(_) => Completion::WriteUncertain(alert("executor_failed")),
    }
}

/// The one alert of an effect that may have reached the pane, as main records it.
fn unconfirmed(channel: u64, session: &str, nonce: &str, detail: &str) -> String {
    let payload = serde_json::json!({
        "detail": detail,
        "nonce": nonce,
        "tmux_session": session,
        "owner": true,
    });
    tracing::warn!(channel_id = channel, %payload, "owner busy Codex input unconfirmed");
    crate::services::observability::events::record_simple(
        "busy_inject_unconfirmed",
        Some(channel),
        Some("codex"),
        payload,
    );
    detail.into()
}

#[cfg(test)]
#[path = "codex_herdr_tests.rs"]
mod herdr_tests;
