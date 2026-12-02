use super::super::super::WriterAlarm;
use super::owned_source;
use crate::services::tui_o::shadow::{ShadowProvider, SourceId};
use crate::services::tui_o::writer::binding::{BindingCause, BindingEvent, BindingTarget};
use crate::services::tui_o::writer::test_support::transition::transcript;
use crate::services::tui_o::writer::test_support::{
    Harness, append, bound, halt, polls, row, spawn_with,
};

#[path = "retire_tests.rs"]
pub(crate) mod retire_tests;
#[path = "switch_tests.rs"]
mod switch_tests;

fn rotate(channel: u64, seq: u64, old: &SourceId, new: &SourceId) -> BindingEvent {
    let target = BindingTarget::Source(new.clone());
    let mut event = bound(seq, Some(old), target, BindingCause::Clear, Some(old));
    event.channel_id = channel;
    event
}

fn retired(harness: &Harness, source: &SourceId) -> bool {
    harness.channel().cursor(source).unwrap().retired
}

#[tokio::test(start_paused = true)]
async fn an_old_tail_is_posted_before_the_new_source_and_a_proven_old_source_retires_once_drained_and_quiet()
 {
    let channel = 960_125_804;
    let (harness, a_path, a, bindings) = owned_source(channel, &row("m0", "before the switch"));
    let (stop, task) = spawn_with(harness.writer(), ShadowProvider::Claude, bindings.clone());
    append(&a_path, &row("m1", "first"));
    polls(3).await;
    append(&a_path, &row("m2", "old tail"));
    let (b_path, b) = transcript(&a_path, "b.jsonl", "s2", &row("n1", "new first"));
    bindings.commit(rotate(channel, 2, &a, &b));
    polls(3).await;
    assert_eq!(harness.port.posts(), ["first", "old tail", "new first"]);
    assert!(
        !retired(&harness, &a),
        "retirement waits for a quiet old source"
    );
    polls(12).await;
    assert!(retired(&harness, &a) && !retired(&harness, &b));
    append(&a_path, &row("m3", "late old"));
    polls(3).await;
    assert_eq!(harness.port.posts().last().unwrap(), "late old");
    assert!(
        !retired(&harness, &a),
        "a grown retired source is read again"
    );
    let grew = WriterAlarm::RetiredSourceGrew {
        source: a.clone(),
        cleanup_history: None,
    };
    assert_eq!(harness.alarms.taken(), [grew]);
    halt(stop, task).await;
    let (stop, task) = spawn_with(harness.writer(), ShadowProvider::Claude, bindings);
    append(&b_path, &row("n2", "new second"));
    polls(3).await;
    let posts = harness.port.posts();
    assert_eq!(posts.len(), 5, "a restart reposts nothing: {posts:?}");
    assert_eq!(posts[4], "new second");
    assert_eq!(harness.alarms.taken(), []);
    halt(stop, task).await;
}

fn codex_line(value: serde_json::Value) -> Vec<u8> {
    let mut line = serde_json::to_vec(&value).unwrap();
    line.push(b'\n');
    line
}

#[path = "archive_boot_tests.rs"]
mod archive_boot;
#[path = "fork_mask_tests.rs"]
mod fork_mask_tests;
#[path = "recovery_tests.rs"]
mod recovery_tests;

#[path = "renumber_tests.rs"]
mod renumber_tests;
