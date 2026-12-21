use super::ledger::input_notices::{
    MigrationHistory, MigrationSnapshot, NoticeEntry, RetainedNoticeEvidence,
};
use super::*;

impl RetainedNoticeEvidence {
    pub(crate) fn retained_prompt_bytes_for_test(&self) -> usize {
        0
    }
}

fn migration() -> LedgerEntry {
    LedgerEntry::InputNotice {
        entry: Box::new(NoticeEntry::MigrationStarted {
            snapshot: MigrationSnapshot {
                sources: Vec::new(),
                binding_checkpoint: 0,
                history: MigrationHistory::Fixed {
                    lower: 100,
                    upper: 100,
                },
            },
        }),
    }
}

#[test]
fn input_notice_floor_precedes_first_migration_fsync_and_a_failed_ledger_append() {
    for fail_append in [false, true] {
        let runtime = tempfile::tempdir().unwrap();
        let store = tests::enabled(runtime.path());
        let era = tests::sealed(&store, &[7]);
        let mut channel = store.open_channel(&era, 7).unwrap().unwrap();
        let ledger = runtime.path().join("o_store/7/ledger.jsonl");
        let fault = fail_append.then(|| {
            durable::fault::plant(
                &ledger,
                durable::fault::Step::Append(durable::fault::Keep::Nothing),
                io::ErrorKind::StorageFull,
                None,
            )
        });
        let result = channel.append_ledger(migration());
        assert_eq!(result.is_err(), fail_append);
        assert_eq!(
            std::fs::read(runtime.path().join("o_store/input_notice.floor")).unwrap(),
            b"1\n"
        );
        assert_eq!(
            channel.ledger().next_serial(),
            0,
            "migration is not a Prepared or POST"
        );
        drop((fault, channel));
        let reopened = store.open_channel(&era, 7).unwrap().unwrap();
        assert_eq!(
            reopened.ledger().input_notices().migration.is_some(),
            !fail_append
        );
        assert_eq!(reopened.ledger().anchor(), 100);
        assert!(reopened.ledger().unresolved().is_none());
    }
}

#[test]
fn input_notice_floor_failure_writes_no_entry_and_does_not_reach_prepared() {
    let runtime = tempfile::tempdir().unwrap();
    let store = tests::enabled(runtime.path());
    let era = tests::sealed(&store, &[7]);
    let mut channel = store.open_channel(&era, 7).unwrap().unwrap();
    let root = runtime.path().join("o_store");
    let failure = durable::fault::plant(
        &root,
        durable::fault::Step::Write,
        io::ErrorKind::StorageFull,
        None,
    );
    assert!(channel.append_ledger(migration()).is_err());
    assert_eq!(
        std::fs::metadata(root.join("7/ledger.jsonl"))
            .unwrap()
            .len(),
        0
    );
    assert!(!root.join("input_notice.floor").exists());
    assert!(channel.ledger().input_notices().migration.is_none());
    assert_eq!(channel.ledger().next_serial(), 0);
    drop((failure, channel));
    let mut reopened = store.open_channel(&era, 7).unwrap().unwrap();
    reopened.append_ledger(migration()).unwrap();
    assert!(reopened.ledger().input_notices().migration.is_some());
}

