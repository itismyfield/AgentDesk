//! Runs the real `tmux_output_watcher_with_restore` loop over a fake `tmux`, an
//! appended transcript and a recording Discord, one child process per test.

use super::super::fixture_test_support::streaming_harness_tests::{
    CLAUDE, Harness, PostRetry, field, isolated_in_module, said, stop, user,
};
use super::super::*;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

#[path = "o_delegated_watcher_tests.rs"]
mod o_delegated_watcher_tests;

#[cfg(test)]
#[path = "post_stream_exit_host_tests.rs"]
mod post_stream_exit_host_tests;

#[cfg(test)]
#[path = "herdr_entry_host_tests.rs"]
mod herdr_entry_host_tests;

#[path = "n1a_turn_mode_tests.rs"]
mod n1a_turn_mode_tests;

#[path = "scheduled_watcher_harness_tests.rs"]
mod scheduled_watcher_harness_tests;

#[path = "o_tail_owned_close_tests.rs"]
mod o_tail_owned_close_tests;

/// Reruns a test from `submodule` in an isolated child with extra environment variables.
pub fn isolated_in(submodule: &str, test: &str, envs: &[(&str, &str)]) -> bool {
    let module = format!("{}::{submodule}", module_path!());
    isolated_in_module(&module, test, envs)
}

impl Harness {
    /// A watcher-less channel over `seed`, with the pane busy.
    pub async fn new(case: u64, seed: &str) -> Self {
        Self::on(case, seed, None).await
    }

    /// [`Harness::new`] on a runtime whose stored rows live in `pool`.
    pub async fn on(case: u64, seed: &str, pool: Option<sqlx::PgPool>) -> Self {
        let shared = crate::services::discord::make_shared_data_for_tests_with_storage(pool);
        Self::on_shared(case, seed, shared).await
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn suppressed_task_notification_strips_the_stale_streaming_footer_under_w01() {
    use crate::services::agent_protocol::TaskNotificationKind;
    use crate::services::discord::outbound::raw_output::test_support as recording;
    let test = "suppressed_task_notification_strips_the_stale_streaming_footer_under_w01";
    if !isolated_in_module(module_path!(), test, &[]) {
        return;
    }
    const PARTIAL: &str = "ADK8917 partial answer already on the placeholder";
    let log = recording::journal().await;
    let seed = format!("{}{}{}", user("T0"), said("ADK8917 T0"), stop());
    let mut h = Harness::new(83, &seed).await;
    let f = seed.len() as u64;
    h.commit(0, f);
    let streaming = format!("{PARTIAL}\n\n⠏ 계속 처리 중");
    let placeholder =
        crate::services::discord::http::send_channel_message(&h.http, h.channel, &streaming)
            .await
            .unwrap()
            .id;
    let mut row = h.row_at(f);
    row.current_msg_id = placeholder.get();
    row.task_notification_kind = Some(TaskNotificationKind::Background);
    h.save(&row);
    let mut restored =
        crate::services::discord::tmux::restored_watcher_turn_from_inflight(&row, &h.tmux, true)
            .expect("restorable task notification turn");
    restored.last_edit_text = streaming;
    h.spawn_restoring(f, Some(restored));
    let notification = serde_json::json!({
        "type": "system", "subtype": "task_notification", "task_id": "adk8917-w01",
        "status": "completed", "summary": "background work", "task_notification_kind": "background"
    });
    let result = serde_json::json!({"type": "result", "subtype": "success", "result": ""});
    h.append(format!("{notification}\n{result}\n").as_bytes());
    let shown = |h: &Harness| {
        let discord = h.discord.lock().unwrap();
        discord.visible.get(&placeholder.get()).cloned()
    };
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    while shown(&h).as_deref() != Some(PARTIAL) && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    recording::flushed().await;
    let journal: Vec<serde_json::Value> = std::fs::read_to_string(&log)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
        .filter(|row| row["channel"] == h.channel.get())
        .collect();
    eprintln!(
        "DIAG8917 END shown={:?} all_shown={:?} row={:?} journal={journal:?}",
        shown(&h),
        h.discord.lock().unwrap().shown,
        h.row().map(|row| (row.current_msg_id, row.task_notification_kind)),
    );
    for line in Harness::logged("") {
        eprintln!("DIAG8917 LOG {line}");
    }
    panic!("DIAG8917 dump complete");
    assert_eq!(
        shown(&h).as_deref(),
        Some(PARTIAL),
        "shown={:?} frames={:?} row={:?} journal={journal:?} log={:?}",
        h.discord.lock().unwrap().shown,
        h.frames(),
        h.row()
            .map(|row| (row.current_msg_id, row.task_notification_kind)),
        Harness::logged(&h.tmux),
    );
    let rows: Vec<&serde_json::Value> = journal
        .iter()
        .filter(|row| row["kind"] == "target" && row["op"] == "EDIT")
        .collect();
    assert!(
        rows.iter().any(|row| row["census"]["site"] == "W01"),
        "the stale footer strip is journalled under W01: {rows:?}"
    );
    h.cancel();
    h.exited("watcher exit").await;
}

#[cfg(test)]
#[path = "streaming_baseline_tests.rs"]
mod streaming_baseline_tests;
