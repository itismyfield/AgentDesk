use chrono::{DateTime, Utc};

use super::*;
use crate::services::tui_o::writer::test_support::transition::{started, transcript};

#[path = "archive_boot_tests.rs"]
mod archive_boot;

fn row_at(id: &str, text: &str, at: DateTime<Utc>) -> Vec<u8> {
    let mut value: serde_json::Value = serde_json::from_slice(&row(id, text)).unwrap();
    value["timestamp"] = at.to_rfc3339().into();
    let mut line = serde_json::to_vec(&value).unwrap();
    line.push(b'\n');
    line
}

fn rotate(seq: u64, old: &SourceId, new: &SourceId, cause: BindingCause) -> BindingEvent {
    let target = BindingTarget::Source(new.clone());
    bound(seq, Some(old), target, cause, Some(old))
}

fn retired(harness: &Harness, source: &SourceId) -> bool {
    harness.channel().cursor(source).unwrap().retired
}

fn codex_line(value: serde_json::Value) -> Vec<u8> {
    let mut line = serde_json::to_vec(&value).unwrap();
    line.push(b'\n');
    line
}

#[tokio::test(start_paused = true)]
async fn a_body_the_parent_only_announced_is_posted_from_the_resumed_source() {
    let (harness, a_path, a, bindings) = started(b"");
    let (stop, task) = spawn_with(harness.writer(), ShadowProvider::Codex, bindings.clone());
    let announced = codex_line(serde_json::json!({"type": "event_msg", "payload": {
        "type": "item_completed", "item": {"type": "AgentMessage", "id": "msg_k"}}}));
    append(&a_path, &announced);
    polls(3).await;
    let body = codex_line(serde_json::json!({"type": "response_item",
        "timestamp": Utc::now().to_rfc3339(), "payload": {
        "type": "message", "role": "assistant", "id": "msg_k",
        "content": [{"type": "output_text", "text": "the answer"}]}}));
    let (_, b) = transcript(&a_path, "b.jsonl", "s2", &[announced, body].concat());
    bindings.commit(rotate(2, &a, &b, BindingCause::Resume));
    polls(3).await;
    assert_eq!(harness.port.posts(), ["the answer"]);
    assert_eq!(harness.alarms.taken(), []);
    halt(stop, task).await;
}

#[tokio::test(start_paused = true)]
async fn a_channel_whose_binding_log_names_no_switched_source_halts_before_capture() {
    for other in [false, true] {
        let (harness, path, _) = switched_over(&row("m0", "before the switch"));
        harness.gate.acquired();
        append(&path, &row("m1", "after the switch"));
        let bindings = Arc::new(FakeBindings::new());
        if other {
            let (_, x) = transcript(&path, "x.jsonl", "sx", b"");
            let target = BindingTarget::Source(x);
            bindings.commit(bound(1, None, target, BindingCause::Startup, None));
        }
        let (_stop, task) = spawn_with(harness.writer(), ShadowProvider::Claude, bindings);
        polls(3).await;
        assert!(task.is_finished(), "other={other}");
        assert!(harness.port.posts().is_empty(), "other={other}");
        let alarms = harness.alarms.taken();
        let baseline = |a: &WriterAlarm| matches!(a, WriterAlarm::Halted { detail } if detail.contains("baseline"));
        assert!(
            matches!(alarms.as_slice(), [a] if baseline(a)),
            "{alarms:?}"
        );
        assert_eq!(harness.channel().binding_checkpoint().unwrap(), None);
    }
}

#[path = "fork_mask_tests.rs"]
mod fork_mask_tests;
#[path = "recovery_tests.rs"]
mod recovery_tests;

#[cfg(unix)]
#[path = "renumber_tests.rs"]
mod renumber_tests;
#[path = "retire_tests.rs"]
pub(crate) mod retire_tests;
#[cfg(unix)]
#[path = "source_identity_tests.rs"]
mod source_identity_tests;

