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
                described: false,
                repl_parent: None,
                minimal: false,
                repl_eval: None,
                repl_error: None,
                repl_calls: Vec::new(),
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
                        described: false,
                        repl_parent: None,
                        minimal: false,
                        repl_eval: None,
                        repl_error: None,
                        repl_calls: Vec::new(),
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
    let run = |steps: &str, mode: Level| {
        let mut deriver =
            UnitDeriver::new(CHANNEL, ShadowProvider::Claude).with_tool_cards(ToolCardInputs {
                known: BTreeSet::new(),
                recorded_cards: BTreeSet::new(),
                switch: Arc::new(move || mode),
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
                "three" => vec![owned(
                    false,
                    &[("A", 0, "Bash"), ("A", 1, "Bash"), ("A", 2, "Bash")],
                )],
                "failed-repl" => vec![call(name, "REPL", false), done(name, true)],
                _ => vec![
                    call(&id, name, kind != "plain"),
                    done(&id, kind == "failed"),
                ],
            };
            for item in records.iter().flat_map(|record| deriver.derive(record)) {
                if let Derived::Piece(piece) = item
                    && piece.unit_key.native_key.ends_with("#card")
                    && !piece.payload.is_empty()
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
        cases.map(|(steps, _)| run(steps, Level::Detail)),
        cases.map(|(_, card)| card.to_string())
    );
    let steps = "repl:A three in:Bash in:Bash failed:Bash";
    assert_eq!(
        run(steps, Level::Detail),
        "REPL  run A (Bash 2)  ✓ | Bash  ✗"
    );
    assert_eq!(run(steps, Level::Minimal), "REPL  run A (Bash 3)  ✓");
    assert_eq!(run(steps, Level::Off), "");
    assert_eq!(
        run(
            "failed-repl:A three in:Bash in:Bash failed:Bash",
            Level::Minimal
        ),
        "REPL  run A (Bash 3)  ✗"
    );
    assert_eq!(
        run("repl:A a body in:Bash", Level::Minimal),
        "REPL  run A  ✓"
    );
    assert_eq!(
        run("repl:A in:Bash", Level::Minimal),
        run("repl:A in:Bash", Level::Detail)
    );
    assert_eq!(
        run("plain:Bash plain:Bash plain:Read", Level::Minimal),
        run("plain:Bash plain:Bash plain:Read", Level::Detail)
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
