use super::*;
use crate::services::tui_o::shadow::identity::{self, RecordFact};
use crate::services::tui_o::writer::pieces::{SummaryInputs, ToolCardInputs};
use serde_json::{Value, json};

fn fixture() -> Value {
    serde_json::from_str(include_str!(
        "../../../../tests/fixtures/claude_away_summary.jsonl"
    ))
    .unwrap()
}

fn captured(value: &Value) -> CapturedRecord {
    let line = serde_json::to_vec(value).unwrap();
    CapturedRecord {
        start: 0,
        end: line.len() as u64 + 1,
        line,
    }
}

fn native(value: &Value) -> Vec<u8> {
    [serde_json::to_vec(value).unwrap(), vec![b'\n']].concat()
}

fn expected() -> String {
    "-# 🧭 recap\n-# The sample worker finished checking the local parser and saved a small report for review.\n-# The next step is to run the focused checks and confirm that the recap remains visible after a new request.".into()
}

fn one_piece(work: &[Derived]) -> &PieceWork {
    assert_eq!(work.len(), 1, "{work:?}");
    let Derived::Piece(piece) = &work[0] else {
        panic!("expected recap piece: {work:?}");
    };
    piece
}

fn thinking(text: &str) -> Value {
    json!({
        "type":"assistant", "uuid":"thinking-row", "apiBlockIndex":0,
        "message":{"id":"thinking-message","content":[
            {"type":"thinking","thinking":text,"signature":"private"},
            {"type":"thinking","signature":"private"},
            {"type":"thinking","thinking":" \n "},
            {"type":"redacted_thinking","data":"private"}
        ]}
    })
}

#[tokio::test(start_paused = true)]
async fn claude_thinking_posts_one_label_above_unmodified_text() {
    let (harness, path, _) = switched_over(b"");
    harness.gate.acquired();
    let (stop, task) = spawn(harness.writer());
    append(&path, &native(&thinking(" 첫 줄\r\n\r\n다음 줄 ")));
    append(&path, &native(&fixture()));
    append(&path, &row("answer", "plain answer"));
    wait_posts(&harness, &task, 3).await;
    halt(stop, task).await;
    assert_eq!(
        harness.port.posts(),
        [
            "-# 💭 생각\n첫 줄\r\n\r\n다음 줄",
            &expected(),
            "plain answer"
        ]
    );
}

async fn thinking_posts(text: &str) -> (Vec<String>, Vec<String>) {
    let record = captured(&thinking(text));
    let previous = UnitDeriver::new(CHANNEL, ShadowProvider::Claude)
        .derive_with_version(&record, 8)
        .into_iter()
        .map(|item| match item {
            Derived::Piece(piece) => piece.payload,
            other => panic!("expected thinking piece: {other:?}"),
        })
        .collect();
    let mut derive = UnitDeriver::new(CHANNEL, ShadowProvider::Claude);
    let harness = Harness::new();
    harness.gate.acquired();
    let mut writer = harness.writer();
    for item in derive.derive(&record) {
        assert_eq!(writer.deliver(&item).await, Step::Done);
    }
    (previous, harness.port.posts())
}

#[tokio::test]
async fn claude_thinking_split_keeps_body_pieces_and_fence_repairs() {
    let fenced = format!(
        "```text\r\n{}\n\n{}\r\n```\n",
        "a".repeat(1950),
        "💭".repeat(1300)
    );
    for body in ["short\r\n\r\nthought".into(), "a".repeat(4100), fenced] {
        let (previous, mut posts) = thinking_posts(&body).await;
        if body.starts_with("```") {
            assert!(previous[0].ends_with("\n```"));
            assert!(previous[1].starts_with("```text\n"));
        }
        assert!(posts.iter().all(|post| post.encode_utf16().count() <= 2000));
        posts[0] = posts[0].strip_prefix("-# 💭 생각\n").unwrap().to_owned();
        assert_eq!(posts, previous);
    }
}

