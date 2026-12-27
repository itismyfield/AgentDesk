#[cfg(unix)]
use super::*;
#[cfg(unix)]
use crate::services::tui_o::shadow::UnitKind;
#[cfg(unix)]
use crate::services::tui_o::writer::pieces::UnitDeriver;
#[cfg(unix)]
use crate::services::tui_o::writer::test_support::{
    CHANNEL, Harness, body, captured, deliver_all, ledger_path,
};

#[cfg(unix)]
#[tokio::test]
async fn posted_tool_card_records_each_member_key() {
    let harness = Harness::new();
    harness.gate.acquired();
    let mut writer = harness.writer();
    let mut deriver =
        UnitDeriver::new(CHANNEL, ShadowProvider::Claude).with_tool_cards(ToolCardInputs {
            known: BTreeSet::new(),
            recorded_cards: BTreeSet::new(),
            switch: Arc::new(|| crate::services::tui_o::store::tool_card_switch::Level::Detail),
        });
    for id in ["first", "second"] {
        let record = captured(serde_json::json!({
            "type": "assistant", "uuid": id, "apiBlockIndex": 0,
            "message": {"id": id, "content": [{
                "type": "tool_use", "id": format!("call-{id}"), "name": "Read", "input": {}
            }]}
        }));
        deliver_all(&mut writer, &deriver.derive(&record)).await;
    }
    deliver_all(&mut writer, &deriver.derive(&body("answer", 5))).await;

    let ledger = std::fs::read_to_string(ledger_path(&harness)).unwrap();
    let entries: Vec<_> = ledger
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap()["entry"].clone())
        .collect();
    let card = entries
        .iter()
        .find(|entry| {
            entry["type"] == "prepared" && entry["unit_key"]["native_key"] == "second:0#card"
        })
        .unwrap();
    let receipt = entries
        .iter()
        .find(|entry| entry["type"] == "posted" && entry["serial"] == card["serial"])
        .unwrap();
    assert_eq!(
        receipt["tool_card_members"],
        serde_json::json!(["first:0", "second:0"])
    );
}

#[cfg(unix)]
#[tokio::test]
async fn minimal_open_and_restored_card_keep_members_hidden_when_level_changes() {
    use std::sync::Mutex;

    let level = Arc::new(Mutex::new(Level::Minimal));
    let inputs = || {
        let level = level.clone();
        ToolCardInputs {
            known: BTreeSet::new(),
            recorded_cards: BTreeSet::new(),
            switch: Arc::new(move || *level.lock().unwrap()),
        }
    };
    let key = |id: &str| UnitKey {
        channel_id: CHANNEL,
        provider: ShadowProvider::Claude,
        native_key: id.into(),
        kind: UnitKind::Tool,
    };
    let meta = |id: &str, parent: Option<&str>| ToolMeta {
        id: id.into(),
        label: if parent.is_some() { "Bash" } else { "REPL" }.into(),
        summary: None,
        repl_summary: None,
        skill: None,
        detail: None,
        claude_poll: false,
        described: false,
        repl_parent: parent.map(str::to_owned),
        minimal: false,
        repl_eval: None,
        repl_error: None,
        repl_calls: Vec::new(),
    };
    let harness = Harness::new();
    harness.gate.acquired();
    let mut writer = harness.writer();
    let mut run = ToolCardRun::new(inputs());
    deliver_all(&mut writer, &run.tool(key("root"), meta("root", None))).await;
    *level.lock().unwrap() = Level::Detail;
    deliver_all(
        &mut writer,
        &run.tool(key("inner"), meta("inner", Some("root"))),
    )
    .await;
    let pieces = run.close();
    let card = card_key(&key("inner"));
    writer.record(run.entries.pop().unwrap().into()).unwrap();
    deliver_all(&mut writer, &pieces).await;
    assert_eq!(harness.port.posts(), ["-# ▸ REPL  (Bash 1)  ?"]);
    drop(writer);

    *level.lock().unwrap() = Level::Off;
    let mut writer = harness.writer();
    let mut resumed = ToolCardRun::new(inputs());
    resumed.restore(writer.store().ledger());
    resumed.resolve("root", Some(true));
    resumed.resolve("inner", Some(true));
    let edit = resumed.edits.edit(&card);
    assert_eq!(
        edit.contents(),
        (
            "-# ▸ REPL  (Bash 1)  ✗".into(),
            "-# ▸ REPL  (Bash 1)  ?".into()
        )
    );
    assert!(writer.edit_card(&card, edit).await);
    assert!(
        matches!(resumed.tool(key("next"), meta("next", None)).as_slice(),
                     [Derived::Excluded { reason, .. }] if reason == TOOL_CALL_PANEL)
    );
}
