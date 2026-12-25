use super::{frame, transcript_submission};
use std::{fs, io::Write};

const NONCE: &str = "abcd1234";

#[test]
fn human_frames_match_transcript_line_breaks() {
    use super::exact_receipt;
    use crate::services::codex_tui::input::{TuiInputAction, owned_prompt_plan};
    use crate::services::tui_input::human_frame::idle;

    for (body, suffix, matches) in [
        ("first\nsecond\u{2028}third", "\nfirst\nsecond\nthird", true),
        ("first\u{2029}second", "\nfirst\nsecond", true),
        ("first\r\nsecond", "\nfirst\nsecond", true),
        ("first\rsecond", "\nfirst\nsecond", true),
        ("\u{2028}first", "\n\nfirst", true),
        ("\u{2028}first\nsecond", "\n\nfirst\nsecond", true),
        ("first\nsecond", "\nfirst\nsecond", true),
        ("ordinary", " ordinary", true),
        ("ordinary", " other text", false),
    ] {
        for (tag, sent) in [
            ("", idle("ann", "720205", body)),
            (
                " · ca720251",
                frame("discord", "720205", "ann", "ca720251", body),
            ),
        ] {
            let recorded = format!("[User: ann (ID: 720205){tag}]{suffix}");
            let paste =
                format!("<pasted_content id=\"a012\">\n{recorded}\n</pasted_content id=\"a012\">");
            let folded_paste = format!("\n\n{paste}\n");
            for receipt in [&recorded, &paste, &folded_paste] {
                assert_eq!(
                    exact_receipt(receipt, &sent),
                    matches,
                    "{body:?} in {receipt:?}"
                );
            }
            if matches {
                assert_eq!(
                    owned_prompt_plan(&sent).unwrap(),
                    [TuiInputAction::PasteBuffer(recorded), TuiInputAction::Enter],
                );
            }
        }
    }
}

fn real(mut record: serde_json::Value) -> String {
    record["sessionId"] = "6245-session".into();
    record["timestamp"] = "2026-10-06T00:00:00.000Z".into();
    record.to_string()
}

fn enqueue_record(content: &str) -> String {
    real(serde_json::json!({"type": "queue-operation", "operation": "enqueue", "content": content}))
        + "\n"
}

#[test]
fn scanner_ignores_nonprompt_evidence_and_incomplete_or_prior_records() {
    let _runtime = crate::config::TestRuntimeRootGuard::new();
    let expected = frame("iMessage", "200", "ann", NONCE, "첫 줄\n둘째 줄");
    let directory = tempfile::tempdir().unwrap();
    let transcript = directory.path().join("native.jsonl");
    fs::write(&transcript, "").unwrap();
    let path = &transcript;
    let mut file = fs::OpenOptions::new().append(true).open(path).unwrap();
    file.write_all(enqueue_record(&expected).as_bytes())
        .unwrap();
    let offset = fs::metadata(path).unwrap().len();
    let session = format!("scanner-{}", uuid::Uuid::new_v4());
    let owner = ("claude", session.as_str(), NONCE, "200");
    let in_attempt = crate::services::tui_input::human_frame::history::v2::in_attempt;
    in_attempt(owner, path, offset, &expected, || {
        for record in [
            serde_json::json!({"type": "assistant", "message": {"content": expected}}),
            serde_json::json!({"type": "user", "isMeta": true, "message": {"content": expected}}),
            serde_json::json!({"type": "user", "isSidechain": true, "message": {"content": expected}}),
            serde_json::json!({"type": "user", "message": {"content": [{"type": "tool_result", "content": expected}]}}),
            serde_json::json!({"type": "queue-operation", "operation": "remove", "content": expected}),
            serde_json::json!({"type": "attachment", "attachment": {"type": "queued_command", "commandMode": "bash", "prompt": expected}}),
            serde_json::json!({"type": "queue-operation", "operation": "enqueue", "content": frame("iMessage", "200", "ann", "ffff0000", "are you there?")}),
        ] {
            writeln!(file, "{}", real(record.clone())).unwrap();
            assert_eq!(
                transcript_submission(path, offset, NONCE, &expected),
                None,
                "this record cannot acknowledge or contaminate a prompt: {record}"
            );
        }
        write!(file, "{}", enqueue_record(&expected).trim_end_matches('\n')).unwrap();
        assert_eq!(transcript_submission(path, offset, NONCE, &expected), None);
        writeln!(file).unwrap();
        assert_eq!(
            transcript_submission(path, offset, NONCE, &expected),
            Some(true)
        );
        assert_eq!(
            transcript_submission(
                path,
                fs::metadata(path).unwrap().len() + 1,
                NONCE,
                &expected
            ),
            None
        );
        let split_offset = fs::metadata(path).unwrap().len();
        let blocks: Vec<_> = expected
            .lines()
            .map(|text| serde_json::json!({"type": "text", "text": text}))
            .collect();
        assert!(blocks.len() > 1);
        writeln!(
            file,
            "{}",
            real(serde_json::json!({"type": "user", "message": {"content": blocks}}))
        )
        .unwrap();
        assert_eq!(
            transcript_submission(path, split_offset, NONCE, &expected),
            Some(true),
            "a complete frame split across text blocks is an exact receipt"
        );
        assert_eq!(
            transcript_submission(&directory.path().join("missing"), 0, NONCE, &expected),
            None
        );
        let old = directory.path().join("old.jsonl");
        fs::rename(path, &old).unwrap();
        fs::copy(old, path).unwrap();
        assert_eq!(transcript_submission(path, offset, NONCE, &expected), None);
    });
}