#[tokio::test]
async fn claude_thinking_repairs_only_the_overflowing_label_boundary() {
    let label = "-# 💭 생각\n";
    let long_fence = format!(
        "```{}{}{}\nend\n```",
        "a".repeat(1987),
        "b".repeat(1483),
        "c".repeat(1483)
    );
    for (body, labelled_v8_units, v8_pieces) in [
        (format!("```{}\nbbbbbbbb\n```", "a".repeat(1984)), 2000, 2),
        (format!("```{}\nbbbbbbbb\n```", "a".repeat(1985)), 2001, 2),
        (long_fence, 2003, 4),
    ] {
        let (previous, mut posts) = thinking_posts(&body).await;
        assert_eq!(previous.len(), v8_pieces);
        assert_eq!(
            previous[0].encode_utf16().count() + label.encode_utf16().count(),
            labelled_v8_units
        );
        assert_eq!(posts[0].encode_utf16().count(), 2000);
        assert!(
            posts[1..]
                .iter()
                .all(|post| { !post.starts_with(label) && post.encode_utf16().count() <= 2000 })
        );
        posts[0] = posts[0].strip_prefix(label).unwrap().to_owned();
        match labelled_v8_units {
            2000 => assert_eq!(posts, previous),
            2001 => {
                assert_eq!(posts.len(), 2);
                assert!(posts[1].ends_with("a\nbbbbbbbb\n```"));
            }
            _ => {
                let opener = "a".repeat(500);
                assert_eq!(
                    posts,
                    [
                        format!("```{}\n```", "a".repeat(1984)),
                        format!("```{opener}\naaa{}\n```", "b".repeat(1480)),
                        format!("```{opener}\nbbb{}\n```", "c".repeat(1480)),
                        format!("```{opener}\nccc\nend\n```"),
                    ]
                );
            }
        }
    }
}

#[tokio::test]
async fn claude_thinking_keeps_label_at_fence_repair_boundary() {
    let body = format!("```{}\n{}\n```", "a".repeat(1987), "b".repeat(8));
    assert_eq!(body.encode_utf16().count(), 2003);
    let (previous, posts) = thinking_posts(&body).await;
    assert_eq!(previous[0].encode_utf16().count(), 1994);
    assert_eq!(
        previous,
        [
            format!("```{}\n```", "a".repeat(1987)),
            format!("```{}\nbbbbbbbb\n```", "a".repeat(500))
        ]
    );
    assert!(posts.iter().all(|post| post.encode_utf16().count() <= 2000));
    assert_eq!(posts[0].lines().next(), Some("-# 💭 생각"));
    assert_eq!(
        posts,
        [
            format!("-# 💭 생각\n```{}\n```", "a".repeat(1984)),
            format!("```{}\naaa\nbbbbbbbb\n```", "a".repeat(500))
        ]
    );

    let record = captured(&thinking(&body));
    let mut deriver = UnitDeriver::new(CHANNEL, ShadowProvider::Claude);
    let v9 = deriver.derive_with_version(&record, 9);
    assert_eq!(v9.len(), previous.len());
    for (work, legacy) in v9.iter().zip(previous) {
        assert!(matches!(work, Derived::Piece(piece) if piece.payload == legacy));
    }
    assert!(deriver.derive(&record).is_empty());
}

