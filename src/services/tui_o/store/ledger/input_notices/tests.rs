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

fn terminal(state: &LedgerState, input: &NoticeEvidence) -> bool {
    let record = &input.record;
    let id = (record.source.clone(), record.start, record.end);
    let notices = state.input_notices();
    notices.terminal_for_test(state, &id, &notices.evidence[&id])
}

fn only_materialized(state: &NoticeState) -> Option<NoticeEvidence> {
    state
        .evidence
        .values()
        .next()
        .map(RetainedNoticeEvidence::materialized_for_test)
}

#[test]
fn materialized_unresolved_input_replays_raw_evidence_without_a_receipt() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("ledger.jsonl");
    std::fs::File::create(&path).unwrap();
    let mut input = evidence("p", "same", 0);
    input.unit_key = None;
    input.origin = None;
    let entries = [
        NoticeEntry::MigrationStarted {
            snapshot: snapshot(&input),
        },
        NoticeEntry::Materialized {
            evidence: Box::new(input.clone()),
        },
        NoticeEntry::MigrationUnresolved {
            record: input.record.clone(),
            reason: "native attribution unavailable".into(),
            candidates: vec![40, 50],
        },
    ];
    let mut expected = LedgerState::starting_at_for_test(100);
    for entry in entries {
        let entry = LedgerEntry::InputNotice {
            entry: Box::new(entry),
        };
        let at = Utc::now();
        crate::services::tui_o::store::ledger::append_for_test(&path, at, &entry).unwrap();
        expected.apply_for_test(at, entry);
    }
    let replay = crate::services::tui_o::store::ledger::recover_for_test(&path, 100).unwrap();
    assert_eq!(replay, expected);
    assert!(replay.violation().is_none());
    assert_eq!(only_materialized(replay.input_notices()), Some(input));
    assert_eq!(replay.input_notices().unresolved.len(), 1);
    assert_eq!(
        replay.input_notices().reserved_ids,
        BTreeSet::from([40, 50])
    );
    assert_eq!(replay.excluded_count_for_test(), 0);
    assert_eq!((replay.anchor(), replay.next_serial()), (100, 0));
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
fn stored_agent_message_memo_still_replays() {
    let prompt = r#"<agent-message from="child">메모</agent-message>"#;
    let mut memo = evidence("memo", prompt, 0);
    memo.raw_record = serde_json::to_vec(&serde_json::json!({
        "type": "queue-operation", "operation": "remove", "reason": "absorbed_mid_turn",
        "commandUuid": "memo", "content": prompt
    }))
    .unwrap();
    memo.record.end = memo.raw_record.len() as u64 + 1;
    memo.origin = None;
    assert_eq!(replay_materialized(&[memo]).violation(), None);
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
            assert_eq!(only_materialized(state.input_notices()), Some(expected));
        }
    }
    let first = evidence("p", "first", 0);
    let mut partial = first.clone();
    partial.payload = None;
    partial.origin = None;
    let state = replay_materialized(&[first.clone(), partial]);
    assert_eq!(state.violation(), None);
    assert_eq!(only_materialized(state.input_notices()), Some(first));
}

#[test]
fn materialized_prompt_must_match_raw_even_without_digest_or_native_key() {
    let mut first = evidence("p", "first", 0);
    first.prompt_sha256 = None;
    first.unit_key = None;
    let mut changed = first.clone();
    changed.prompt = Some("other".into());
    for inputs in [vec![changed.clone()], vec![first.clone(), changed]] {
        let state = replay_materialized(&inputs);
        assert_eq!(
            state.violation(),
            Some("input notice prompt or native key mismatches its raw record")
        );
        assert_eq!(state.input_notices().evidence.len(), inputs.len() - 1);
        if inputs.len() == 2 {
            assert_eq!(
                only_materialized(state.input_notices()).as_ref(),
                Some(&first)
            );
        }
    }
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
        assert_eq!(
            only_materialized(state.input_notices()).as_ref(),
            Some(&first)
        );
    }
}