/// A prelaunch init's settled floor never rises with later checkpoints: a source O never read
/// that the log bound only past that floor is no settled predecessor, so naming it as old halts.
#[tokio::test(start_paused = true)]
async fn a_prelaunch_writer_halts_on_an_old_source_bound_only_past_its_init_floor() {
    let harness = Harness::before_adoption(CHANNEL);
    let init = |channel| {
        Ok(crate::services::tui_o::store::Initialized {
            initial_binding_seq: Some(0),
            policy_parent: None,
            channel,
            sources: Vec::new(),
            initial_anchor: 100,
            build_digest: "b".into(),
            at: Utc::now(),
        })
    };
    harness
        .store
        .begin_fixture_era(&[CHANNEL], Utc::now(), init)
        .unwrap();
    harness.channel().set_binding_checkpoint(0).unwrap();
    harness.gate.acquired();
    let beside = harness._runtime.path().join("a.jsonl");
    let (_, s1) = transcript(&beside, "s1.jsonl", "s1", b"");
    let (_, x) = transcript(&beside, "x.jsonl", "sx", b"");
    let (_, s2) = transcript(&beside, "s2.jsonl", "s2", b"");
    let bindings = Arc::new(FakeBindings::new());
    let pending = BindingTarget::Pending {
        payload_session_id: "sx".into(),
        payload_transcript_path: x.path.clone(),
    };
    bindings.commit(bound(1, None, pending, BindingCause::Startup, None));
    let first = BindingTarget::Source(s1.clone());
    bindings.commit(bound(2, None, first, BindingCause::Startup, None));
    let (_stop, task) = spawn_with(harness.writer(), ShadowProvider::Claude, bindings.clone());
    polls(3).await;
    let resolved = BindingRecord::Resolved {
        resolves_seq: 1,
        source: x.clone(),
    };
    bindings.commit(event(3, resolved, Utc::now()));
    polls(3).await;
    assert_eq!(harness.channel().binding_checkpoint().unwrap(), Some(3));
    assert!(harness.channel().cursor(&x).is_none());
    bindings.commit(rotate(4, &x, &s2, BindingCause::Clear));
    polls(3).await;
    assert!(task.is_finished());
    let alarms = harness.alarms.taken();
    let never_read = |a: &WriterAlarm| matches!(a, WriterAlarm::Halted { detail } if detail.contains("never read"));
    assert!(alarms.iter().any(never_read), "{alarms:?}");
}

#[tokio::test(start_paused = true)]
async fn residual_physical_end_posts_unsealed_codex_body_once() {
    use crate::services::tui_o::store::restart_end::{self, RestartEnd};
    use serde_json::json;

    let (harness, path, source, bindings) = started(b"");
    let provider = ShadowProvider::Codex;
    let execution_nonce = "a".repeat(32);
    {
        let mut events = bindings.events.lock().unwrap();
        events[0].provider = provider;
        events[0].execution_nonce = execution_nonce.clone();
    }
    let (stop, task) = spawn_with(harness.writer(), provider, bindings);
    let start =
        codex_line(json!({"type":"event_msg","payload":{"type":"task_started","turn_id":"t"}}));
    let announced = codex_line(
        json!({"type":"event_msg","payload":{"type":"item_completed","turn_id":"t",
        "item":{"type":"AgentMessage","id":"msg_k","content":[{"type":"Text","text":"remaining body"}]}}}),
    );
    let open_after = start.len() as u64;
    let bytes = [start, announced].concat();
    append(&path, &bytes);
    polls(3).await;
    assert_eq!(
        harness.channel().cursor(&source).unwrap().captured_through,
        bytes.len() as u64
    );
    assert!(harness.port.posts().is_empty());
    let end = RestartEnd {
        end_id: "provider-end".into(),
        channel: harness.channel_id,
        provider,
        tmux_session: "tmux".into(),
        execution_nonce,
        binding_seq: 1,
        source,
        cutoff: bytes.len() as u64,
        prefix_hash: hex::encode(Sha256::digest(&bytes)),
        open_after,
        native_turn_id: Some("t".into()),
    };
    restart_end::append(harness._runtime.path(), &end).unwrap();
    tokio::time::resume();
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while harness.port.posts().is_empty() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    halt(stop, task).await;
    assert_eq!(harness.port.posts(), ["remaining body"]);
    assert_eq!(harness.alarms.taken(), []);
}