#[test]
fn away_summary_classifies_and_renders_subtext() {
    let value = fixture();
    let body = value["content"].as_str().unwrap();
    assert!((95..=274).contains(&body.chars().count()));
    let facts = identity::classify(ShadowProvider::Claude, &value);
    assert_eq!(facts.len(), 1, "{facts:?}");
    let RecordFact::Unit(native, kind, _) = &facts[0] else {
        panic!("expected independent unit: {facts:?}");
    };
    assert_eq!(native, "away_summary:11111111-1111-4111-8111-111111111143");
    assert_eq!(format!("{kind:?}"), "Recap");
    assert!(identity::classify(ShadowProvider::Codex, &value).is_empty());
    let mut derive = UnitDeriver::new(CHANNEL, ShadowProvider::Claude);
    let row = captured(&value);
    let first = derive.derive(&row);
    let piece = one_piece(&first);
    assert_eq!(piece.payload, expected());
    assert!(
        crate::services::tui_o::repost::o_piece_delivery::PieceKey::new(piece.unit_key.clone(), 0)
            .is_none()
    );
    assert_eq!(
        crate::services::tui_o::repost::o_piece_delivery::kind_name(piece.unit_key.kind),
        "recap"
    );
    let repeated = derive.derive(&row);
    assert_eq!(
        first.len() + repeated.len(),
        1,
        "seal suppresses duplicate output"
    );

    for subtype in ["informational", "turn_duration", "away_summary_changed"] {
        let mut other = value.clone();
        other["subtype"] = json!(subtype);
        assert!(derive.derive(&captured(&other)).is_empty());
    }
    for content in [None, Some(json!(42)), Some(json!({"text":"wrong shape"}))] {
        let mut malformed = value.clone();
        malformed.as_object_mut().unwrap().remove("content");
        if let Some(content) = content {
            malformed["content"] = content;
        }
        let work = UnitDeriver::new(CHANNEL, ShadowProvider::Claude).derive(&captured(&malformed));
        assert!(work.is_empty(), "unknown recap shape is ignored: {work:?}");
    }
    for uuid in [Value::Null, json!(""), json!("   "), json!(17)] {
        let mut malformed = value.clone();
        malformed["uuid"] = uuid;
        let work = UnitDeriver::new(CHANNEL, ShadowProvider::Claude).derive(&captured(&malformed));
        assert!(work.is_empty(), "unknown recap shape is ignored: {work:?}");
    }
    let mut empty = value.clone();
    empty["content"] = json!(" \n\t ");
    assert!(matches!(
        UnitDeriver::new(CHANNEL, ShadowProvider::Claude).derive(&captured(&empty)).as_slice(),
        [Derived::Excluded { reason, .. }] if reason == "empty_payload"
    ));
    for version in 1..8 {
        assert!(
            UnitDeriver::new(CHANNEL, ShadowProvider::Claude)
                .derive_with_version(&row, version)
                .is_empty(),
            "version={version}"
        );
    }
    let mut multiline = value.clone();
    multiline["content"] = json!("first\r\n\r\nlast");
    assert_eq!(
        one_piece(&UnitDeriver::new(CHANNEL, ShadowProvider::Claude).derive(&captured(&multiline)))
            .payload,
        "-# 🧭 recap\n-# first\n-# \n-# last"
    );
    let mut changed = value;
    changed["content"] = json!("changed recap");
    assert!(matches!(
        derive.derive(&captured(&changed)).as_slice(),
        [Derived::Blocked { .. }]
    ));
}

async fn wait_posts(harness: &Harness, task: &Actor, expected: usize) {
    for _ in 0..20 {
        polls(1).await;
        if harness.port.posts().len() >= expected || task.is_finished() {
            break;
        }
    }
    assert_eq!(
        harness.port.posts().len(),
        expected,
        "{:?}",
        harness.alarms.taken()
    );
}

#[tokio::test(start_paused = true)]
async fn recap_uuid_survives_replay_restart_and_fork() {
    let (harness, path, source) = switched_over(b"");
    harness.gate.acquired();
    let mut writer = harness.writer();
    let bindings = startup_log(&mut writer);
    let (stop, task) = spawn_with(writer, ShadowProvider::Claude, Arc::clone(&bindings));
    let recap = native(&fixture());
    append(&path, &recap);
    wait_posts(&harness, &task, 1).await;
    append(&path, &recap);
    polls(3).await;
    halt(stop, task).await;
    assert_eq!(harness.port.posts(), [expected()]);

    let (stop, task) = spawn_with(
        harness.writer(),
        ShadowProvider::Claude,
        Arc::clone(&bindings),
    );
    polls(3).await;
    let fork_path = path.with_file_name("fork.jsonl");
    let mut fork_row = fixture();
    fork_row["sessionId"] = json!("fork-session");
    let inherited = native(&fork_row);
    fork_row["uuid"] = json!("22222222-2222-4222-8222-222222222143");
    std::fs::write(&fork_path, [inherited, native(&fork_row)].concat()).unwrap();
    let fork = source_id_for("fork-session", &fork_path).unwrap();
    bindings.commit(bound(
        2,
        Some(&source),
        BindingTarget::Source(fork.clone()),
        BindingCause::Fork,
        Some(&source),
    ));
    wait_posts(&harness, &task, 2).await;
    halt(stop, task).await;
    assert_eq!(harness.port.posts(), [expected(), expected()]);
    assert_eq!(
        *harness.port.prepared_before_post.lock().unwrap(),
        [true, true]
    );
    let store = harness.channel();
    assert_eq!(store.ledger().next_serial(), 2);
    assert!(harness.alarms.taken().is_empty());
}

