use super::*;
use crate::services::tui_o::shadow::UnitKind;
#[cfg(unix)]
use crate::services::tui_o::writer::pieces::UnitDeriver;
#[cfg(unix)]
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
                repl_parent: None,
            },
            status,
        });
        let visible = render(rows.iter().map(Line::from), Layout::Full);
        assert_eq!(visible.lines().count(), 2, "{visible}");
        assert!(!visible.contains('×'), "{visible}");
        assert!(visible.contains("first") && visible.contains("second"));
        let hidden = render(rows.iter().map(Line::from), Layout::Labels);
        assert_eq!(hidden, format!("-# ▸ Bash ×2  {status}"));
    }
}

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

#[test]
fn long_cards_shed_detail_first_without_moving_card_keys() {
    let rows = |extras: bool| {
        let rows: Vec<_> = (0..14)
            .map(|n| {
                let skill = n == 13 && extras;
                let summary = format!("src/{n:02}{}", ".abcdefgh".repeat(12));
                Row {
                    key: UnitKey {
                        channel_id: 7,
                        provider: ShadowProvider::Claude,
                        native_key: format!("x-{n}"),
                        kind: UnitKind::Tool,
                    },
                    meta: ToolMeta {
                        id: format!("x-{n}"),
                        label: if n == 13 { "Skill" } else { "Read" }.into(),
                        detail: (extras && n < 13)
                            .then(|| format!("{summary} · 20줄부터 최대 80줄")),
                        summary: (n < 13).then_some(summary),
                        repl_summary: None,
                        skill: skill.then(|| "review-pr".into()),
                        claude_poll: false,
                        repl_parent: None,
                    },
                    status: '✓',
                }
            })
            .collect();
        rows
    };
    let (rich, plain) = (rows(true), rows(false));
    assert_eq!(
        render(rich.iter().map(Line::from), Layout::Boundary),
        render(plain.iter().map(Line::from), Layout::Boundary)
    );
    let out = payload(&rich, false);
    assert!(units(&out) <= MAX_UNITS, "{out}");
    assert!(!out.contains("줄부터"), "{out}");
    assert!(out.ends_with("-# ▸ Skill review-pr  ✓"), "{out}");
    assert_eq!(out.matches("abcdefgh  ✓").count(), 13, "{out}");
}

#[cfg(unix)]
#[test]
fn repl_cards_fold_only_successful_calls_proven_to_belong_to_their_one_repl() {
    let call = |id: &str, name: &str, inner: bool| {
        let input = match name {
            "REPL" => serde_json::json!({"description": format!("run {id}")}),
            _ => serde_json::json!({}),
        };
        captured(serde_json::json!({
            "type": "assistant", "uuid": id, "apiBlockIndex": 0, "isVirtual": inner,
            "message": {"id": id, "content": [{
                "type": "tool_use", "id": id, "name": name, "input": input
            }]}
        }))
    };
    let done = |id: &str, failed: bool| {
        captured(serde_json::json!({
            "type": "user", "uuid": format!("result-{id}"), "message": {"content": [{
                "type": "tool_result", "tool_use_id": id, "is_error": failed, "content": "out"
            }]}
        }))
    };
    let owned = |snapshot: bool, calls: &[(&str, u64, &str)]| {
        let records: Vec<_> = calls
            .iter()
            .map(|(id, index, name)| {
                serde_json::json!({"tool_use_id": id, "inner_call_index": index, "tool_name": name})
            })
            .collect();
        captured(serde_json::json!({
            "type": "data-flow-records", "snapshot": snapshot, "records": records
        }))
    };
    let a_calls = [("A", 0, "Bash"), ("A", 1, "Bash"), ("A", 2, "Write")];
    let run = |steps: &str| {
        let mut deriver =
            UnitDeriver::new(CHANNEL, ShadowProvider::Claude).with_tool_cards(ToolCardInputs {
                known: BTreeSet::new(),
                recorded_cards: BTreeSet::new(),
                switch: Arc::new(|| true),
            });
        let mut cards = Vec::new();
        for (at, step) in steps.split(' ').chain(["body"]).enumerate() {
            let id = format!("{at}");
            let (kind, name) = step.split_once(':').unwrap_or((step, ""));
            let records = match kind {
                "body" => vec![body(&id, 5)],
                "a" | "snapshot" => vec![owned(kind == "snapshot", &a_calls)],
                "b" => vec![owned(false, &[("B", 0, "Bash")])],
                "repl" => vec![call(name, "REPL", false), done(name, false)],
                _ => vec![
                    call(&id, name, kind != "plain"),
                    done(&id, kind == "failed"),
                ],
            };
            for item in records.iter().flat_map(|record| deriver.derive(record)) {
                if let Derived::Piece(piece) = item
                    && piece.unit_key.native_key.ends_with("#card")
                {
                    cards.push(piece.payload.replace("-# ▸ ", ""));
                }
            }
        }
        cards.join(" / ").replace('\n', " | ")
    };
    let cases = [
        (
            "repl:A a in:Bash in:Bash in:Write",
            "REPL  run A (Bash 2 · Write 1)  ✓",
        ),
        (
            "repl:A a in:Bash in:Bash failed:Write",
            "REPL  run A (Bash 2)  ✓ | Write  ✗",
        ),
        (
            "repl:A a repl:B in:Bash",
            "REPL  run A  ✓ | REPL  run B  ✓ | Bash  ✓",
        ),
        (
            "repl:A a in:Bash in:Bash body repl:B b in:Bash",
            "REPL  run A (Bash 2)  ✓ / REPL  run B  ✓ | Bash  ✓",
        ),
        ("repl:A a body in:Bash", "REPL  run A  ✓ / Bash  ✓"),
        ("repl:A in:Bash", "REPL  run A  ✓ | Bash  ✓"),
        ("snapshot a repl:B b in:Bash", "REPL  run B (Bash 1)  ✓"),
        ("plain:Bash plain:Bash plain:Read", "Bash ×2  ✓ | Read  ✓"),
    ];
    assert_eq!(
        cases.map(|(steps, _)| run(steps)),
        cases.map(|(_, card)| card.to_string())
    );
}