#[test]
fn the_current_frame_beside_an_image_is_its_own_mixed_receipt() {
    use crate::services::tui_input::human_frame::history;
    use serde_json::json;
    let _runtime = crate::config::TestRuntimeRootGuard::new();
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("native.jsonl");
    std::fs::write(&path, "").unwrap();
    let session = format!("receipt-image-{}", uuid::Uuid::new_v4());
    let text = frame("discord", "720205", "ann", "ca720281", "그림과 함께");
    let owner = ("claude", session.as_str(), "ca720281", "720205");
    let mut file = std::fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .unwrap();
    let content = json!([{"type": "text", "text": text},
        {"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": ""}}]);
    let record = json!({"type": "user", "message": {"content": content}});
    writeln!(file, "{record}").unwrap();
    let submission = history::v2::in_attempt(owner, &path, 0, &text, || {
        transcript_submission(&path, 0, "ca720281", &text)
    });
    assert_eq!(submission, Some(false));
}

#[cfg(unix)]
#[test]
fn mixed_receipt_ignores_only_another_frame_from_the_prepared_channel_source() {
    use crate::services::tui_input::human_frame::history::v2::{self, native};
    use sha2::{Digest, Sha256};
    use std::sync::Arc;
    let _root = crate::config::TestRuntimeRootGuard::new();
    let directory = tempfile::tempdir().unwrap();
    let wanted = frame("discord", "123", "ann", NONCE, "one line");
    let other = format!("{wanted} and more text");
    for (name, channel, later, result) in [
        ("same-source", 1, false, None),
        ("other-channel", 2, false, Some(false)),
        ("later-offset", 1, true, Some(false)),
    ] {
        let path = directory.path().join(name);
        fs::write(&path, enqueue_record(&other)).unwrap();
        let offset = if later {
            fs::metadata(&path).unwrap().len()
        } else {
            0
        };
        let (_, mut other_ticket) = v2::in_attempt(
            ("claude", "mixed-pane", "bbbb1111", "123"),
            &path,
            offset,
            &other,
            || v2::scoped_channel_ticket().unwrap(),
        );
        other_ticket.channel_id = channel;
        let (namespace, current) = v2::in_attempt(
            ("claude", "mixed-pane", NONCE, "123"),
            &path,
            0,
            &wanted,
            || v2::scoped_channel_ticket().unwrap(),
        );
        let registration = Arc::new(native::EvidenceRegistration {
            namespace: namespace.clone(),
            ticket: other_ticket,
            frame_hash: native::frame_hashes(&other)[0].clone(),
            exact_frame_hash: format!("{:x}", Sha256::digest(other.as_bytes())),
            receipts: Vec::new(),
            devices: Vec::new(),
            candidate: true,
            absorbed_membership: None,
            not_sent: false,
            barrier: None,
        });
        assert_eq!(
            v2::with_channel_attempt(
                &namespace,
                &current,
                &wanted,
                Some(vec![registration].into()),
                || transcript_submission(&path, 0, NONCE, &wanted),
            )
            .unwrap(),
            result,
            "{name}"
        );
    }
}