#[tokio::test(start_paused = true)]
async fn recap_survives_next_prompt_without_turn_side_effects() {
    let recap = captured(&fixture());
    let prompt =
        captured(&json!({"type":"user","uuid":"next-input","message":{"content":"next request"}}));
    let idle = captured(&json!({"type":"system","subtype":"turn_duration"}));
    for open in [false, true] {
        let mut derive =
            UnitDeriver::new(CHANNEL, ShadowProvider::Claude).with_turn_summary(SummaryInputs {
                turn_marks: Default::default(),
                disposed: Default::default(),
                context_window: None,
            });
        if open {
            assert!(derive.derive(&prompt).is_empty());
        } else {
            assert!(derive.derive(&idle).is_empty());
        }
        let pending = derive.derive(&recap);
        let piece = one_piece(&pending);
        assert_eq!(piece.payload, expected());
        let next = derive.derive(&prompt);
        assert!(next.is_empty());
        assert!(
            derive.derive(&idle).is_empty(),
            "recap cannot make a turn footer"
        );
        let harness = Harness::new();
        harness.gate.acquired();
        let mut writer = harness.writer();
        assert_eq!(
            writer.deliver(&pending[0]).await,
            Step::Done,
            "pending recap survives prompt"
        );
        let saved = harness.port.history.lock().unwrap().clone();
        assert_eq!(writer.deliver(&pending[0]).await, Step::Done);
        assert_eq!(harness.port.posts(), [expected()]);
        let after = harness.port.history.lock().unwrap().clone();
        assert_eq!(after.len(), saved.len());
        assert_eq!(after[0].id, saved[0].id);
        assert_eq!(after[0].content, saved[0].content);
    }
    let mut cards =
        UnitDeriver::new(CHANNEL, ShadowProvider::Claude).with_tool_cards(ToolCardInputs {
            known: Default::default(),
            recorded_cards: Default::default(),
            switch: Arc::new(|| true),
        });
    let tool = captured(
        &json!({"type":"assistant","uuid":"tool-row","apiBlockIndex":0,
        "message":{"id":"tool-message","content":[{"type":"tool_use","id":"tool-id","name":"Bash","input":{"command":"pwd"}}]}}),
    );
    assert!(
        cards
            .derive(&tool)
            .iter()
            .all(|item| matches!(item, Derived::Excluded { .. }))
    );
    assert_eq!(one_piece(&cards.derive(&recap)).payload, expected());
    assert_eq!(
        cards.derive(&prompt).len(),
        1,
        "tool card remains pending until the prompt"
    );
    let (harness, path, _) = switched_over(b"");
    harness.gate.acquired();
    let (stop, task) = spawn(harness.writer());
    append(&path, &native(&fixture()));
    wait_posts(&harness, &task, 1).await;
    let saved = harness.port.history.lock().unwrap()[0].clone();
    append(
        &path,
        &native(&json!({"type":"user","uuid":"next","message":{"content":"next"}})),
    );
    append(&path, &row("next-answer", "next answer"));
    append(
        &path,
        &native(&json!({"type":"system","subtype":"turn_duration"})),
    );
    wait_posts(&harness, &task, 3).await;
    polls(3).await;
    halt(stop, task).await;
    let history = harness.port.history.lock().unwrap();
    assert_eq!(history[0].id, saved.id);
    assert_eq!(history[0].content, saved.content);
    assert_eq!(
        harness
            .port
            .posts()
            .iter()
            .filter(|post| **post == expected())
            .count(),
        1
    );
}

