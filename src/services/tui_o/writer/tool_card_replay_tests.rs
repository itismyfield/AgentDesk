use super::*;
use crate::services::tui_o::store::ledger::{
    LocalRetryMark, PieceDisposition, prepared_payloads_for_test,
};

fn captured(value: serde_json::Value) -> CapturedRecord {
    let line = serde_json::to_vec(&value).unwrap();
    CapturedRecord {
        start: 0,
        end: line.len() as u64 + 1,
        line,
    }
}

fn tool(id: &str, name: &str) -> CapturedRecord {
    captured(serde_json::json!({
        "type": "assistant", "uuid": format!("u-{id}"), "apiBlockIndex": 0,
        "cwd": "/work", "message": {"id": id, "content": [{
            "type": "tool_use", "id": format!("tool-{id}"), "name": name,
            "input": {"command": "cargo check", "file_path": "/work/src/lib.rs"}
        }]}
    }))
}

fn result(id: &str) -> CapturedRecord {
    captured(serde_json::json!({
        "type": "user", "uuid": format!("result-{id}"), "message": {"content": [{
            "type": "tool_result", "tool_use_id": format!("tool-{id}"),
            "is_error": false, "content": "private tool output"
        }]}
    }))
}

fn body(id: &str) -> CapturedRecord {
    captured(serde_json::json!({
        "type": "assistant", "uuid": format!("u-{id}"), "apiBlockIndex": 0,
        "message": {"id": id, "content": [{"type": "text", "text": "answer"}]}
    }))
}

fn tool_key(id: &str) -> UnitKey {
    UnitKey {
        native_key: format!("{id}:0"),
        kind: UnitKind::Tool,
        ..unit("")
    }
}

fn card_key(id: &str) -> UnitKey {
    UnitKey {
        native_key: format!("{id}:0#card"),
        ..tool_key(id)
    }
}

fn deriver(writer: &mut Writer, enabled: Arc<AtomicBool>) -> UnitDeriver {
    let ledger = writer.store().ledger();
    UnitDeriver::new(CHANNEL, ShadowProvider::Claude).with_tool_cards(pieces::ToolCardInputs {
        known: ledger.non_card_tool_keys(),
        recorded_cards: ledger.card_tool_keys(),
        switch: Arc::new(move || enabled.load(Ordering::SeqCst)),
    })
}

async fn deliver_all(writer: &mut Writer, items: &[Derived]) {
    for item in items {
        assert_eq!(writer.deliver(item).await, Step::Done, "{item:?}");
    }
}

fn card(items: &[Derived]) -> PieceWork {
    let cards: Vec<_> = items
        .iter()
        .filter_map(|item| match item {
            Derived::Piece(piece) if piece.unit_key.native_key.ends_with("#card") => {
                Some(piece.clone())
            }
            _ => None,
        })
        .collect();
    assert_eq!(cards.len(), 1, "{items:?}");
    cards.into_iter().next().unwrap()
}

async fn recorded_card_survives_off_restart(global_off: bool) {
    let harness = Harness::new();
    harness.gate.acquired();
    let global = Arc::new(AtomicBool::new(true));
    let channel = Arc::new(AtomicBool::new(true));
    let mut writer = harness.writer();
    let mut before = deriver(&mut writer, channel.clone());
    let excluded = before.derive(&tool("m1", "Bash"));
    deliver_all(&mut writer, &excluded).await;
    assert_eq!(
        writer.store().ledger().excluded(&tool_key("m1")),
        Some(pieces::TOOL_CALL_CARD)
    );
    if global_off {
        global.store(false, Ordering::SeqCst);
    } else {
        channel.store(false, Ordering::SeqCst);
    }
    drop((writer, before));
    let mut writer = harness.writer();
    let ledger = writer.store().ledger();
    let (global, channel) = (global.clone(), channel.clone());
    let mut replay =
        UnitDeriver::new(CHANNEL, ShadowProvider::Claude).with_tool_cards(pieces::ToolCardInputs {
            known: ledger.non_card_tool_keys(),
            recorded_cards: ledger.card_tool_keys(),
            switch: Arc::new(move || {
                global.load(Ordering::SeqCst) && channel.load(Ordering::SeqCst)
            }),
        });
    for record in [tool("m1", "Bash"), result("m1")] {
        deliver_all(&mut writer, &replay.derive(&record)).await;
    }
    let closing = replay.derive(&body("m2"));
    assert_eq!(card(&closing).unit_key, card_key("m1"));
    deliver_all(&mut writer, &closing).await;
    let next = replay.derive(&tool("m3", "Read"));
    assert!(
        matches!(next.as_slice(), [Derived::Excluded { unit_key, reason }]
        if *unit_key == tool_key("m3") && reason == pieces::TOOL_CALL_PANEL)
    );
    deliver_all(&mut writer, &next).await;
    assert_eq!(harness.port.posts().len(), 2);
    assert_eq!(harness.port.posts()[1], "answer");
    let ledger = writer.store().ledger();
    assert_eq!(
        ledger.latest_piece(&card_key("m1"), 0).unwrap().1.outcome,
        Some(PieceOutcome::Posted(1000))
    );
    drop(writer);
    let mut writer = harness.writer();
    let mut replay = deriver(&mut writer, Arc::new(AtomicBool::new(false)));
    for record in [
        tool("m1", "Bash"),
        result("m1"),
        body("m2"),
        tool("m3", "Read"),
    ] {
        deliver_all(&mut writer, &replay.derive(&record)).await;
    }
    assert_eq!(
        harness.port.posts().len(),
        2,
        "second restart must not duplicate the card"
    );
}

