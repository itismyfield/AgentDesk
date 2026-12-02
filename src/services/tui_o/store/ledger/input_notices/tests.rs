use crate::services::tui_o::shadow::{ShadowProvider, SourceId, SourceRange, UnitKey, UnitKind};
use crate::services::tui_o::store::ledger::input_notices::*;
use crate::services::tui_o::store::ledger::{LedgerEntry, LedgerState, LocalRetryMark};
use crate::services::tui_o::writer::input_notices::NoticeOrigin;
use chrono::Utc;
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;

fn evidence(uuid: &str, prompt: &str, start: u64) -> NoticeEvidence {
    let raw_record = serde_json::to_vec(&serde_json::json!({
        "type": "user", "uuid": uuid,
        "message": {"role": "user", "content": prompt}
    }))
    .unwrap();
    let record = SourceRange {
        source: SourceId {
            session_id: "native".into(),
            path: "/tmp/transcript.jsonl".into(),
            dev: 1,
            ino: 2,
        },
        start,
        end: start + raw_record.len() as u64 + 1,
    };
    NoticeEvidence {
        record: record.clone(),
        raw_record,
        prompt: Some(prompt.into()),
        prompt_sha256: Some(hex::encode(Sha256::digest(prompt.as_bytes()))),
        unit_key: Some(UnitKey {
            channel_id: 7,
            provider: ShadowProvider::Claude,
            native_key: uuid.into(),
            kind: UnitKind::InputNotice,
        }),
        payload: Some(format!("-# ⌨️ {prompt}")),
        origin: Some(Box::new(NoticeOrigin {
            record,
            logical_session: "pane".into(),
            binding_seq: 1,
            execution_nonce: "original".into(),
        })),
    }
}

fn snapshot(evidence: &NoticeEvidence) -> MigrationSnapshot {
    MigrationSnapshot {
        sources: vec![MigrationSource {
            source: evidence.record.source.clone(),
            lower: 0,
            upper: 20_000,
            prefix_hash: "0".repeat(64),
        }],
        binding_checkpoint: 4,
        history: MigrationHistory::Fixed {
            lower: 10,
            upper: 90,
        },
    }
}

fn apply(state: &mut LedgerState, entry: NoticeEntry) {
    state.apply_for_test(
        Utc::now(),
        LedgerEntry::InputNotice {
            entry: Box::new(entry),
        },
    );
}

fn replay_materialized(inputs: &[NoticeEvidence]) -> LedgerState {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("ledger.jsonl");
    std::fs::File::create(&path).unwrap();
    for input in inputs {
        crate::services::tui_o::store::ledger::append_for_test(
            &path,
            Utc::now(),
            &LedgerEntry::InputNotice {
                entry: Box::new(NoticeEntry::Materialized {
                    evidence: Box::new(input.clone()),
                }),
            },
        )
        .unwrap();
    }
    crate::services::tui_o::store::ledger::recover_for_test(&path, 10).unwrap()
}

#[test]
fn rerendered_materialized_replay_keeps_first_payload_and_enriches_missing_fields() {
    for reverse in [false, true] {
        for missing_payload in [false, true] {
            let mut first = evidence("p", "first\n\nhttps://example.com/a_b", 0);
            let mut next = first.clone();
            next.payload = Some("another renderer's payload".into());
            if reverse {
                std::mem::swap(&mut first.payload, &mut next.payload);
            }
            if missing_payload {
                first.payload = None;
            }
            first.origin = None;
            let state = replay_materialized(&[first.clone(), next.clone()]);
            assert_eq!(state.violation(), None);
            let mut expected = first.clone();
            expected.payload = first.payload.or(next.payload);
            expected.origin = next.origin;
            assert_eq!(
                state.input_notices().evidence.values().next(),
                Some(&expected)
            );
        }
    }
    let first = evidence("p", "first", 0);
    let mut partial = first.clone();
    partial.payload = None;
    partial.origin = None;
    let state = replay_materialized(&[first.clone(), partial]);
    assert_eq!(state.violation(), None);
    assert_eq!(state.input_notices().evidence.values().next(), Some(&first));
}

