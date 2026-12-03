use super::*;
use crate::services::tui_o::shadow::UnitKind;
use crate::services::tui_o::writer::pieces::SummaryInputs;

fn summaries_on(verified: &mut Verified) {
    let channel = verified.writer.channel();
    let ledger = verified.writer.store().ledger();
    let inputs = SummaryInputs {
        turn_marks: ledger.summary_turn_marks(),
        disposed: ledger.disposed_unit_hashes(),
        context_window: None,
    };
    verified.collector.deriver =
        UnitDeriver::new(channel, ShadowProvider::Codex).with_turn_summary(inputs);
}

fn queued_summary(verified: &Verified) -> OwedWork {
    let summaries = verified
        .collector
        .log
        .work
        .iter()
        .filter(|work| {
            matches!(&work.derived, Derived::Piece(piece)
            if piece.unit_key.kind == UnitKind::Tool
                && piece.unit_key.native_key == "answer#turn_end")
        })
        .collect::<Vec<_>>();
    assert_eq!(summaries.len(), 1, "{:?}", verified.collector.log.work);
    summaries[0].clone()
}

fn grant(span: &CodexEpisodeSpan) -> Arc<CancelToken> {
    let token = Arc::new(CancelToken::from_persisted_turn_nonce(Some(
        span.episode.turn_nonce.clone(),
    )));
    issue_for_tests(span.execution.clone(), span.episode.clone(), &token).unwrap();
    token
}

fn assert_no_prepare_or_post(verified: &mut Verified) {
    assert!(verified.port.posts().is_empty());
    let ledger = verified.writer.store().ledger();
    assert_eq!(ledger.next_serial(), 0, "a held summary cannot prepare");
    assert!(ledger.unresolved().is_none());
    assert_eq!(ledger.violation(), None);
    assert!(!verified.writer.is_stopped());
    let summary = queued_summary(verified);
    assert!(matches!(summary.derived, Derived::Piece(_)));
}

#[tokio::test(start_paused = true)]
async fn a_codex_summary_with_a_permit_but_no_closed_origin_cannot_bypass_the_hold() {
    let mut verified = Verified::new(585_714, true);
    summaries_on(&mut verified);
    let start = len(&verified.a);
    append(
        &verified.a.path,
        &[
            event("task_started", "n1"),
            body("answer", "answer"),
            event("task_complete", "n1"),
        ],
    );
    let span = episode_span(585_714, &verified.a, 1, (start, len(&verified.a)));
    let _token = grant(&span);
    verified.read();
    assert!(queued_summary(&verified).origin.is_none());
    for _ in 0..2 {
        verified.deliver().await;
        assert_no_prepare_or_post(&mut verified);
        assert!(queued_summary(&verified).origin.is_none());
    }
    verified.writer.store().persist_codex_span(span).unwrap();
    verified.deliver().await;
    assert_eq!(verified.port.posts(), ["answer", "-# ✅ 완료"]);
    assert!(verified.collector.log.work.is_empty());
}