#[tokio::test(start_paused = true)]
async fn a_durable_card_disposition_survives_channel_off_before_restart() {
    recorded_card_survives_off_restart(false).await;
}

#[tokio::test(start_paused = true)]
async fn claude_repl_card_hides_only_empty_successful_poll() {
    let harness = Harness::new();
    harness.gate.acquired();
    let enabled = Arc::new(AtomicBool::new(true));
    let code_tool = |id, name, input| {
        let record = tool(id, name);
        let mut value: serde_json::Value = serde_json::from_slice(&record.line).unwrap();
        value["replMode"] = true.into();
        value["message"]["content"][0]["input"] = input;
        captured(value)
    };
    let poll = |id| code_tool(id, "Poll", serde_json::json!({}));
    let mut failed: serde_json::Value = serde_json::from_slice(&result("failed").line).unwrap();
    failed["message"]["content"][0]["is_error"] = true.into();
    let records = [
        code_tool(
            "repl",
            "REPL",
            serde_json::json!({"description": "Inspect writer output", "code": "private code"}),
        ),
        result("repl"),
        code_tool(
            "secret",
            "REPL",
            serde_json::json!({"description": "api_key=REPL_CREDENTIAL_SENTINEL"}),
        ),
        result("secret"),
        poll("failed"),
        captured(failed),
        poll("pending"),
        poll("hidden"),
        result("hidden"),
        body("code-body"),
        poll("empty"),
        result("empty"),
        captured(serde_json::json!({
            "type": "user", "uuid": "prompt", "message": {"content": "continue"}
        })),
        tool("bash", "Bash"),
        result("bash"),
        tool("read", "Read"),
        result("read"),
        body("normal-body"),
    ];
    let mut writer = harness.writer();
    let mut before = deriver(&mut writer, enabled.clone());
    for record in &records {
        deliver_all(&mut writer, &before.derive(record)).await;
    }
    let expected = [
        "-# ▸ REPL  Inspect writer output  ✓\n-# ▸ REPL  ✓\n-# ▸ Poll  ✗\n-# ▸ Poll  ?",
        "answer",
        "-# ▸ Bash  cargo check  ✓\n-# ▸ Read  src/lib.rs  ✓",
        "answer",
    ];
    assert_eq!(harness.port.posts(), expected, "Discord card projection");
    let ledger = writer.store().ledger();
    assert!(matches!(
        ledger.disposition(&card_key("hidden"), 0),
        PieceDisposition::Settled
    ));
    assert!(ledger.latest_piece(&card_key("empty"), 0).is_none());
    for id in ["hidden", "empty"] {
        assert_eq!(ledger.excluded(&tool_key(id)), Some(pieces::TOOL_CALL_CARD));
    }

    // An old writer prepared a Poll-only card and reached Discord before recording Posted.
    let legacy = [poll("legacy"), result("legacy")];
    for record in &legacy {
        deliver_all(&mut writer, &before.derive(record)).await;
    }
    let ledger = writer.store().ledger();
    let (serial, anchor_id) = (ledger.next_serial(), ledger.anchor());
    let saved = "-# ▸ Poll  ✓";
    writer
        .store()
        .append_ledger(LedgerEntry::Prepared {
            reply_to: None,
            notice_origin: None,
            local_retry: Some(LocalRetryMark::Budget),
            serial,
            unit_key: card_key("legacy"),
            piece_index: 0,
            payload: saved.into(),
            anchor_id,
            epoch: 1,
        })
        .unwrap();
    let posted = harness.port.say(BOT, saved);
    drop((writer, before));

    for _ in 0..2 {
        let mut writer = harness.writer();
        let mut replay = deriver(&mut writer, enabled.clone());
        for record in records.iter().chain(&legacy).chain([&body("legacy-body")]) {
            deliver_all(&mut writer, &replay.derive(record)).await;
        }
        let ledger = writer.store().ledger();
        let prepared = ledger.piece(serial).unwrap();
        let payloads = prepared_payloads_for_test(&ledger_path(&harness));
        assert_eq!(payloads[&serial].as_bytes(), saved.as_bytes());
        assert_eq!(prepared.outcome, Some(PieceOutcome::Posted(posted.id)));
        assert_eq!(ledger.violation(), None);
    }
    assert_eq!(
        harness.port.posts(),
        [expected.as_slice(), &["answer"]].concat()
    );
    let history = harness.port.history.lock().unwrap();
    assert_eq!(history.iter().filter(|m| m.content == saved).count(), 1);
}
