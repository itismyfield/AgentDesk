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

#[test]
fn the_initial_checkpoint_waits_for_resume_and_is_seeded_only_by_follow() {
    use crate::services::tui_o::store::spool::source_key;
    use crate::services::tui_o::writer::{pieces::UnitDeriver, rotation::Sources};
    use std::collections::VecDeque;

    for missing in [true, false] {
        let (harness, ids, bindings) = recovery_tests::fixture(2);
        let (old, new) = (&ids[0], &ids[1]);
        bindings.commit(rotate(2, old, new, BindingCause::Clear));
        bindings.events.lock().unwrap()[1].execution_nonce = "replacement".into();
        let before = harness.channel().rotation().unwrap();
        if missing {
            std::fs::remove_file(&old.path).unwrap();
        }
        for _ in 0..2 {
            let mut writer = harness.writer();
            let mut sources = Sources::new(CHANNEL, ShadowProvider::Claude, bindings.clone());
            let mut deriver = UnitDeriver::new(CHANNEL, ShadowProvider::Claude);
            let resumed = sources.resume(&mut writer, &mut deriver, &mut VecDeque::new());
            assert_eq!(writer.store().binding_checkpoint().unwrap(), None);
            assert_eq!(writer.store().rotation().unwrap(), before);
            if missing {
                assert!(
                    matches!(resumed, Err(WriterAlarm::HaltedMissingSource { source, .. }) if source == *old)
                );
            } else {
                resumed.unwrap();
                assert!(sources.replayed.order_links_checked > 0);
                sources.follow(&mut writer).unwrap();
                assert_eq!(writer.store().binding_checkpoint().unwrap(), Some(2));
                let committed = writer.store().rotation().unwrap();
                let hop = &committed.successors[&source_key(old)];
                assert_eq!(
                    (&hop.source, hop.seq, hop.replaced_by),
                    (new, Some(2), Some(2))
                );
                break;
            }
        }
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

#[test]
fn interrupted_binding_publication_recovers_the_whole_clear_or_rebind() {
    use crate::services::claude_tui::hook_server::HookEventKind;
    use crate::services::tui_o::store::{
        STORE_DIR_NAME, StoreError, fault,
        rotation::{BOUNDARY_FILE, Boundary, CHECKPOINT_FILE},
        spool::source_key,
    };
    use crate::services::tui_o::writer::{
        pieces::UnitDeriver, rotation::Sources, test_support::transition::hop_at,
    };
    use std::{collections::VecDeque, io::ErrorKind};

    for rebound in [false, true] {
        for cut in ["before", BOUNDARY_FILE, CHECKPOINT_FILE] {
            let (harness, path, a, bindings) = started(&row("a", "legacy cursor"));
            let (_, b) = transcript(&path, "next.jsonl", "next", &row("b", "new output"));
            let (_, c) = transcript(&path, "close.jsonl", "close", b"");
            let pane = "fixture-pane";
            let hook = HookEventKind::SessionStart.as_str();
            let mut deriver = UnitDeriver::new(CHANNEL, ShadowProvider::Claude);
            let mut owed = VecDeque::new();
            let fresh = || Sources::new(CHANNEL, ShadowProvider::Claude, bindings.clone());
            let mut sources = fresh();
            let mut writer = harness.writer();
            sources
                .resume(&mut writer, &mut deriver, &mut owed)
                .unwrap();
            sources.follow(&mut writer).unwrap();
            if rebound {
                bindings.commit(hop_at(2, pane, Some(&a), &b, BindingCause::Clear, hook));
                sources.follow(&mut writer).unwrap();
                writer.store().set_retired(&a, true).unwrap();
                drop((writer, sources));
                writer = harness.writer();
                sources = fresh();
                sources
                    .resume(&mut writer, &mut deriver, &mut owed)
                    .unwrap();
            }
            let (previous, old, new) = if rebound { (2, &b, &a) } else { (1, &a, &b) };
            let next = previous + 1;
            let before = writer.store().rotation().unwrap();
            let before_cursor = writer.store().cursor(new).cloned();
            assert_eq!(
                before_cursor.as_ref().map(|cursor| cursor.retired),
                rebound.then_some(true)
            );
            let dir = harness
                ._runtime
                .path()
                .join(STORE_DIR_NAME)
                .join(CHANNEL.to_string());
            let step = if cut == "before" {
                fault::Step::RefreshBeforeIntent
            } else {
                fault::Step::ReplaceDirSync
            };
            let path = if cut == "before" { dir } else { dir.join(cut) };
            let plant = fault::plant(&path, step, ErrorKind::StorageFull, Some(1));
            bindings.commit(hop_at(
                next,
                pane,
                Some(old),
                new,
                BindingCause::Clear,
                hook,
            ));
            assert!(
                sources.follow(&mut writer).is_err(),
                "{cut}, rebound={rebound}"
            );
            assert_eq!(writer.store().io_failure(), Some(ErrorKind::StorageFull));
            drop((plant, writer, sources));

            if cut == "before" {
                assert_eq!(
                    harness.store.peek_binding_checkpoint(CHANNEL).unwrap(),
                    Some(previous)
                );
                assert_eq!(harness.store.peek_rotation(CHANNEL).unwrap(), before);
                let mut writer = harness.writer();
                assert_eq!(writer.store().cursor(new), before_cursor.as_ref());
                let mut sources = fresh();
                sources
                    .resume(&mut writer, &mut deriver, &mut owed)
                    .unwrap();
                sources.follow(&mut writer).unwrap();
            } else {
                let blocked = |error| matches!(error, StoreError::Io(error) if error.kind() == ErrorKind::WouldBlock);
                assert!(blocked(harness.store.peek_rotation(CHANNEL).unwrap_err()));
                assert!(blocked(
                    harness.store.peek_binding_checkpoint(CHANNEL).unwrap_err()
                ));
                assert!(blocked(harness.store.peek_cursors(CHANNEL).unwrap_err()));
            }

            let opened = harness.channel();
            let rotation = opened.rotation().unwrap();
            let link = rotation.successors.get(&source_key(old)).unwrap();
            assert_eq!(
                (&link.source, link.seq, link.proof),
                (new, Some(next), Some(next))
            );
            assert!(!rotation.successors.contains_key(&source_key(new)));
            assert!(!opened.cursor(new).unwrap().retired);
            if let Some(mut before) = before_cursor {
                before.retired = false;
                assert_eq!(opened.cursor(new), Some(&before));
            } else {
                assert_eq!(
                    rotation.link(new).unwrap().boundary,
                    Boundary::Owed { from: 0 }
                );
                assert_eq!(opened.cursor(new).unwrap().captured_through, 0);
            }
            assert_eq!(
                opened.binding_snapshot().unwrap(),
                (rotation.clone(), Some(next), true)
            );
            drop(opened);
            assert_eq!(harness.store.peek_rotation(CHANNEL).unwrap(), rotation);
            assert_eq!(
                harness.store.peek_binding_checkpoint(CHANNEL).unwrap(),
                Some(next)
            );

            bindings.commit(hop_at(
                next + 1,
                pane,
                Some(new),
                &c,
                BindingCause::Clear,
                hook,
            ));
            let mut writer = harness.writer();
            let mut sources = fresh();
            sources
                .resume(&mut writer, &mut deriver, &mut owed)
                .unwrap();
            sources.follow(&mut writer).unwrap();
            assert_eq!(writer.store().binding_checkpoint().unwrap(), Some(next + 1));
            assert_eq!(
                writer.store().rotation().unwrap().successors[&source_key(old)],
                *link
            );
        }
    }
}