#[test]
fn input_notice_origin_survives_read_only_observer_for_legacy_and_current_prepared() {
    use crate::services::tui_o::shadow::{
        ShadowProvider, SourceId, SourceRange, UnitKey, UnitKind,
    };
    use crate::services::tui_o::writer::input_notices::NoticeOrigin;

    for with_origin in [false, true] {
        let runtime = tempfile::tempdir().unwrap();
        let store = tests::enabled(runtime.path());
        let era = tests::sealed(&store, &[7]);
        let mut channel = store.open_channel(&era, 7).unwrap().unwrap();
        let origin = with_origin.then(|| {
            Box::new(NoticeOrigin {
                record: SourceRange {
                    source: SourceId {
                        session_id: "native".into(),
                        path: runtime.path().join("transcript.jsonl"),
                        dev: 1,
                        ino: 2,
                    },
                    start: 10,
                    end: 90,
                },
                logical_session: "pane".into(),
                binding_seq: 3,
                execution_nonce: "original".into(),
            })
        });
        let key = UnitKey {
            channel_id: 7,
            provider: ShadowProvider::Claude,
            native_key: "native-user".into(),
            kind: if with_origin {
                UnitKind::InputNotice
            } else {
                UnitKind::Body
            },
        };
        channel
            .append_ledger(LedgerEntry::Prepared {
                tool_card_members: Vec::new(),
                reply_to: None,
                serial: 0,
                unit_key: key.clone(),
                piece_index: 0,
                payload: "retained content".into(),
                anchor_id: 100,
                epoch: 3,
                nonce: None,
                local_retry: None,
                notice_origin: origin.clone(),
            })
            .unwrap();
        channel
            .append_ledger(LedgerEntry::Posted {
                serial: 0,
                msg_id: 200,
                tool_card_members: Vec::new(),
                confirmation: None,
                settled_coord: None,
            })
            .unwrap();
        let expected = channel
            .ledger()
            .latest_piece(&key, 0)
            .map(|(serial, record)| (serial, record.clone()))
            .unwrap();
        drop(channel);
        let path = runtime.path().join("o_store/7/ledger.jsonl");
        let before = std::fs::read(&path).unwrap();
        let first: serde_json::Value =
            serde_json::from_slice(before.split(|byte| *byte == b'\n').next().unwrap()).unwrap();
        assert_eq!(first["entry"].get("notice_origin").is_some(), with_origin);
        let snapshot = delivery_evidence::local(
            runtime.path(),
            7,
            &[(key.clone(), 0)],
            tokio::time::Instant::now() + std::time::Duration::from_secs(10),
        )
        .unwrap();
        let actual = snapshot.latest_piece(&key, 0).unwrap();
        assert_eq!(actual.0, expected.0);
        assert_eq!(actual.1.notice_origin, origin);
        assert_eq!(actual.1.payload, "retained content");
        let mut compact = actual.1.clone();
        compact.release_posted_payload();
        assert_eq!(compact, expected.1);
        assert_eq!(std::fs::read(&path).unwrap(), before);
    }
}

/// Evidence of `row`, whose origin the writer has not bound yet.
fn unbound_evidence(row: serde_json::Value, start: u64) -> LedgerEntry {
    use crate::services::tui_o::shadow::{
        ShadowProvider, SourceId, SourceRange, UnitKey, UnitKind,
    };
    use sha2::{Digest, Sha256};
    let prompt = row["message"]["content"].as_str().unwrap().to_string();
    let raw_record = serde_json::to_vec(&row).unwrap();
    LedgerEntry::InputNotice {
        entry: Box::new(NoticeEntry::Materialized {
            evidence: Box::new(super::ledger::input_notices::NoticeEvidence {
                record: SourceRange {
                    source: SourceId {
                        session_id: "native".into(),
                        path: "/tmp/transcript.jsonl".into(),
                        dev: 1,
                        ino: 2,
                    },
                    start,
                    end: start + raw_record.len() as u64 + 1,
                },
                raw_record,
                prompt_sha256: Some(hex::encode(Sha256::digest(prompt.as_bytes()))),
                prompt: Some(prompt),
                unit_key: Some(UnitKey {
                    channel_id: 7,
                    provider: ShadowProvider::Claude,
                    native_key: row["uuid"].as_str().unwrap().into(),
                    kind: UnitKind::InputNotice,
                }),
                payload: None,
                origin: None,
            }),
        }),
    }
}

#[test]
fn scheduled_fire_evidence_floor_precedes_its_first_append() {
    let runtime = tempfile::tempdir().unwrap();
    let store = tests::enabled(runtime.path());
    let era = tests::sealed(&store, &[7]);
    let root = runtime.path().join("o_store");
    let floor = root.join("scheduled_input_notice.floor");
    let ledger = root.join("7/ledger.jsonl");
    let mut channel = store.open_channel(&era, 7).unwrap().unwrap();
    let typed = serde_json::json!({"type": "user", "uuid": "typed-row",
        "message": {"role": "user", "content": "typed by a person"}});
    channel.append_ledger(unbound_evidence(typed, 0)).unwrap();
    assert!(root.join("input_notice.floor").exists());
    assert!(
        !floor.exists(),
        "a typed input's evidence any notice reader replays"
    );

    let fire = serde_json::json!({"type": "user", "isMeta": true, "uuid": "fire-row",
        "scheduledTaskId": "abbf09df", "message": {"role": "user", "content": "scheduled run"}});
    let written = std::fs::read(&ledger).unwrap();
    let failure = durable::fault::plant(
        &root,
        durable::fault::Step::Write,
        io::ErrorKind::StorageFull,
        None,
    );
    assert!(
        channel
            .append_ledger(unbound_evidence(fire.clone(), 500))
            .is_err()
    );
    assert!(!floor.exists());
    assert_eq!(
        std::fs::read(&ledger).unwrap(),
        written,
        "no evidence without its floor"
    );
    drop((failure, channel));

    let mut reopened = store.open_channel(&era, 7).unwrap().unwrap();
    reopened.append_ledger(unbound_evidence(fire, 500)).unwrap();
    assert_eq!(std::fs::read(&floor).unwrap(), b"1\n");
    drop(reopened);
    let replayed = store.open_channel(&era, 7).unwrap().unwrap();
    assert_eq!(replayed.ledger().violation(), None);
    assert_eq!(replayed.ledger().input_notices().evidence.len(), 2);
}