#[test]
fn recap_split_pieces_keep_subtext_and_body() {
    let texts = [
        "🧭".repeat(2200),
        "a".repeat(1987),
        "a".repeat(1988),
        "a".repeat(5000),
        format!("{} a sentence. {}", "x".repeat(1000), "y".repeat(3500)),
        format!(
            "{}\nsecond {}end",
            "🧭".repeat(1200),
            " spaced ".repeat(650)
        ),
    ];
    for text in texts {
        let mut value = fixture();
        value["content"] = json!(text);
        let facts = identity::classify(ShadowProvider::Claude, &value);
        let RecordFact::Unit(_, _, content) = &facts[0] else {
            panic!("{facts:?}");
        };
        let crate::services::tui_o::shadow::unit_plan::UnitPlan::Pieces(planned) =
            crate::services::tui_o::shadow::unit_plan::plan(content).unwrap()
        else {
            panic!("missing plan");
        };
        let mut derive = UnitDeriver::new(CHANNEL, ShadowProvider::Claude);
        let row = captured(&value);
        let work = derive.derive(&row);
        assert_eq!(work.len(), planned.len());
        let mut first = true;
        let mut restored = String::new();
        for (item, digest) in work.iter().zip(planned) {
            let Derived::Piece(piece) = item else {
                panic!("{item:?}");
            };
            let units = piece.payload.encode_utf16().count();
            assert!(units <= 2000, "piece units={units}");
            assert_eq!(digest.units as usize, units);
            assert_eq!(
                digest.sha256,
                hex::encode(sha2::Sha256::digest(piece.payload.as_bytes()))
            );
            for line in piece.payload.split('\n') {
                let body = line
                    .strip_prefix("-# ")
                    .unwrap_or_else(|| panic!("missing subtext prefix: {line:?}"));
                if first {
                    assert_eq!(body, "🧭 recap");
                    first = false;
                } else {
                    restored.push_str(body);
                }
            }
        }
        assert!(!first);
        assert_eq!(
            restored,
            text.lines().collect::<String>(),
            "body must survive wrapping"
        );
        assert!(derive.derive(&row).is_empty());
    }
}

#[test]
fn recap_trailing_config_hint_is_removed_only_at_end() {
    let value = fixture();
    assert!(
        value["content"]
            .as_str()
            .unwrap()
            .ends_with("(disable recaps in /config)")
    );
    assert_eq!(
        one_piece(&UnitDeriver::new(CHANNEL, ShadowProvider::Claude).derive(&captured(&value)))
            .payload,
        expected()
    );
    let cases = [
        (
            "A synthetic completed recap.\n\n(disable recaps in /config)\n",
            "-# 🧭 recap\n-# A synthetic completed recap.",
        ),
        (
            "Keep (disable recaps in /config) here and continue.",
            "-# 🧭 recap\n-# Keep (disable recaps in /config) here and continue.",
        ),
        (
            "A synthetic recap. (disable recaps in /config).",
            "-# 🧭 recap\n-# A synthetic recap. (disable recaps in /config).",
        ),
    ];
    for (text, expected) in cases {
        let mut value = fixture();
        value["content"] = json!(text);
        assert_eq!(
            one_piece(&UnitDeriver::new(CHANNEL, ShadowProvider::Claude).derive(&captured(&value)))
                .payload,
            expected
        );
    }
    for text in [
        "(disable recaps in /config)",
        " \n(disable recaps in /config)\n\t ",
    ] {
        let mut value = fixture();
        value["content"] = json!(text);
        assert!(
            matches!(UnitDeriver::new(CHANNEL, ShadowProvider::Claude).derive(&captured(&value)).as_slice(),
            [Derived::Excluded { reason, .. }] if reason == "empty_payload")
        );
    }
}