#[test]
fn legacy_import_is_one_atomic_receipt_without_moving_body_frontiers() {
    let first = evidence("p", "same", 0);
    let second = evidence("q", "same", 1_000);
    let mut state = LedgerState::starting_at_for_test(100);
    apply(
        &mut state,
        NoticeEntry::MigrationStarted {
            snapshot: snapshot(&first),
        },
    );
    for input in [&first, &second] {
        apply(
            &mut state,
            NoticeEntry::Materialized {
                evidence: Box::new(input.clone()),
            },
        );
    }
    let key = first.unit_key.clone().unwrap();
    apply(
        &mut state,
        NoticeEntry::LegacyImported {
            input_key: key.clone(),
            msg_id: 40,
        },
    );
    assert!(state.violation().is_none());
    assert_eq!(state.excluded(&key), Some("input_notice_legacy_imported"));
    assert_eq!(state.input_notices().imported.get(&key), Some(&40));
    assert!(terminal(&state, &first));
    assert!(!terminal(&state, &second));
    assert_eq!((state.anchor(), state.next_serial()), (100, 0));
    let imported = state.clone();
    apply(
        &mut state,
        NoticeEntry::LegacyImported {
            input_key: key,
            msg_id: 40,
        },
    );
    assert_eq!(state, imported);
    apply(
        &mut state,
        NoticeEntry::LegacyImported {
            input_key: second.unit_key.clone().unwrap(),
            msg_id: 40,
        },
    );
    assert!(state.violation().is_some());
    assert!(state.excluded(second.unit_key.as_ref().unwrap()).is_none());
    assert_eq!(state.input_notices().imported.len(), 1);
}

#[test]
fn frozen_cohort_does_not_expand_or_import_outside_evidence_and_history() {
    let input = evidence("p", "same", 0);
    let initial = snapshot(&input);
    let mut state = LedgerState::default();
    apply(
        &mut state,
        NoticeEntry::MigrationStarted {
            snapshot: initial.clone(),
        },
    );
    apply(
        &mut state,
        NoticeEntry::Materialized {
            evidence: Box::new(input.clone()),
        },
    );
    for id in [0, 10, 91] {
        let mut invalid = state.clone();
        apply(
            &mut invalid,
            NoticeEntry::LegacyImported {
                input_key: input.unit_key.clone().unwrap(),
                msg_id: id,
            },
        );
        assert!(invalid.violation().is_some());
        assert!(invalid.excluded(input.unit_key.as_ref().unwrap()).is_none());
    }
    let mut changed = initial.clone();
    changed.sources[0].upper += 1;
    apply(
        &mut state,
        NoticeEntry::MigrationStarted { snapshot: changed },
    );
    assert!(state.violation().is_some());
    assert_eq!(state.input_notices().migration.as_ref(), Some(&initial));
    let mut straddling = initial;
    straddling.sources[0].upper = 1;
    assert!(straddling.contains_for_test(&input.record));
}

#[test]
fn incomplete_evidence_cannot_import_and_unresolved_candidates_stay_reserved() {
    let first = evidence("p", "same", 0);
    let mut second = evidence("q", "same", 1_000);
    let mut state = LedgerState::default();
    apply(
        &mut state,
        NoticeEntry::MigrationStarted {
            snapshot: snapshot(&first),
        },
    );
    apply(
        &mut state,
        NoticeEntry::Materialized {
            evidence: Box::new(first.clone()),
        },
    );
    apply(
        &mut state,
        NoticeEntry::MigrationUnresolved {
            record: first.record.clone(),
            reason: "ambiguous legacy match".into(),
            candidates: vec![40],
        },
    );
    second.origin = None;
    apply(
        &mut state,
        NoticeEntry::Materialized {
            evidence: Box::new(second.clone()),
        },
    );
    assert!(state.violation().is_none());
    let mut incomplete = state.clone();
    apply(
        &mut incomplete,
        NoticeEntry::LegacyImported {
            input_key: second.unit_key.clone().unwrap(),
            msg_id: 50,
        },
    );
    assert!(incomplete.violation().is_some());
    second.origin = evidence("q", "same", 1_000).origin;
    apply(
        &mut state,
        NoticeEntry::Materialized {
            evidence: Box::new(second.clone()),
        },
    );
    assert!(state.violation().is_none());
    apply(
        &mut state,
        NoticeEntry::LegacyImported {
            input_key: second.unit_key.unwrap(),
            msg_id: 40,
        },
    );
    assert!(state.violation().is_some());
    assert_eq!(state.excluded_count_for_test(), 0);
}

