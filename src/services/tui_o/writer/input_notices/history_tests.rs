use super::{Projection, ShadowProvider, origin, project, record};

#[test]
fn discord_uploads_never_post_as_direct_input() {
    use crate::services::tui_input::human_frame::plain_inject;
    let _runtime = crate::config::TestRuntimeRootGuard::new();
    let body = "[File uploaded] a.txt → /tmp/a.txt (3 bytes)\n\n확인해줘";
    for tag in ["d34f3605", ""] {
        let prompt = plain_inject("discord", "8", "bob", tag, body);
        let pasted =
            format!("<pasted_content id=\"a733\">\n{prompt}\n</pasted_content id=\"a733\">");
        for text in [prompt, pasted] {
            let row = record("relay-native", &text);
            let notice = project(&mut Projection::for_tests(), &row).unwrap();
            assert!(notice.is_none(), "{text}");
            assert!(!super::needs_origin(&row));
        }
    }
}

#[test]
fn an_unrecorded_tagged_header_in_typed_input_keeps_its_notice() {
    let _runtime = crate::config::TestRuntimeRootGuard::new();
    for typed in [
        "typed in the terminal",
        "[User: bob (ID: 8) · beef] hi",
        "이 형식을 검토해줘: [User: bob (ID: 8) · deadbeef] hi",
    ] {
        let row = record("typed-native", typed);
        assert!(
            project(&mut Projection::for_tests(), &row)
                .unwrap()
                .is_some(),
            "{typed}"
        );
    }
}

#[test]
fn a_quoted_idle_header_after_another_header_keeps_the_notice() {
    use crate::services::tui_prompt_dedupe::{PromptObservation, observe_codex_prompt_in_turn_at};
    let _runtime = crate::config::TestRuntimeRootGuard::new();
    let quote = "이 형식 봐줘: [User: bob (ID: 5)] hi";
    let v1 =
        format!("[User: ann (ID: 7) · 📱 v1 mode=inject source=discord:7:9 · abcdef12]\n{quote}");
    let pasted = |outer: &str| {
        format!("{outer}<pasted_content id=\"a733\">\n{v1}\n</pasted_content id=\"a733\">{outer}")
    };
    let tagged = format!("quote: [User: ann (ID: 7) · deadbeef] {quote}");
    let nested = "[User: a [b (ID: 5)] hi".to_string();
    for typed in [v1.clone(), pasted(""), pasted("\n\n"), tagged, nested] {
        let row = record("typed-native", &typed);
        let mut projection = Projection::for_tests();
        let source = &origin(&row).record.source;
        let projected =
            projection.project_record(7332, ShadowProvider::Claude, source, &row, Ok(origin(&row)));
        assert!(projected.unwrap().is_some(), "{typed}");
        assert_eq!(projection.take_evidence().len(), 1, "{typed}");
    }
    let seen =
        observe_codex_prompt_in_turn_at("quoting-pane", &v1, None, Some("t1"), chrono::Utc::now());
    assert_eq!(seen, PromptObservation::PublishedSshDirect);
}

#[test]
fn migration_floor_preserves_timestamp_precedence_and_binding_fallback() {
    use super::super::evidence::before_migration_floor;
    use crate::services::tui_o::store::ledger::input_notices::{
        MigrationHistory, MigrationSnapshot, NoticeState,
    };

    let origin = origin(&record("migration-floor", "plain"));
    let state = NoticeState {
        migration: Some(MigrationSnapshot {
            sources: Vec::new(),
            binding_checkpoint: origin.binding_seq,
            history: MigrationHistory::Fixed {
                lower: 100,
                upper: 100,
            },
        }),
        frozen_at: Some("2026-01-02T00:00:00Z".parse().unwrap()),
        ..Default::default()
    };
    for (raw, floored) in [
        (
            r#"{"timestamp":"2026-01-02T09:00:00+09:00","nested":{"timestamp":"1900-01-01T00:00:00Z"}}"#,
            false,
        ),
        (r#"{"timestamp":"2026-01-02T08:59:59+09:00"}"#, true),
        (
            r#"{"timestamp":null,"timestamp":"2026-01-03T00:00:00\u005a"}"#,
            false,
        ),
        (
            r#"{"timestamp":"2026-01-03T00:00:00Z","timestamp":{"value":3}}"#,
            true,
        ),
        (
            r#"{"timestamp":"2026-01-03T00:00:00Z","irrelevant":"\ud800"}"#,
            true,
        ),
    ] {
        assert_eq!(
            before_migration_floor(&state, &origin.record, raw.as_bytes(), Some(&origin)),
            floored,
            "{raw}"
        );
    }
}

#[cfg(unix)]
#[tokio::test]
async fn empty_migration_cohort_still_floors_unfrozen_sources() {
    use crate::services::tui_o::store::ledger::LedgerEntry;
    use crate::services::tui_o::store::ledger::input_notices::{
        MigrationHistory, MigrationSnapshot, NoticeEntry,
    };
    use crate::services::tui_o::writer::test_support::Harness;
    use std::sync::atomic::Ordering;

    let runtime = crate::config::TestRuntimeRootGuard::new();
    let fixture = Harness::new();
    let mut writer = fixture.writer();
    let wrap = |entry| LedgerEntry::InputNotice {
        entry: Box::new(entry),
    };
    let (lower, upper) = (100, 101);
    writer
        .record_for_test(wrap(NoticeEntry::MigrationStarted {
            snapshot: MigrationSnapshot {
                sources: Vec::new(),
                binding_checkpoint: 10,
                history: MigrationHistory::Fixed { lower, upper },
            },
        }))
        .unwrap();
    let frozen = writer.store().ledger().input_notices().frozen_at.unwrap();
    let before = frozen - chrono::TimeDelta::seconds(1);
    let mut projection = Projection::for_tests();
    let mut admitted = Vec::new();
    let mut start = 10;
    for (id, at, binding_seq) in [
        ("before-freeze", Some(before), 11),
        ("at-freeze", Some(frozen), 10),
        ("old-binding", None, 10),
        ("new-binding", None, 11),
    ] {
        let mut row = record(id, id);
        if let Some(at) = at {
            let mut raw: serde_json::Value = serde_json::from_slice(&row.line).unwrap();
            raw["timestamp"] = at.to_rfc3339().into();
            row.line = serde_json::to_vec(&raw).unwrap();
        }
        row.start = start;
        row.end = start + row.line.len() as u64 + 1;
        start = row.end;
        let mut origin = origin(&row);
        origin.binding_seq = binding_seq;
        let source = origin.record.source.clone();
        let piece = projection
            .project_record(
                fixture.channel_id,
                ShadowProvider::Claude,
                &source,
                &row,
                Ok(origin),
            )
            .unwrap()
            .unwrap();
        admitted.push(piece.unit_key);
        let evidence = Box::new(projection.take_evidence().pop().unwrap());
        writer
            .record_for_test(wrap(NoticeEntry::Materialized { evidence }))
            .unwrap();
    }
    let ready = writer.reconcile_notice_migration(&admitted).unwrap();
    assert_eq!(ready, [admitted[1].clone(), admitted[3].clone()]);
    assert_eq!(fixture.port.history_reads.load(Ordering::SeqCst), 0);
    drop(runtime);
}

#[cfg(unix)]
#[tokio::test(start_paused = true)]
async fn same_revision_migration_debt_stays_dormant_until_its_evidence_changes() {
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

    let mut cache = super::super::admission::WorkCache::default();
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
    cache.retry(&id);
    tokio::time::advance(std::time::Duration::from_secs(60)).await;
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
