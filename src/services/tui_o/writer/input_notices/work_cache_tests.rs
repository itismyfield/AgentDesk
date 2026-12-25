use super::*;

#[cfg(unix)]
#[test]
fn same_revision_migration_debt_stays_dormant_until_its_evidence_changes() {
    use crate::services::tui_o::shadow::{SourceId, SourceRange};
    use crate::services::tui_o::store::ledger::{
        LedgerEntry,
        input_notices::{
            MigrationHistory, MigrationSnapshot, MigrationSource, NoticeEntry, NoticeEvidence,
            NoticeOrigin,
        },
    };
    use crate::services::tui_o::writer::test_support::{Harness, Writer};

    let root_guard = crate::config::TestRuntimeRootGuard::new();
    let fixture = Harness::new();
    let mut writer = fixture.writer();
    let raw_record =
        br#"{"type":"user","uuid":"native-row","message":{"role":"user","content":"plain"}}"#
            .to_vec();
    let source = SourceId {
        session_id: "native".into(),
        path: fixture._runtime.path().join("parked.jsonl"),
        dev: 41,
        ino: 42,
    };
    let record = SourceRange {
        source: source.clone(),
        start: 0,
        end: raw_record.len() as u64 + 1,
    };
    let id = (source.clone(), record.start, record.end);
    let nonce = "73320000000000000000000000001011";
    let mut evidence = NoticeEvidence {
        record: record.clone(),
        raw_record,
        prompt: None,
        prompt_sha256: None,
        unit_key: None,
        payload: None,
        origin: Some(Box::new(NoticeOrigin {
            record: record.clone(),
            logical_session: "owned".into(),
            execution_nonce: nonce.into(),
            binding_seq: 1,
        })),
    };
    let append = |writer: &mut Writer, entry| {
        writer
            .record_for_test(LedgerEntry::InputNotice {
                entry: Box::new(entry),
            })
            .unwrap()
    };
    append(
        &mut writer,
        NoticeEntry::Materialized {
            evidence: Box::new(evidence.clone()),
        },
    );

    let mut cache = WorkCache::default();
    assert!(cache.select(writer.store()).contains(&id));
    append(
        &mut writer,
        NoticeEntry::MigrationStarted {
            snapshot: MigrationSnapshot {
                sources: vec![MigrationSource {
                    source: source.clone(),
                    lower: 0,
                    upper: record.end,
                    prefix_hash: "0".repeat(64),
                }],
                binding_checkpoint: 1,
                history: MigrationHistory::Fixed {
                    lower: 100,
                    upper: 100,
                },
            },
        },
    );
    append(
        &mut writer,
        NoticeEntry::MigrationUnresolved {
            record,
            reason: "ambiguous legacy receipt".into(),
            candidates: Vec::new(),
        },
    );
    assert!(cache.select(writer.store()).contains(&id));
    cache.records.get_mut(&id).unwrap().retry = Some(Instant::now());
    assert!(cache.waiting(writer.store()));
    assert!(cache.select(writer.store()).is_empty());

    evidence.prompt = Some("plain".into());
    append(
        &mut writer,
        NoticeEntry::Materialized {
            evidence: Box::new(evidence),
        },
    );
    assert!(cache.select(writer.store()).contains(&id));
    assert!(cache.select(writer.store()).is_empty());
    drop((writer, fixture, root_guard));
}