#[test]
fn native_key_partial_evidence_cannot_bypass_conflicts_in_either_order() {
    let complete = evidence("p", "first", 0);
    let mut partial = evidence("p", "changed", 1_000);
    partial.prompt = None;
    partial.prompt_sha256 = None;
    let mut missing_digest = evidence("p", "first", 1_000);
    missing_digest.prompt_sha256 = None;
    for partial in [partial, missing_digest] {
        for partial_first in [false, true] {
            let mut state = NoticeState::default();
            if !partial_first {
                state
                    .apply_for_test(NoticeEntry::Materialized {
                        evidence: Box::new(complete.clone()),
                    })
                    .unwrap();
            }
            let before = state.clone();
            assert!(
                state
                    .apply_for_test(NoticeEntry::Materialized {
                        evidence: Box::new(partial.clone()),
                    })
                    .is_err(),
                "a native key must never enter storage without a canonical prompt digest"
            );
            assert_eq!(state, before);
            if partial_first {
                state
                    .apply_for_test(NoticeEntry::Materialized {
                        evidence: Box::new(complete.clone()),
                    })
                    .unwrap();
            }
            assert_eq!(state.evidence.len(), 1);
            assert_eq!(only_materialized(&state).as_ref(), Some(&complete));
            assert!(state.imported.is_empty());
            assert!(state.reserved_ids.is_empty());
        }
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
fn settled_ownership_rejects_changed_uuid_source_digest_and_boundary() {
    for change in ["uuid", "source", "digest", "boundary"] {
        let input = evidence("owned", "registered frame", 0);
        let mut state = LedgerState::starting_at_for_test(0);
        apply(
            &mut state,
            NoticeEntry::Materialized {
                evidence: Box::new(input.clone()),
            },
        );
        let mut entry = owned_settlement(&input);
        if let NoticeEntry::Settled { settlement, .. } = &mut entry {
            if let Settled::Owned {
                origin,
                native_key,
                prompt_sha256,
                ..
            } = &mut settlement.proof
            {
                match change {
                    "uuid" => *native_key = "another-row".into(),
                    "source" => origin.record.source.ino += 1,
                    "digest" => *prompt_sha256 = "0".repeat(64),
                    "boundary" => settlement.expired_after = Some(origin.binding_seq),
                    _ => unreachable!(),
                }
            }
        }
        apply(&mut state, entry);
        assert!(state.violation().is_some(), "{change}");
        assert!(state.input_notices().settled.is_empty());
        assert_eq!(state.excluded_count_for_test(), 0);
    }
}

#[test]
fn settled_ownership_never_overrides_prepared_or_uncertain_send() {
    for not_found in [false, true] {
        let input = evidence("owned", "registered frame", 0);
        let mut state = LedgerState::starting_at_for_test(0);
        apply(
            &mut state,
            NoticeEntry::Materialized {
                evidence: Box::new(input.clone()),
            },
        );
        state.apply_for_test(
            Utc::now(),
            LedgerEntry::Prepared {
                tool_card_members: Vec::new(),
                reply_to: None,
                serial: 0,
                unit_key: input.unit_key.clone().unwrap(),
                piece_index: 0,
                payload: input.payload.clone().unwrap(),
                anchor_id: 0,
                epoch: 1,
                nonce: None,
                local_retry: None,
                notice_origin: input.origin.clone(),
            },
        );
        assert!(!terminal(&state, &input));
        if not_found {
            state.apply_for_test(Utc::now(), LedgerEntry::NotFound { serial: 0 });
        } else {
            let mut posted = state.clone();
            posted.apply_for_test(
                Utc::now(),
                LedgerEntry::Posted {
                    serial: 0,
                    msg_id: 1,
                    tool_card_members: Vec::new(),
                    confirmation: None,
                    settled_coord: None,
                },
            );
            assert_eq!(posted.violation(), None);
            assert!(terminal(&posted, &input));
        }
        assert!(state.violation().is_none());
        apply(&mut state, owned_settlement(&input));
        assert!(state.violation().is_some());
        assert!(state.input_notices().settled.is_empty());
        assert!(state.piece(0).is_some());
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
        let notices = state.input_notices();
        let probe = (input.record.source.clone(), 1_000, 1_001);
        assert!(!notices.settled.contains_key(&probe));
        let retained = notices.evidence.values().next().unwrap();
        assert_eq!(
            notices.terminal_for_test(&state, &probe, retained),
            nonhuman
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

#[test]
fn unknown_complete_notice_entry_is_rejected_without_cutting_ledger_bytes() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("ledger.jsonl");
    std::fs::File::create(&path).unwrap();
    let input = evidence("old", "retained", 0);
    crate::services::tui_o::store::ledger::append_for_test(
        &path,
        Utc::now(),
        &LedgerEntry::InputNotice {
            entry: Box::new(NoticeEntry::Materialized {
                evidence: Box::new(input),
            }),
        },
    )
    .unwrap();
    let bytes = std::fs::read(&path).unwrap();
    let mut line: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    line["entry"]["entry"]["kind"] = "future_notice_variant".into();
    let mut unsupported = serde_json::to_vec(&line).unwrap();
    unsupported.push(b'\n');
    std::fs::write(&path, &unsupported).unwrap();
    assert!(crate::services::tui_o::store::ledger::recover_for_test(&path, 0).is_err());
    assert_eq!(std::fs::read(&path).unwrap(), unsupported);
}

#[test]
fn terminal_partial_evidence_stays_excluded_when_its_native_key_is_enriched() {
    let prompt = "<command-name>/clear</command-name>";
    let full = evidence("policy", prompt, 0);
    let mut partial = full.clone();
    partial.unit_key = None;
    partial.payload = None;
    partial.origin = None;
    let mut state = LedgerState::starting_at_for_test(0);
    apply(
        &mut state,
        NoticeEntry::Materialized {
            evidence: Box::new(partial.clone()),
        },
    );
    apply(
        &mut state,
        NoticeEntry::Settled {
            record: partial.record,
            settlement: Box::new(Settlement {
                proof: Settled::Policy {
                    prompt_sha256: partial.prompt_sha256.unwrap(),
                },
                expired_after: None,
            }),
        },
    );
    assert!(state.violation().is_none());
    apply(
        &mut state,
        NoticeEntry::Materialized {
            evidence: Box::new(full.clone()),
        },
    );
    assert!(state.violation().is_none());
    assert_eq!(
        state.excluded(full.unit_key.as_ref().unwrap()),
        Some("input_notice_source")
    );
    assert_eq!(state.input_notices().settled.len(), 1);
}

fn retention_settlement(input: &NoticeEvidence, expired_after: Option<u64>) -> NoticeEntry {
    NoticeEntry::Settled {
        record: input.record.clone(),
        settlement: Box::new(Settlement {
            proof: Settled::Retention,
            expired_after,
        }),
    }
}

#[test]
fn retention_closes_a_notice_by_record_whether_or_not_it_has_a_key_or_a_send() {
    let full = evidence("typed", "typed by hand", 0);
    let key = full.unit_key.clone().unwrap();
    let materialized = |evidence: &NoticeEvidence| NoticeEntry::Materialized {
        evidence: Box::new(evidence.clone()),
    };
    let notice = |entry: NoticeEntry| LedgerEntry::InputNotice {
        entry: Box::new(entry),
    };
    for (keyed, answered) in [(false, false), (true, false), (true, true)] {
        let case = format!("keyed={keyed} answered={answered}");
        let mut first = full.clone();
        let mut entries = Vec::new();
        if keyed {
            entries.push(LedgerEntry::Prepared {
                tool_card_members: Vec::new(),
                reply_to: None,
                serial: 0,
                unit_key: key.clone(),
                piece_index: 0,
                payload: full.payload.clone().unwrap(),
                anchor_id: 100,
                epoch: 1,
                nonce: None,
                local_retry: Some(LocalRetryMark::Budget),
                notice_origin: full.origin.clone(),
            });
            entries.extend(answered.then_some(LedgerEntry::NotFound { serial: 0 }));
        } else {
            (first.unit_key, first.payload, first.origin) = (None, None, None);
        }
        entries.insert(0, notice(materialized(&first)));
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ledger.jsonl");
        std::fs::File::create(&path).unwrap();
        let mut state = LedgerState::starting_at_for_test(100);
        let record = |state: &mut LedgerState, entry: LedgerEntry| {
            let at = Utc::now();
            crate::services::tui_o::store::ledger::append_for_test(&path, at, &entry).unwrap();
            state.apply_for_test(at, entry);
            assert_eq!(state.violation(), None, "{case}");
        };
        for entry in entries {
            record(&mut state, entry);
        }
        assert!(!terminal(&state, &full), "{case}");
        let closed = keyed.then_some("output_expired");
        for _ in 0..2 {
            record(&mut state, notice(retention_settlement(&full, None)));
            assert!(terminal(&state, &full), "{case}");
            assert_eq!(state.excluded(&key), closed, "{case}");
        }
        if keyed && !answered {
            record(&mut state, LedgerEntry::NotFound { serial: 0 });
        }
        record(&mut state, notice(materialized(&full)));
        assert_eq!(state.excluded(&key), Some("output_expired"), "{case}");
        let replayed = crate::services::tui_o::store::ledger::recover_for_test(&path, 100).unwrap();
        assert_eq!(replayed, state, "{case}");
    }
    let mut state = LedgerState::starting_at_for_test(0);
    apply(&mut state, materialized(&full));
    apply(&mut state, retention_settlement(&full, Some(3)));
    assert!(state.violation().is_some());
}

fn settled_state(input: &NoticeEvidence) -> (LedgerState, usize) {
    let mut state = LedgerState::starting_at_for_test(0);
    apply(
        &mut state,
        NoticeEntry::Materialized {
            evidence: Box::new(input.clone()),
        },
    );
    assert_eq!(
        only_materialized(state.input_notices()).as_ref(),
        Some(input)
    );
    let unsettled = state.notice_bytes_for_test();
    apply(&mut state, owned_settlement(input));
    assert!(state.violation().is_none());
    (state, unsettled)
}

#[test]
fn i8471_settled_notice_drops_its_record_and_still_judges_replays_by_digest() {
    let input = evidence("owned", "registered frame", 0);
    let (mut state, unsettled) = settled_state(&input);
    let settled = state.notice_bytes_for_test();
    assert_eq!(
        unsettled - settled,
        input.raw_record.len() + input.payload.as_ref().unwrap().len()
    );
    let kept = state.input_notices().evidence.values().next().unwrap();
    assert_eq!(kept.payload, None);
    apply(
        &mut state,
        NoticeEntry::Materialized {
            evidence: Box::new(input.clone()),
        },
    );
    apply(&mut state, owned_settlement(&input));
    assert_eq!(state.violation(), None);
    assert_eq!(state.notice_bytes_for_test(), settled);
    assert_eq!(state.input_notices().settled.len(), 1);

    for (changed, reason) in [
        (
            evidence("owned", "registered frams", 0),
            "input notice source record changed",
        ),
        (
            evidence("owned", "another frame", 500),
            "input notice UUID changed its content",
        ),
    ] {
        let (mut state, _) = settled_state(&input);
        apply(
            &mut state,
            NoticeEntry::Materialized {
                evidence: Box::new(changed),
            },
        );
        assert_eq!(state.violation(), Some(reason));
    }
}
