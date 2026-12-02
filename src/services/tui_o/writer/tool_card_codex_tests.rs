use super::super::super::test_support::{append, body, episode_span, event, len};
use super::*;
use crate::services::tui_o::writer::deliver::Step;
use crate::services::tui_prompt_dedupe::codex_verified::provenance::admission;

use crate::services::tui_o::writer::pieces::ToolCardInputs;

fn cards_on(verified: &mut Verified) {
    let channel = verified.writer.store().init().channel;
    let ledger = verified.writer.store().ledger();
    verified.collector.deriver =
        UnitDeriver::new(channel, ShadowProvider::Codex).with_tool_cards(ToolCardInputs {
            known: ledger.non_card_tool_keys(),
            recorded_cards: ledger.card_tool_keys(),
            switch: Arc::new(|| true),
        });
}

fn append_tool_turn(verified: &mut Verified, closes_on_body: bool) -> CodexEpisodeSpan {
    let start = len(&verified.a);
    let call = serde_json::json!({"type":"response_item", "payload": {
        "type":"function_call", "id":"native-tool", "call_id":"native-call",
        "name":"functions.exec_command", "arguments":"{\"cmd\":\"cargo check\"}"
    }});
    let result = serde_json::json!({"type":"response_item", "payload": {
        "type":"function_call_output", "call_id":"native-call",
        "output":"PRIVATE_CODEX_RESULT", "is_error":false
    }});
    let mut lines = vec![
        event("task_started", "n1"),
        format!("{call}\n"),
        format!("{result}\n"),
    ];
    if closes_on_body {
        lines.push(body("answer-id", "answer"));
    }
    lines.push(event("task_complete", "n1"));
    append(&verified.a.path, &lines);
    episode_span(
        verified.writer.store().init().channel,
        &verified.a,
        1,
        (start, len(&verified.a)),
    )
}

fn permit(span: &CodexEpisodeSpan) -> Arc<CancelToken> {
    let token = Arc::new(CancelToken::from_persisted_turn_nonce(Some(
        span.episode.turn_nonce.clone(),
    )));
    issue_for_tests(span.execution.clone(), span.episode.clone(), &token).unwrap();
    token
}

fn queued_card(verified: &Verified) -> OwedWork {
    let cards: Vec<_> = verified
        .collector
        .log
        .work
        .iter()
        .filter(|work| {
            matches!(&work.derived,
            Derived::Piece(piece) if piece.unit_key.native_key == "native-tool#card")
        })
        .collect();
    assert_eq!(cards.len(), 1, "{:?}", verified.collector.log.work);
    cards[0].clone()
}

fn assert_no_card_send(verified: &mut Verified) {
    assert!(verified.port.posts().is_empty());
    let ledger = verified.writer.store().ledger();
    assert_eq!(ledger.next_serial(), 0, "held card must not prepare");
    assert!(ledger.unresolved().is_none());
    assert_eq!(ledger.violation(), None);
    assert!(!verified.writer.is_stopped());
    let queued = queued_card(verified);
    assert!(matches!(queued.derived, Derived::Piece(_)));
}

#[tokio::test(start_paused = true)]
async fn codex_card_cannot_use_another_episodes_permit_or_bypass_exact_admission() {
    let mut verified = Verified::new(584_634, true);
    cards_on(&mut verified);
    let span = append_tool_turn(&mut verified, true);
    verified
        .writer
        .store()
        .persist_codex_span(span.clone())
        .unwrap();
    let mut foreign = span.clone();
    foreign.episode.user_message_id = 2;
    foreign.episode.turn_nonce = "turn-2".into();
    foreign.episode.native_turn_id = "n2".into();
    let _token = permit(&foreign);
    verified.read();
    crate::services::tui_o::writer::owed::reevaluate(
        verified.writer.store(),
        &mut verified.collector.log.work,
    )
    .unwrap();
    let queued = queued_card(&verified);
    let origin = queued.origin.as_ref().unwrap();
    assert_eq!(
        admission::lookup(origin).err(),
        Some("episode_permit_unavailable")
    );
    let mut foreign_origin = origin.clone();
    foreign_origin.span = foreign;
    let wrong_record = admission::lookup(&foreign_origin).unwrap();
    assert_eq!(
        verified
            .writer
            .deliver_admitted(&queued.derived, Some((&wrong_record, origin)),)
            .await,
        Step::Withheld
    );
    for _ in 0..2 {
        verified.deliver().await;
        assert_no_card_send(&mut verified);
        assert_eq!(queued_card(&verified).origin.unwrap().span, span);
    }
}
