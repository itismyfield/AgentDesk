use super::CancelToken;

pub(super) use super::claude_stop_identity::ClaudeStopTurnIdentity;

pub(super) struct ClaudeStopDeliveryReservation<'a> {
    token: &'a CancelToken,
}

impl<'a> ClaudeStopDeliveryReservation<'a> {
    pub(super) fn claim(token: &'a CancelToken) -> Option<Self> {
        if token.claim_claude_interrupt() {
            Some(Self { token })
        } else {
            None
        }
    }
}

impl Drop for ClaudeStopDeliveryReservation<'_> {
    fn drop(&mut self) {
        let _ = self.token.release_claude_interrupt_claim();
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum ClaudeTuiInterruptPhase {
    PromptReady,
    UserSubmitted,
    ActiveGeneration,
    Ambiguous,
}

impl ClaudeTuiInterruptPhase {
    pub(super) const fn as_str(self) -> &'static str {
        match self {
            Self::PromptReady => "prompt_ready",
            Self::UserSubmitted => "user_submitted",
            Self::ActiveGeneration => "active_generation",
            Self::Ambiguous => "ambiguous",
        }
    }
}

pub fn claude_tui_stop_pane_evidence(pane: &str) -> (bool, bool) {
    let (ready, active) = super::claude_stop_pane::legacy_evidence(pane);
    (ready, !super::claude_stop_pane::veto(pane) && active)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn write_turn(path: &Path, entry_id: Option<&str>, text: &str) {
        let mut user = serde_json::json!({
            "type": "user",
            "message": { "role": "user", "content": text }
        });
        if let Some(entry_id) = entry_id {
            user["uuid"] = serde_json::Value::String(entry_id.to_string());
        }
        let assistant = serde_json::json!({
            "type": "assistant",
            "message": { "content": [] }
        });
        std::fs::write(path, format!("{user}\n{assistant}\n"))
            .expect("write Claude transcript fixture");
    }

    #[test]
    fn tool_result_user_envelope_does_not_advance_turn_identity() {
        let temp = tempfile::tempdir().expect("temp transcript root");
        let path = temp.path().join("turn.jsonl");
        write_turn(&path, Some("turn-a"), "first");
        let identity =
            ClaudeStopTurnIdentity::capture(path.to_str().unwrap()).expect("capture turn identity");
        std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .and_then(|mut file| {
                use std::io::Write;
                writeln!(
                    file,
                    "{}",
                    serde_json::json!({
                        "type": "user",
                        "message": {
                            "role": "user",
                            "content": [{ "type": "tool_result", "content": "done" }]
                        },
                        "uuid": "tool-result-a"
                    })
                )
            })
            .expect("append tool_result fixture");

        assert!(
            identity.still_current(),
            "tool_result activity inside one turn must not make a valid stop stale"
        );
    }

    #[test]
    fn turn_identity_rejects_newer_user_entry_before_delivery() {
        let temp = tempfile::tempdir().expect("temp transcript root");
        let path = temp.path().join("turn.jsonl");
        write_turn(&path, Some("turn-a"), "first");
        let identity = ClaudeStopTurnIdentity::capture(path.to_str().unwrap())
            .expect("capture turn A identity");
        assert!(identity.still_current());

        write_turn(&path, Some("turn-b"), "second");
        assert!(
            !identity.still_current(),
            "a stale stop must not pass the write-adjacent fence after turn B starts"
        );
    }

    #[test]
    fn turn_identity_without_uuid_still_detects_replaced_turn() {
        let temp = tempfile::tempdir().expect("temp transcript root");
        let path = temp.path().join("turn.jsonl");
        write_turn(&path, None, "first");
        let identity = ClaudeStopTurnIdentity::capture(path.to_str().unwrap())
            .expect("capture identity without uuid");
        assert!(identity.still_current());

        write_turn(&path, None, "second");
        assert!(!identity.still_current());
    }
}

#[cfg(all(test, unix))]
#[path = "claude_stop_pane_tests.rs"]
mod pane_tests;
