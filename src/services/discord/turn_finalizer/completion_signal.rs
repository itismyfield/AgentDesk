//! #3479 r9 — structural completion-signal split out of `turn_finalizer.rs`.
//!
//! PURE MOVE (no logic change): the `CompletionSignal` enum and the pure
//! `completion_signal_from_transcript()` derivation, plus their unit tests.
//! The parent re-exports both (`use self::completion_signal::{...}`) so the
//! `completion_signal_state` method, the watcher-backstop re-check, and the
//! existing tests all reference them byte-identically.

use super::*;

/// #3016 S1: the structural completion signal from the provider's JSONL
/// transcript, independent of the ledger.
/// - `Done` — strict reverse-scan found a definitive terminator (Claude
///   `result`/`system{...}`, Codex `turn.completed`): structurally over.
/// - `PausedLive` — in-flight or inconclusive evidence; conservatively a live,
///   paused turn.
/// - `Unknown` — no structured on-disk JSONL turn state (LegacyTmuxWrapper /
///   ProcessBackend, or a non-JSONL provider).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
// #3016 S3: wired into the watcher fresh-idle finalize decision.
pub enum CompletionSignal {
    Done,
    PausedLive,
    Unknown,
}

/// #3016 S1 (PURE) — the structural completion signal derived solely from the
/// provider's on-disk JSONL transcript. Shared by the public
/// `completion_signal_state` (see it for the Done/PausedLive/Unknown
/// rationale) and the reconciler's watcher-backstop liveness re-check.
pub fn completion_signal_from_transcript(
    provider: &ProviderKind,
    runtime_kind: Option<crate::services::agent_protocol::RuntimeHandoffKind>,
    transcript_path: &std::path::Path,
) -> CompletionSignal {
    if !crate::services::tui_turn_state::provider_runtime_has_structured_jsonl_turn_state(
        provider,
        runtime_kind,
    ) {
        return CompletionSignal::Unknown;
    }
    let Ok(metadata) = std::fs::metadata(transcript_path) else {
        return CompletionSignal::PausedLive;
    };
    if !metadata.is_file() || metadata.len() == 0 {
        return CompletionSignal::PausedLive;
    }
    if crate::services::tui_turn_state::jsonl_completion_scan_idle(provider, transcript_path) {
        CompletionSignal::Done
    } else {
        CompletionSignal::PausedLive
    }
}

#[cfg(test)]
mod tests {
    // =======================================================================
    // #3016 S1 — read-only completion-signal probes (#3479 r9: moved verbatim
    // from the parent test module; they exercise the `completion_signal_state`
    // method on `super::TurnFinalizer`, which delegates to the pure
    // `completion_signal_from_transcript` above).
    // Additive, dead until S3/S4; these prove the read-only contract now.
    // =======================================================================
    use super::*;
    use crate::services::agent_protocol::RuntimeHandoffKind;

