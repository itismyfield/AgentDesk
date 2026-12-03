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
