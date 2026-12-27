use super::*;
use crate::services::discord::turn_presence::activity::tests::{
    Probe, claude, codex, codex_probe, prompt, strict_reading, write,
};
use crate::services::tui_o::turn_mode::TestConfirmation;
use serde_json::{Value, json};

fn fixture(text: &str) -> Vec<Value> {
    text.lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

fn finished() -> Vec<Value> {
    let rows =
        include_str!("../../../../tests/fixtures/claude_compact/local-command-2.1.322.jsonl");
    fixture(rows)
}

fn rejected(output: &str) -> Vec<Value> {
    let rows = include_str!("../../../../tests/fixtures/claude_compact/rejected-2.1.358.jsonl");
    fixture(&rows.replace("Not enough messages to compact.", output))
}

async fn settle() {
    for _ in 0..20 {
        tokio::task::yield_now().await;
    }
}

async fn posted(
    channel: u64,
    (probe, path): (Probe, std::path::PathBuf),
    asked: bool,
    rows: &[Value],
) -> Vec<String> {
    let _confirmed = TestConfirmation::new(channel);
    probe.settle();
    let probe = Arc::new(probe);
    let fake = Fake::new(&[channel], BUSY);
    let read = probe.clone();
    *lock(&fake.reader) = Some(Arc::new(move |_| strict_reading(&read)));
    let mut supervisor = Supervisor::new(fake.clone());
    supervisor.presence(channel);
    supervisor.tick(Instant::now()).await;
    if asked {
        expect_compact_end(channel, true);
    }
    supervisor.tick(Instant::now()).await;
    settle().await;
    assert!(fake.notices().is_empty());
    write(&path, rows);
    for _ in 0..3 {
        supervisor.tick(Instant::now()).await;
        settle().await;
    }
    lock(&PRESENCE).remove(&channel);
    fake.notices().into_iter().map(|(_, text)| text).collect()
}

#[tokio::test]
async fn each_requested_compact_reports_its_recorded_end_once() {
    let (done, failed, cancelled) = (
        "압축을 마쳤어요.",
        "압축하지 못했어요.",
        "압축이 취소됐어요.",
    );
    let root = tempfile::tempdir().unwrap();
    let mut auto = finished();
    auto[0]["compactMetadata"]["trigger"] = json!("auto");
    let end = json!({"type":"system","subtype":"turn_duration"});
    for (index, asked, rows, expected) in [
        (0, true, finished(), vec![done]),
        (
            1,
            true,
            rejected("Not enough messages to compact."),
            vec![failed],
        ),
        (2, true, rejected("Compaction canceled."), vec![cancelled]),
        (3, false, finished(), vec![]),
        (4, true, auto[..2].to_vec(), vec![]),
    ] {
        let probe = claude(
            &root.path().join(index.to_string()),
            &[prompt("a"), end.clone()],
        );
        let told = posted(6_270_000 + index, probe, asked, &rows).await;
        assert_eq!(told, expected, "claude {index}");
    }
    let compacted = json!({"type":"compacted","payload":{"turn_id":"c"}});
    for (index, mut rows, expected) in [
        (0, vec![compacted, codex("task_complete", "c")], done),
        (1, vec![codex("task_complete", "c")], failed),
        (2, vec![codex("turn_aborted", "c")], cancelled),
    ] {
        let dir = root.path().join(format!("codex{index}"));
        std::fs::create_dir_all(&dir).unwrap();
        let before = [codex("task_started", "a"), codex("task_complete", "a")];
        let probe = codex_probe(&dir, &before);
        rows.insert(0, codex("task_started", "c"));
        let told = posted(6_270_010 + index, probe, true, &rows).await;
        assert_eq!(told, [expected], "codex {index}");
    }
}

#[tokio::test(start_paused = true)]
async fn the_compact_end_is_posted_after_the_last_typing() {
    let channel = 6_270_020;
    let _confirmed = TestConfirmation::new(channel);
    let root = tempfile::tempdir().unwrap();
    let (probe, path) = claude(root.path(), &[prompt("a")]);
    write(&path, &[json!({"type":"system","subtype":"turn_duration"})]);
    probe.settle();
    let probe = Arc::new(probe);
    let fake = Fake::new(&[channel], BUSY);
    let read = probe.clone();
    *lock(&fake.reader) = Some(Arc::new(move |_| strict_reading(&read)));
    let run = supervise(&fake);
    wait(1).await;
    expect_compact_end(channel, true);
    let mut rows = finished();
    let output = rows.split_off(4);
    write(&path, &rows);
    wait(TYPING_EVERY.as_secs() * 2).await;
    assert!(fake.typed_secs(channel).len() > 1);
    assert!(fake.notices().is_empty());
    write(&path, &output);
    wait(60).await;
    run.abort();
    let notices = fake.notices();
    assert_eq!(notices.len(), 1);
    assert_eq!(notices[0].1, "압축을 마쳤어요.");
    assert!(
        fake.typed_secs(channel)
            .iter()
            .all(|typed| *typed <= notices[0].0)
    );
    lock(&PRESENCE).remove(&channel);
}
