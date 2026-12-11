use super::*;
use crate::services::tui_o::shadow::UnitKind;
use crate::services::tui_o::writer::pieces::UnitDeriver;
use crate::services::tui_o::writer::test_support::{
    CHANNEL, Harness, body, captured, deliver_all, ledger_path,
};

#[test]
fn hidden_summaries_group_by_label_and_status() {
    for status in ['✓', '·'] {
        let rows = ["first", "second"].map(|summary| Row {
            key: UnitKey {
                channel_id: 7,
                provider: ShadowProvider::Claude,
                native_key: summary.into(),
                kind: UnitKind::Tool,
            },
            meta: ToolMeta {
                id: summary.into(),
                label: "Bash".into(),
                summary: Some(summary.into()),
                repl_summary: None,
                skill: None,
                detail: None,
                claude_poll: false,
            },
            status,
        });
        let visible = render(rows.iter(), Layout::Full);
        assert_eq!(visible.lines().count(), 2, "{visible}");
        assert!(!visible.contains('×'), "{visible}");
        assert!(visible.contains("first") && visible.contains("second"));
        let hidden = render(rows.iter(), Layout::Labels);
        assert_eq!(hidden, format!("-# ▸ Bash ×2  {status}"));
    }
}

#[tokio::test]
async fn posted_tool_card_records_each_member_key() {
    let harness = Harness::new();
    harness.gate.acquired();
    let mut writer = harness.writer();
    let mut deriver =
        UnitDeriver::new(CHANNEL, ShadowProvider::Claude).with_tool_cards(ToolCardInputs {
            known: BTreeSet::new(),
            recorded_cards: BTreeSet::new(),
            switch: Arc::new(|| true),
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
