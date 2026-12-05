use super::*;
use crate::services::tui_o::shadow::identity::{self, RecordFact};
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
