use super::super::WriterAlarm;
use super::super::test_support::{BOT, Reply, append, halt, polls, row, spawn_with};
use super::owned_source;
use crate::services::tui_o::shadow::ShadowProvider;

#[path = "restart_notice_actor_tests.rs"]
mod restart_notice;
#[path = "rotation_tests.rs"]
pub(crate) mod rotation;

#[tokio::test(start_paused = true)]
async fn local_retry_survives_actor_restart_and_keeps_following_work_behind_it() {
    let (harness, path, _, bindings) = owned_source(960_125_802, &row("m0", "before"));
    harness.port.say(BOT + 1, "history is readable");
    harness
        .port
        .replies
        .lock()
        .unwrap()
        .push_back(Reply::Unsent);
    let (stop, task) = spawn_with(harness.writer(), ShadowProvider::Claude, bindings.clone());
    append(&path, &row("m1", "보존할 본문 ```code```"));
    append(&path, &row("m2", "following"));
    for _ in 0..4000 {
        if harness
            .alarms
            .raised
            .lock()
            .unwrap()
            .iter()
            .any(|alarm| matches!(alarm, WriterAlarm::NotFound { .. }))
        {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert!(
        harness
            .alarms
            .raised
            .lock()
            .unwrap()
            .iter()
            .any(|alarm| matches!(alarm, WriterAlarm::NotFound { .. }))
    );
    assert_eq!(harness.port.posts(), ["보존할 본문 ```code```"]);
    halt(stop, task).await;
    for _ in 0..3 {
        let (stop, task) = spawn_with(harness.writer(), ShadowProvider::Claude, bindings.clone());
        polls(70).await;
        halt(stop, task).await;
    }
    assert_eq!(
        harness.port.posts(),
        [
            "보존할 본문 ```code```",
            "보존할 본문 ```code```",
            "following"
        ]
    );
    let history = harness.port.history.lock().unwrap();
    let delivered: Vec<_> = history
        .iter()
        .filter(|message| message.author_id == BOT)
        .map(|message| message.content.as_str())
        .collect();
    assert_eq!(delivered, ["보존할 본문 ```code```", "following"]);
}

#[path = "drain_projection_tests.rs"]
mod drain_projection;
#[path = "recap_tests.rs"]
mod recap;