#[test]
fn notice_replay_does_not_retain_duplicate_prompt() {
    use super::ledger::PieceOutcome;
    use super::ledger::input_notices::NoticeOrigin;

    let runtime = tempfile::tempdir().unwrap();
    let store = tests::enabled(runtime.path());
    let era = tests::sealed(&store, &[7]);
    let prompt = "입력 안내 \"replay\"\nsecond line\n".repeat(128);
    let prompt = prompt.trim_end();
    let row = serde_json::json!({"type": "user", "uuid": "replayed-input",
        "message": {"role": "user", "content": prompt}});
    let LedgerEntry::InputNotice { entry } = unbound_evidence(row, 0) else {
        unreachable!()
    };
    let NoticeEntry::Materialized { mut evidence } = *entry else {
        unreachable!()
    };
    let record = evidence.record.clone();
    let key = evidence.unit_key.clone().unwrap();
    let origin = Box::new(NoticeOrigin {
        record: record.clone(),
        logical_session: "pane".into(),
        binding_seq: 1,
        execution_nonce: "original".into(),
    });
    let payload = "first renderer's notice";
    evidence.payload = Some(payload.into());
    evidence.origin = Some(origin.clone());
    let mut rerendered = evidence.clone();
    rerendered.payload = Some("later renderer's notice".into());

    let mut channel = store.open_channel(&era, 7).unwrap().unwrap();
    for evidence in [evidence, rerendered] {
        channel
            .append_ledger(LedgerEntry::InputNotice {
                entry: Box::new(NoticeEntry::Materialized { evidence }),
            })
            .unwrap();
    }
    channel
        .append_ledger(LedgerEntry::Prepared {
            tool_card_members: Vec::new(),
            reply_to: None,
            serial: 0,
            unit_key: key.clone(),
            piece_index: 0,
            payload: payload.into(),
            anchor_id: 100,
            epoch: 3,
            nonce: None,
            local_retry: None,
            notice_origin: Some(origin.clone()),
        })
        .unwrap();
    channel
        .append_ledger(LedgerEntry::Posted {
            serial: 0,
            msg_id: 200,
            tool_card_members: Vec::new(),
            confirmation: None,
            settled_coord: None,
        })
        .unwrap();
    drop(channel);

    let path = runtime.path().join("o_store/7/ledger.jsonl");
    let written = std::fs::read(&path).unwrap();
    let replay = || {
        let channel = store.open_channel(&era, 7).unwrap().unwrap();
        let ledger = channel.ledger();
        assert_eq!(ledger.violation(), None);
        let state = ledger.input_notices();
        assert_eq!(state.evidence.len(), 1);
        let kept = &state.evidence[&(record.source.clone(), record.start, record.end)];
        let (serial, receipt) = ledger.latest_piece(&key, 0).unwrap();
        assert_eq!(receipt.notice_origin.as_ref(), Some(&origin));
        let prompt_bytes = kept.retained_prompt_bytes_for_test();
        eprintln!(
            "notice replay bytes: evidence_inline={} raw_record={} canonical_payload={} duplicate_prompt={prompt_bytes}",
            std::mem::size_of_val(kept),
            record.end - record.start - 1,
            kept.payload.as_ref().map_or(0, String::len),
        );
        (
            kept.prompt().unwrap(),
            kept.payload.clone(),
            serial,
            receipt.outcome.clone(),
            prompt_bytes,
        )
    };
    let first = replay();
    let reopened = replay();
    assert_eq!(first, reopened);
    assert_eq!(reopened.0.as_deref(), Some(prompt));
    assert_eq!(reopened.1.as_deref(), Some(payload));
    assert_eq!(
        (reopened.2, reopened.3),
        (0, Some(PieceOutcome::Posted(200)))
    );
    assert_eq!(std::fs::read(&path).unwrap(), written);
    assert_eq!(reopened.4, 0, "separately allocated prompt bytes");
}