#[test]
fn rerendered_materialized_replay_still_rejects_source_field_conflicts() {
    let first = evidence("p", "first", 0);
    let mut changed_origin = first.clone();
    changed_origin.origin.as_mut().unwrap().execution_nonce = "other".into();
    let mut changed_key = first.clone();
    changed_key.unit_key.as_mut().unwrap().channel_id += 1;
    let mut changed_prompt = first.clone();
    changed_prompt.prompt = Some("other".into());
    changed_prompt.prompt_sha256 = Some(hex::encode(Sha256::digest(b"other")));
    let mut changed_digest = first.clone();
    changed_digest.prompt_sha256 = Some("f".repeat(64));
    let mut changed_raw = first.clone();
    let bytes = String::from_utf8(changed_raw.raw_record).unwrap();
    changed_raw.raw_record = bytes
        .replace("\"role\":\"user\"", "\"role\":\"USER\"")
        .into_bytes();
    assert_ne!(changed_raw.raw_record, first.raw_record);
    for mut changed in [
        changed_origin,
        changed_key,
        changed_prompt,
        changed_digest,
        changed_raw,
    ] {
        changed.payload = Some("another renderer's payload".into());
        let state = replay_materialized(&[first.clone(), changed]);
        assert!(state.violation().is_some());
        assert_eq!(state.input_notices().evidence.values().next(), Some(&first));
    }
}

fn owned_settlement(input: &NoticeEvidence) -> NoticeEntry {
    NoticeEntry::Settled {
        record: input.record.clone(),
        settlement: Box::new(Settlement {
            proof: Settled::Owned {
                origin: input.origin.clone().unwrap(),
                native_key: input.unit_key.as_ref().unwrap().native_key.clone(),
                prompt_sha256: input.prompt_sha256.clone().unwrap(),
                owner: "legacy:source-bound-fixture".into(),
            },
            expired_after: None,
        }),
    }
}

#[test]
fn settled_policy_replays_without_origin_and_never_accepts_a_human_header() {
    for (prompt, nonhuman) in [
        ("<command-name>/clear</command-name>", true),
        ("<task-notification>machine event</task-notification>", true),
        (
            "<subagent_notification>machine event</subagent_notification>",
            true,
        ),
        (
            "This session is being continued from a previous conversation",
            true,
        ),
        ("/context", true),
        ("[User: ann (ID: 7)]\ndirect twin", false),
        (
            "<local-command-caveat>text</local-command-caveat><task-notification>quoted</task-notification>",
            false,
        ),
    ] {
        assert_eq!(
            crate::services::discord::input_notice_content(prompt).is_none(),
            nonhuman
        );
        let mut input = evidence("policy", prompt, 0);
        input.origin = None;
        input.unit_key = None;
        input.payload = None;
        let mut state = LedgerState::starting_at_for_test(0);
        apply(
            &mut state,
            NoticeEntry::Materialized {
                evidence: Box::new(input.clone()),
            },
        );
        apply(
            &mut state,
            NoticeEntry::Settled {
                record: input.record.clone(),
                settlement: Box::new(Settlement {
                    proof: Settled::Policy {
                        prompt_sha256: input.prompt_sha256.clone().unwrap(),
                    },
                    expired_after: None,
                }),
            },
        );
        if !nonhuman {
            assert!(state.violation().is_some());
            assert!(state.input_notices().settled.is_empty());
        } else {
            assert!(crate::services::discord::input_notice_content(prompt).is_none());
            assert!(state.violation().is_none());
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("ledger.jsonl");
            std::fs::File::create(&path).unwrap();
            for entry in [
                NoticeEntry::Materialized {
                    evidence: Box::new(input.clone()),
                },
                NoticeEntry::Settled {
                    record: input.record.clone(),
                    settlement: Box::new(
                        state
                            .input_notices()
                            .settled
                            .values()
                            .next()
                            .unwrap()
                            .clone(),
                    ),
                },
            ] {
                crate::services::tui_o::store::ledger::append_for_test(
                    &path,
                    Utc::now(),
                    &LedgerEntry::InputNotice {
                        entry: Box::new(entry),
                    },
                )
                .unwrap();
            }
            let bytes = std::fs::read(&path).unwrap();
            let replay = crate::services::tui_o::store::ledger::recover_for_test(&path, 0).unwrap();
            assert_eq!(replay.input_notices(), state.input_notices());
            assert_eq!(std::fs::read(path).unwrap(), bytes);
        }
    }
}
