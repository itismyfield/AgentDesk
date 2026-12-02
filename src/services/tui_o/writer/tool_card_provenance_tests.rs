use super::super::super::test_support::{append, body, episode_span, len};
use super::*;
use crate::services::tui_o::shadow::{CaptureOutcome, CaptureSource, UnitKind};
use crate::services::tui_o::writer::pieces::ToolCardInputs;
use crate::services::tui_o::writer::rotation::Owe;
use std::sync::atomic::AtomicBool;

fn cards_on(verified: &mut Verified) -> Arc<AtomicBool> {
    let enabled = Arc::new(AtomicBool::new(true));
    let switch = enabled.clone();
    let channel = verified.writer.channel();
    let ledger = verified.writer.store().ledger();
    verified.collector.deriver =
        UnitDeriver::new(channel, ShadowProvider::Codex).with_tool_cards(ToolCardInputs {
            known: ledger.non_card_tool_keys(),
            recorded_cards: ledger.card_tool_keys(),
            switch: Arc::new(move || switch.load(Ordering::SeqCst)),
        });
    enabled
}

fn tool(id: &str) -> String {
    let value = serde_json::json!({"type":"response_item", "payload": {
        "type":"function_call", "id":id, "call_id":format!("call-{id}"),
        "name":"exec_command", "arguments":"{\"cmd\":\"cargo check\"}"
    }});
    format!("{value}\n")
}

fn capture(verified: &mut Verified, source: &SourceId) {
    let store = verified.writer.store();
    if store.cursor(source).is_none() {
        store.attach_source(source).unwrap();
    }
    let cursor = store.cursor(source).unwrap().clone();
    let mut capture = crate::services::tui_o::shadow::capture::SourceCapture::reopen(
        source.clone(),
        cursor.captured_through,
        &cursor.prefix_hash,
    )
    .unwrap();
    let CaptureOutcome::Batch(batch) = capture.poll(1 << 20) else {
        panic!("capture failed")
    };
    store.append_spool(&batch, &capture.prefix_hash()).unwrap();
    for record in batch.records {
        let derived = verified.collector.deriver.derive(&record);
        verified.collector.log.owe(source, &record, derived);
    }
}

fn queued_card(verified: &Verified) -> &OwedWork {
    let cards = verified.collector.log.work.iter().filter(|work| {
        matches!(&work.derived, Derived::Piece(piece)
            if piece.unit_key.kind == UnitKind::Tool && piece.unit_key.native_key.ends_with("#card"))
    }).collect::<Vec<_>>();
    assert_eq!(cards.len(), 1, "{:?}", verified.collector.log.work);
    cards[0]
}

fn grant(span: &CodexEpisodeSpan) -> Arc<CancelToken> {
    let token = Arc::new(CancelToken::from_persisted_turn_nonce(Some(
        span.episode.turn_nonce.clone(),
    )));
    issue_for_tests(span.execution.clone(), span.episode.clone(), &token).unwrap();
    token
}

fn assert_held(verified: &mut Verified) {
    assert!(
        verified.port.posts().is_empty(),
        "a foreign origin authorized a card"
    );
    assert_eq!(verified.writer.store().ledger().next_serial(), 0);
    assert!(!verified.writer.is_stopped());
    assert!(queued_card(verified).origin.is_none());
}

#[tokio::test(start_paused = true)]
async fn a_card_with_members_from_distinct_source_episodes_stays_owed() {
    let mut verified = Verified::new(584_652, true);
    cards_on(&mut verified);
    let a = verified.a.clone();
    let start = len(&a);
    append(&a.path, &[tool("first")]);
    capture(&mut verified, &a);
    let first = episode_span(584_652, &a, 1, (start, len(&a)));
    let b = transcript(
        &a.path,
        "b.jsonl",
        "s2",
        &[tool("last"), body("answer", "answer")],
    );
    capture(&mut verified, &b);
    let mut second = episode_span(584_652, &b, 2, (0, len(&b)));
    second.execution.proof_seq += 1;
    second.execution.execution_nonce = "second-execution".into();
    for span in [&first, &second] {
        verified
            .writer
            .store()
            .persist_codex_span(span.clone())
            .unwrap();
    }
    let (_first, _second) = (grant(&first), grant(&second));
    for _ in 0..2 {
        verified.deliver().await;
        assert_held(&mut verified);
    }
}

#[path = "replay_metadata_tests.rs"]
mod replay_metadata;
