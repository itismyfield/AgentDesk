use super::*;
use crate::services::tui_o::shadow::UnitKind;
use crate::services::tui_o::writer::deliver::Step;
use crate::services::tui_o::writer::pieces::SummaryInputs;
use crate::services::tui_prompt_dedupe::codex_verified::provenance::admission;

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
async fn a_codex_summary_cannot_borrow_another_episodes_permit() {
    let mut verified = Verified::new(585_713, true);
    summaries_on(&mut verified);
    let (span, token) = turn(
        verified.writer.store(),
        &verified.a.clone(),
        1,
        &["answer"],
        false,
    );
    assert!(token.is_none());
    let mut foreign = span.clone();
    foreign.episode.user_message_id = 2;
    foreign.episode.turn_nonce = "turn-2".into();
    foreign.episode.native_turn_id = "n2".into();
    let _token = grant(&foreign);
    verified.read();
    crate::services::tui_o::writer::owed::reevaluate(
        verified.writer.store(),
        &mut verified.collector.log.work,
    )
    .unwrap();
    let summary = queued_summary(&verified);
    let origin = summary.origin.as_ref().unwrap();
    assert_eq!(origin.span, span);
    assert_eq!(
        admission::lookup(origin).err(),
        Some("episode_permit_unavailable")
    );
    let mut foreign_origin = origin.clone();
    foreign_origin.span = foreign;
    let foreign_record = admission::lookup(&foreign_origin).unwrap();
    assert_eq!(
        verified
            .writer
            .deliver_admitted(&summary.derived, Some((&foreign_record, origin)))
            .await,
        Step::Withheld
    );
    assert_no_prepare_or_post(&mut verified);
    for _ in 0..2 {
        verified.deliver().await;
        assert_no_prepare_or_post(&mut verified);
        assert_eq!(queued_summary(&verified).origin.unwrap().span, span);
    }
}
