use std::path::PathBuf;
use std::sync::Arc;

use super::{Cause, Completion, Leaf, NoKey, Wait, refused};
use crate::services::chat::queue::human_input::CodexLedger;
use crate::services::claude_tui::busy_inject::Screen;
use crate::services::claude_tui::{busy_inject, owner_input};
use crate::services::codex_tui::busy_inject as codex_inject;
use crate::services::codex_tui::signal::CodexPane;

pub struct CodexInput {
    pub session: String,
    pub rollout: PathBuf,
    pub target_turn: String,
    pub channel: u64,
    pub message: Option<u64>,
    pub source: String,
    pub author: String,
    pub name: String,
    pub nonce: String,
    pub text: String,
}

pub struct BusyCodex {
    pub target: Arc<dyn CodexPane>,
    pub writer: String,
    pub input: CodexInput,
}

impl BusyCodex {
    pub fn leaf(self) -> Leaf {
        Box::new(move |frame| {
            let input = self.input;
            let (source, author, name) = (&input.source, &input.author, &input.name);
            if busy_inject::frame(source, author, name, &input.nonce, &input.text) != frame {
                return Ok(Completion::frame_mismatch());
            }
            if let Err(refused) = owner_input::bind_writer(&self.writer) {
                owner_input::vetoed(&refused);
                return Ok(Completion::NotSent(NoKey::new(Cause::Other, refused)));
            }
            Ok(input.run(self.target))
        })
    }
}

impl CodexInput {
    fn run(self, target: Arc<dyn CodexPane>) -> Completion {
        use codex_inject::{Outcome, Unconfirmed, Veto};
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
            message: self.message.map(crate::domain::ids::MessageId::new),
        };
        let inject = || {
            crate::services::codex::hosted_turn::busy::inject(target.as_ref(), &request, &ledger)
        };
        let detail = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(inject)) {
            Ok(Outcome::NotSent(veto)) => {
                if veto == Veto::Modal {
                    let probe = move || match target.admit(&self.rollout) {
                        Ok(()) if target.waiting_for_choice(false) => Screen::Blocked,
                        Ok(()) => Screen::Ready,
                        Err(Veto::Modal) => Screen::Blocked,
                        Err(_) => Screen::Unknown,
                    };
                    super::super::held_watch::arm(self.channel, Box::new(probe));
                }
                return refuse_veto(veto, pre_key_hold);
            }
            Ok(Outcome::Injected) => return Completion::Submitted,
            Ok(Outcome::Unconfirmed(Unconfirmed::PasteFailed)) => "paste_failed",
            Ok(Outcome::Unconfirmed(Unconfirmed::EnterFailed)) => "enter_failed",
            Err(_) => "executor_failed",
        };
        let payload = serde_json::json!({
            "detail": detail,
            "nonce": self.nonce,
            "tmux_session": self.session,
            "owner": true,
        });
        tracing::warn!(channel_id = self.channel, %payload, "owner busy Codex input unconfirmed");
        crate::services::observability::events::record_simple(
            "busy_inject_unconfirmed",
            Some(self.channel),
            Some("codex"),
            payload,
        );
        Completion::WriteUncertain(detail.into())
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
    };
    let wait = match veto {
        InvalidInput => Wait::Never,
        Modal => Wait::Turn,
        _ => Wait::Unproven,
    };
    refused(NoKey::new(cause, format!("{veto:?}")), wait, pre_key_hold)
}
