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
