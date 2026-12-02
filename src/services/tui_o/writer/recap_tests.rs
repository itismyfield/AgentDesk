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
