use super::super::context_observation_tests as io;
use super::*;
use crate::services::tui_input::human_frame::history::notice_owner::context_observation;

#[test]
fn context_dependencies_stat_each_unique_path_once_per_work_selection() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("context.json");
    std::fs::write(&path, b"context").unwrap();
    for rows in [1, 64, 1024] {
        let mut observations = context_observation::Observations::default();
        io::take(&path);
        let first = context_dependencies(std::iter::repeat_n(&path, rows), &mut observations);
        assert_eq!(first.len(), 1);
        assert_eq!(io::take(&path).stats, 1);
        let second = context_dependencies(std::iter::repeat_n(&path, rows), &mut observations);
        assert_eq!(first, second);
        let weak = usize::from(first[0].1.as_ref().is_some_and(|stamp| stamp.ino == 0));
        assert_eq!(io::take(&path).stats, weak);
    }
}

#[cfg(unix)]
#[test]
fn unrelated_history_reuses_notice_scope_and_same_revision_migration_debt_stays_dormant() {
    use crate::services::tui_o::shadow::SourceRange;
    use crate::services::tui_o::store::ledger::{
        LedgerEntry,
        input_notices::{
            MigrationHistory, MigrationSnapshot, MigrationSource, NoticeEntry, NoticeEvidence,
        },
    };
    use crate::services::tui_o::writer::test_support::{Harness, Writer};
    use serde_json::json;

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

    let registry = v2::Registry::runtime().unwrap();
    let prepare = |number, owner| {
        let identity = json!({"primary":number,"queued_generation":1,
            "sources":[{"message_id":number,"queued_generation":1}]});
        let attempt = json!({"nonce":format!("attempt-{number}"),"provider":"claude",
            "target":{"host":"tmux","root":"/fixture","owner":owner,"execution_nonce":nonce},
            "source":{"kind":"pre_source","expected_session_id":source.session_id,"expected_transcript":source.path}});
        registry
            .prepare(
                "fixture",
                &json!({"identity":identity,"attempt":attempt,
            "original":{"author_id":7},"payload":{"frame":format!("frame-{number}")}}),
            )
            .unwrap();
    };
    prepare(1_u64, "elsewhere");
    let mut owners = Batch::prepare(writer.store());
    let original = owners.stamp.clone();
    let rows = owners.scopes[0].history_rows.unwrap();
    owners.scopes[0].retry_at = Some(Instant::now());
    owners.scopes[0].repeats = 2;
    prepare(2, "elsewhere");
    owners.refresh(writer.store(), None);
    assert_ne!(owners.stamp, original);
    assert_eq!(owners.scopes[0].history_rows, Some(rows));
    assert_eq!(owners.scopes[0].repeats, 2);
    assert!(owners.scopes[0].retry_rearmed && !owners.scopes[0].retry_due());

    owners.scopes[0].retry_at = Some(Instant::now());
    prepare(3, "elsewhere");
    owners.refresh(writer.store(), None);
    assert!(!owners.scopes[0].retry_rearmed);
    prepare(4, "owned");
    owners.refresh(writer.store(), None);
    assert_ne!(owners.scopes[0].history_rows, Some(rows));

    let mut cache = WorkCache::default();
    assert!(cache.select(writer.store(), &owners).contains(&id));

    let history_path = path().unwrap();
    let mut canonical = WorkCache::default();
    let channel_owners = Batch::default();
    canonical.use_channel(Poll::Ready(Some(1)));
    io::take(&history_path);
    assert!(
        canonical
            .select(writer.store(), &channel_owners)
            .contains(&id)
    );
    prepare(6, "elsewhere");
    assert!(canonical.waiting(writer.store(), &channel_owners));
    assert!(canonical.select(writer.store(), &channel_owners).is_empty());
    assert_eq!(io::take(&history_path).stats, 0);
    canonical.use_channel(Poll::Ready(Some(2)));
    assert!(
        canonical
            .select(writer.store(), &channel_owners)
            .contains(&id)
    );
    assert!(canonical.select(writer.store(), &channel_owners).is_empty());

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
    assert!(cache.select(writer.store(), &owners).contains(&id));
    cache.records.get_mut(&id).unwrap().retry = Some(Instant::now());
    prepare(5, "elsewhere");
    assert!(cache.waiting(writer.store(), &owners));
    assert!(cache.select(writer.store(), &owners).is_empty());
    owners.refresh(writer.store(), None);
    assert!(owners.scopes.is_empty());

    evidence.prompt = Some("plain".into());
    append(
        &mut writer,
        NoticeEntry::Materialized {
            evidence: Box::new(evidence),
        },
    );
    assert!(cache.select(writer.store(), &owners).contains(&id));
    assert!(cache.select(writer.store(), &owners).is_empty());
    drop((writer, fixture, root_guard));
}