    #[cfg(unix)]
    #[test]
    fn a_long_held_herdr_turn_ends_on_its_own_abort() {
        use crate::services::tui_o::shadow::{
            ShadowProvider, SourceBinding, binding_reader::source_id_for,
        };
        use crate::services::tui_o::writer::input_facts::{InputFacts, Ordered, TurnState};
        use serde_json::json;
        use std::io::Write;

        let poll_budget = 256 * 1024;
        let root = tempfile::tempdir().unwrap();
        let event =
            |kind: &str, id: &str| json!({"type":"event_msg","payload":{"type":kind,"turn_id":id}});
        let opener = event("task_started", "owned");
        let foreign = event("turn_aborted", "another");
        let own = event("turn_aborted", "owned");
        for kib in [70, 1100] {
            let path = root.path().join(format!("long-{kib}.jsonl"));
            let mut file = std::fs::File::create(&path).unwrap();
            let header = json!({"type":"session_meta","payload":{"id":"parent","cwd":"/tmp"}});
            writeln!(file, "{header}").unwrap();
            writeln!(file, "{opener}").unwrap();
            let reasoning = json!({
                "type":"response_item",
                "payload":{"type":"reasoning","summary":"x".repeat(1024)}
            });
            for _ in 0..kib {
                writeln!(file, "{reasoning}").unwrap();
            }
            writeln!(file, "{foreign}").unwrap();
            write!(file, "{own}").unwrap();
            let file_len = file.metadata().unwrap().len();
            let binding = SourceBinding {
                channel_id: 78,
                provider: ShadowProvider::Codex,
                source: source_id_for("parent", &path).unwrap(),
            };
            let mut reader = InputFacts::open_observation_at(binding, 0).unwrap();
            let mut polls = 0;
            while reader.observation_progress().0 < file_len {
                let before = reader.observation_progress();
                let fact = reader.poll(poll_budget).unwrap();
                let after = reader.observation_progress();
                assert!(after.0 > before.0);
                assert!(after.0 - before.0 <= poll_budget);
                assert_ne!(fact.state, TurnState::Idle);
                assert_eq!(reader.last_close_aborted(), None);
                polls += 1;
                assert!(polls < 10, "{kib} KiB never reached the partial abort");
            }
            assert!(kib < 1024 || polls > 4, "{kib} KiB read over {polls} polls");
            writeln!(file).unwrap();
            assert_eq!(reader.poll(poll_budget).unwrap().state, TurnState::Idle);
            assert_eq!(reader.last_close_aborted(), Some(true));
            assert!(reader.events().iter().any(|event| matches!(
                event,
                Ordered::Closed { native_turn_id: Some(id), aborted: true, .. } if id == "owned"
            )));
            let bytes = std::fs::read(&path).unwrap();
            std::fs::rename(&path, path.with_extension("prior")).unwrap();
            std::fs::write(&path, bytes).unwrap();
            assert!(reader.poll(poll_budget).is_err());
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_held_turn_ends_only_on_the_turn_its_reader_saw() {
        use crate::services::tui_o::shadow::{
            ShadowProvider, SourceBinding, binding_reader::source_id_for,
        };
        use crate::services::tui_o::writer::input_facts::{InputFacts, Ordered, TurnState};
        use serde_json::json;
        use std::os::unix::fs::MetadataExt;

        let root = tempfile::tempdir().unwrap();
        let event = |kind: &str, id: &str| {
            format!(
                "{}\n",
                json!({"type":"event_msg","payload":{"type":kind,"turn_id":id}})
            )
        };
        let header = format!(
            "{}\n",
            json!({"type":"session_meta","payload":{"id":"parent","cwd":"/tmp"}})
        );
        let opened = header.clone() + &event("task_started", "a");
        for id in ["a", "b"] {
            let path = root.path().join(format!("{id}.jsonl"));
            std::fs::write(&path, &opened).unwrap();
            let before = std::fs::metadata(&path).unwrap();
            let mut reader = InputFacts::open_observation_at(
                SourceBinding {
                    channel_id: 79,
                    provider: ShadowProvider::Codex,
                    source: source_id_for("parent", &path).unwrap(),
                },
                0,
            )
            .unwrap();
            assert_ne!(reader.poll(256 * 1024).unwrap().state, TurnState::Idle);
            let replacement =
                header.clone() + &event("task_started", id) + &event("turn_aborted", id);
            std::fs::write(&path, &replacement).unwrap();
            let after = std::fs::metadata(&path).unwrap();
            assert_eq!(before.ino(), after.ino());
            assert_eq!(
                after.len(),
                (opened.len() + event("turn_aborted", "a").len()) as u64
            );

            let result = reader.poll(256 * 1024);
            if id == "a" {
                assert_eq!(result.unwrap().state, TurnState::Idle);
                assert!(reader.events().iter().any(|event| matches!(
                    event,
                    Ordered::Closed { native_turn_id: Some(id), aborted: true, .. } if id == "a"
                )));
            } else {
                assert!(result.is_err() || result.is_ok_and(|fact| fact.state != TurnState::Idle));
                assert_eq!(reader.last_close_aborted(), None);
            }
        }
    }

    #[test]
    fn non_jsonl_runtime_never_borrows_a_terminal_from_a_readable_jsonl_file() {
        let transcript = write_transcript(&[
            r#"{"type":"user","message":{"role":"user","content":"go"}}"#,
            r#"{"type":"result","result":"done","session_id":"s"}"#,
            "",
        ]);
        assert_eq!(
            completion_signal_from_transcript(
                &ProviderKind::Claude,
                Some(RuntimeHandoffKind::ClaudeTui),
                transcript.path(),
            ),
            CompletionSignal::Done
        );
        for (provider, runtime) in [
            (
                ProviderKind::Claude,
                Some(RuntimeHandoffKind::ProcessBackend),
            ),
            (ProviderKind::Antigravity, None),
        ] {
            assert_eq!(
                completion_signal_from_transcript(&provider, runtime, transcript.path()),
                CompletionSignal::Unknown
            );
        }
    }

    fn write_transcript(lines: &[&str]) -> tempfile::NamedTempFile {
        let file = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(file.path(), lines.join("\n")).unwrap();
        file
    }

    // #3016 S3 (Concern 1): a COMPLETED Codex `agent_message` written right
    // before a tool call is MID-TURN — the turn has not ended. The lenient drain
    // probe would call this Idle, but the finalize `Done` decision uses the
    // turn-END-only probe, so it must resolve to PausedLive (NOT Done) and the
    // watcher therefore CANNOT over-finalize the live turn.
    #[test]
    fn completion_signal_codex_completed_agent_message_is_paused_live_not_done() {
        let fin = TurnFinalizer::spawn();
        for signal in [
            r#"{"type":"item.completed","item":{"type":"agent_message","text":"on it, running a tool next"}}"#,
            r#"{"type":"event_msg","payload":{"type":"task_complete"}}"#,
        ] {
            let file = write_transcript(&[
                r#"{"type":"session_meta","payload":{"id":"s","cwd":"/repo"}}"#,
                signal,
            ]);
            assert_eq!(
                fin.completion_signal_state(
                    &ProviderKind::Codex,
                    Some(RuntimeHandoffKind::CodexTui),
                    file.path(),
                ),
                CompletionSignal::PausedLive,
                "Codex mid-turn signal: {signal}",
            );
        }
    }

    // #3016 S3 (Concern 1): a Claude mid-turn assistant message (no terminator)
    // → PausedLive; and a Claude `system{init}` (session-start, not turn-end) is
    // at-rest to the drain probe but must NOT be Done for the finalize decision.
    #[test]
    fn completion_signal_claude_init_and_mid_turn_are_paused_live_not_done() {
        let fin = TurnFinalizer::spawn();
        for lines in [
            &[
                r#"{"type":"user","message":{"content":"hi"}}"#,
                r#"{"type":"assistant","message":{"content":[{"type":"text","text":"thinking"}]}}"#,
            ][..],
            &[r#"{"type":"system","subtype":"init","session_id":"s"}"#][..],
            &[
                r#"{"type":"result","result":"done","session_id":"s"}"#,
                r#"{"ty"#,
            ][..],
        ] {
            let file = write_transcript(lines);
            assert_eq!(
                fin.completion_signal_state(
                    &ProviderKind::Claude,
                    Some(RuntimeHandoffKind::ClaudeTui),
                    file.path(),
                ),
                CompletionSignal::PausedLive,
                "Claude mid-turn evidence: {lines:?}",
            );
        }
    }

    // #3016 S3 (Concern 1): a Claude `system{turn_duration}` IS a real turn-end
    // terminator → Done (the stricter probe still accepts the genuine
    // system-family turn boundary, not only `result`).
    #[test]
    fn completion_signal_claude_turn_duration_is_done() {
        let fin = TurnFinalizer::spawn();
        let file = write_transcript(&[
            r#"{"type":"user","message":{"content":"hi"}}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"done"}]}}"#,
            r#"{"type":"system","subtype":"turn_duration","session_id":"s"}"#,
        ]);
        assert_eq!(
            fin.completion_signal_state(
                &ProviderKind::Claude,
                Some(RuntimeHandoffKind::ClaudeTui),
                file.path(),
            ),
            CompletionSignal::Done,
        );
    }
}
