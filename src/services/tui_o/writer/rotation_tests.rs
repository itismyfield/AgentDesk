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

    let (harness, path, old, bindings) = started(b"");
    let (_stop, task) = spawn_with(harness.writer(), ShadowProvider::Claude, bindings.clone());
    polls(3).await;
    let (_, next) = transcript(&path, "next.jsonl", "s2", &row("m1", "after the gap"));
    bindings.commit(rotate(3, &old, &next, BindingCause::Clear));
    use crate::test_support::wait::{WAIT_CAP, await_within};
    await_within(task, WAIT_CAP)
        .await
        .unwrap()
        .expect("gap stops capture");
    assert_eq!(
        harness.alarms.taken(),
        [WriterAlarm::BindingGap {
            expected: 2,
            found: 3
        }]
    );
    assert!(harness.port.posts().is_empty());
    assert_eq!(harness.channel().binding_checkpoint().unwrap(), Some(1));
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

#[tokio::test(start_paused = true)]
async fn legacy_checkpoint_waits_for_the_applied_log_before_upgrading() {
    use crate::services::tui_o::store::StoreError;
    use crate::services::tui_o::store::spool::source_key;
    use crate::services::tui_o::writer::actor::run_channel;
    use tokio::sync::watch;

    for unavailable in ["error", "empty", "gap"] {
        let (harness, ids, bindings) = recovery_tests::fixture(2);
        let (old, new) = (&ids[0], &ids[1]);
        let mut hop = rotate(2, old, new, BindingCause::Clear);
        hop.execution_nonce = "replacement".into();
        bindings.commit(hop.clone());
        let mut following = event(
            3,
            BindingRecord::Rejected {
                detail: "not bound".into(),
                closes: None,
            },
            Utc::now(),
        );
        following.execution_nonce.clone_from(&hop.execution_nonce);
        bindings.commit(following.clone());
        let mut writer = harness.writer();
        let store = writer.store();
        store.set_binding_checkpoint(2).unwrap();
        let before = store.rotation().unwrap();
        assert!(matches!(
            store.commit_binding(&before, 3, None, None),
            Err(StoreError::Rejected(_))
        ));
        assert_eq!(
            store.binding_snapshot().unwrap(),
            (before.clone(), Some(2), false)
        );
        match unavailable {
            "error" => bindings.fail(Some("binding storage unavailable")),
            "empty" => bindings.events.lock().unwrap().clear(),
            _ => {
                bindings.events.lock().unwrap().remove(1);
            }
        }
        append(&new.path, &row("m0", "capture after upgrade"));

        let (stop, stopped) = watch::channel(false);
        let (resumed, ready) = watch::channel(false);
        let task = tokio::spawn(run_channel(
            writer,
            ShadowProvider::Claude,
            bindings.clone(),
            stopped,
            resumed,
        ));
        polls(3).await;
        assert!(!*ready.borrow());
        assert!(!task.is_finished());
        assert!(harness.port.posts().is_empty());
        assert_eq!(
            harness.store.peek_binding_checkpoint(CHANNEL).unwrap(),
            Some(2)
        );
        assert_eq!(harness.store.peek_rotation(CHANNEL).unwrap(), before);
        assert!(harness.alarms.taken().iter().any(|alarm| matches!(
            alarm,
            WriterAlarm::BindingLogUnavailable {
                checkpoint: Some(2),
                ..
            }
        )));

        match unavailable {
            "error" => bindings.fail(None),
            "empty" => {
                bindings.commit(bound(
                    1,
                    None,
                    BindingTarget::Source(old.clone()),
                    BindingCause::Startup,
                    None,
                ));
                bindings.commit(hop);
                bindings.commit(following);
            }
            _ => bindings.events.lock().unwrap().insert(1, hop),
        }
        polls(3).await;
        assert!(*ready.borrow());
        halt(stop, task).await;
        let (rotation, checkpoint, atomic) = harness.channel().binding_snapshot().unwrap();
        assert_eq!((checkpoint, atomic), (Some(3), true));
        let hop = &rotation.successors[&source_key(old)];
        assert_eq!(
            (&hop.source, hop.seq, hop.replaced_by),
            (new, Some(2), Some(3))
        );
        assert_eq!(harness.port.posts(), ["capture after upgrade"]);
    }
}

#[test]
fn replacement_history_outage_holds_initial_and_running_publications_for_retry() {
    use crate::services::tui_o::store::spool::source_key;
    use crate::services::tui_o::writer::{pieces::UnitDeriver, rotation::Sources};
    use std::collections::VecDeque;
    use std::sync::Mutex;

    struct HistoryPort {
        events: Arc<FakeBindings>,
        override_read: Mutex<Option<Result<Vec<BindingEvent>, String>>>,
    }

    impl BindingEvents for HistoryPort {
        fn binding_events_since(
            &self,
            channel: u64,
            after: u64,
        ) -> Result<Vec<BindingEvent>, String> {
            self.events.binding_events_since(channel, after)
        }

        fn binding_history(&self, channel: u64) -> Result<Vec<BindingEvent>, String> {
            self.override_read
                .lock()
                .unwrap()
                .clone()
                .unwrap_or_else(|| self.events.binding_history(channel))
        }

        fn subscribe(&self, channel: u64) -> tokio::sync::watch::Receiver<u64> {
            self.events.subscribe(channel)
        }
    }

    for short in [false, true] {
        let (harness, ids, events) = recovery_tests::fixture(3);
        let (a, b, c) = (&ids[0], &ids[1], &ids[2]);
        let bind = |seq, from, to| {
            let mut event = rotate(seq, from, to, BindingCause::Clear);
            event.execution_nonce = format!("run-{seq}");
            events.commit(event);
        };
        let port = Arc::new(HistoryPort {
            events: events.clone(),
            override_read: Mutex::new(None),
        });
        bind(2, a, b);
        let mut sources = Sources::new(CHANNEL, ShadowProvider::Claude, port.clone());
        let mut writer = harness.writer();
        let mut deriver = UnitDeriver::new(CHANNEL, ShadowProvider::Claude);
        sources
            .resume(&mut writer, &mut deriver, &mut VecDeque::new())
            .unwrap();

        for expected in [2, 3] {
            let before = writer.store().binding_snapshot().unwrap();
            *port.override_read.lock().unwrap() = Some(if short {
                Ok(events
                    .binding_events_since(CHANNEL, 0)
                    .unwrap()
                    .into_iter()
                    .filter(|event| event.seq < expected)
                    .collect())
            } else {
                Err("binding history unavailable".into())
            });
            sources.follow(&mut writer).unwrap();
            assert_eq!(writer.store().binding_snapshot().unwrap(), before);
            assert!(harness.alarms.taken().iter().any(|alarm| matches!(
                alarm, WriterAlarm::BindingLogUnavailable { checkpoint, .. } if *checkpoint == before.1
            )));

            *port.override_read.lock().unwrap() = None;
            sources.follow(&mut writer).unwrap();
            let (rotation, checkpoint, atomic) = writer.store().binding_snapshot().unwrap();
            assert_eq!((checkpoint, atomic), (Some(expected), true));
            assert_eq!(
                rotation.successors[&source_key(a)].replaced_by,
                Some(expected)
            );
            if expected == 2 {
                bind(3, b, c);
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

fn message(provider: ShadowProvider, role: &str, id: &str, text: &str) -> Vec<u8> {
    match (provider, role) {
        (ShadowProvider::Claude, "assistant") => row(id, text),
        (ShadowProvider::Claude, _) => codex_line(serde_json::json!({
            "type": "user", "uuid": id, "timestamp": Utc::now().to_rfc3339(),
            "message": {"role": role, "content": text}})),
        _ => codex_line(serde_json::json!({"type": "response_item",
            "timestamp": Utc::now().to_rfc3339(), "payload": {
            "type": "message", "role": role, "id": id,
            "content": [{"type": "output_text", "text": text}]}})),
    }
}

async fn first_bind_after_official(channel: u64, provider: ShadowProvider, unread: bool) {
    use crate::services::session_host::terminal_choice::{Range, install_ranges};
    use crate::services::tui_o::writer::test_support::switched_over_with_session;

    let (harness, _, before) = switched_over_with_session(channel, "s0", b"");
    harness.gate.acquired();
    let path = harness._runtime.path().join("official.jsonl");
    let (mut body, mut ranges) = (Vec::new(), Vec::new());
    for (id, official) in [("m1", true), ("m2", false), ("m3", true)] {
        let from = body.len() as u64;
        let text = if official { "official" } else { "on screen" };
        body.extend(message(provider, "assistant", id, text));
        std::fs::write(&path, &body).unwrap();
        if official {
            ranges.push(Range {
                provider: String::new(),
                conversation: "s1".into(),
                file: Some(path.canonicalize().unwrap()),
                from,
                to: Some(body.len() as u64),
            });
        }
    }
    install_ranges(channel, ranges);
    let source = source_id_for("s1", &path).unwrap();
    let bindings = Arc::new(FakeBindings::new());
    let bind = |seq, old: Option<&SourceId>, new: &SourceId, cause| {
        let mut event = bound(seq, old, BindingTarget::Source(new.clone()), cause, None);
        (event.channel_id, event.provider) = (channel, provider);
        bindings.commit(event);
    };
    if unread {
        bind(1, None, &source, BindingCause::Startup);
        bind(2, Some(&source), &before, BindingCause::Clear);
    } else {
        bind(1, None, &before, BindingCause::Startup);
    }
    let (stop, task) = spawn_with(harness.writer(), provider, bindings.clone());
    polls(3).await;
    let seq = if unread { 3 } else { 2 };
    bind(seq, Some(&before), &source, BindingCause::Resume);
    polls(20).await;
    halt(stop, task).await;
    install_ranges(channel, Vec::new());
    if unread {
        let pending = WriterAlarm::BoundaryPending { source };
        assert_eq!(harness.alarms.taken(), [pending], "{provider:?}");
        assert_eq!(harness.port.posts(), Vec::<String>::new(), "{provider:?}");
    } else {
        assert_eq!(harness.alarms.taken(), [], "{provider:?}");
        assert_eq!(harness.port.posts(), ["on screen"], "{provider:?}");
    }
}

#[tokio::test(start_paused = true)]
async fn a_first_bind_posts_the_screen_answer_between_two_official_ranges() {
    first_bind_after_official(88340011, ShadowProvider::Claude, false).await;
    first_bind_after_official(88340012, ShadowProvider::Codex, false).await;
}

#[tokio::test(start_paused = true)]
async fn an_unread_past_bind_still_alarms_after_official_ranges() {
    first_bind_after_official(88340013, ShadowProvider::Claude, true).await;
    first_bind_after_official(88340014, ShadowProvider::Codex, true).await;
}

#[tokio::test(start_paused = true)]
async fn official_range_excludes_only_its_own_records() {
    use crate::services::session_host::terminal_choice::{Range, install_ranges};

    for provider in [ShadowProvider::Claude, ShadowProvider::Codex] {
        let (harness, path, source, bindings) = started(b"");
        let (stop, task) = spawn_with(harness.writer(), provider, bindings.clone());
        append(&path, &message(provider, "assistant", "m1", "before"));
        polls(3).await;
        let end = || path.metadata().unwrap().len();
        let range = |from, to| Range {
            provider: String::new(),
            conversation: source.session_id.clone(),
            file: Some(path.canonicalize().unwrap()),
            from,
            to,
        };
        let from = end();
        install_ranges(CHANNEL, vec![range(from, None)]);
        append(&path, &message(provider, "user", "m2", "typed officially"));
        append(&path, &message(provider, "assistant", "m3", "official"));
        polls(3).await;
        install_ranges(CHANNEL, vec![range(from, Some(end()))]);
        append(&path, &message(provider, "assistant", "m4", "after"));
        polls(3).await;
        assert_eq!(harness.port.posts(), ["before", "after"], "{provider:?}");
        assert_eq!(harness.alarms.taken(), [], "{provider:?}");
        halt(stop, task).await;
        install_ranges(CHANNEL, Vec::new());
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Unread {
    Nothing,
    Missing,
    PostedOfficially,
}

fn finished_turn(provider: ShadowProvider) -> Vec<u8> {
    let reply = message(provider, "assistant", "previous", "already posted");
    let event = |value: serde_json::Value| {
        let mut value = value;
        value["timestamp"] = Utc::now().to_rfc3339().into();
        codex_line(value)
    };
    match provider {
        ShadowProvider::Claude => [
            message(provider, "user", "typed", "typed in the terminal"),
            reply,
            event(serde_json::json!({"type": "system", "subtype": "turn_duration",
                "uuid": "ended", "durationMs": 5})),
            message(provider, "user", "refused", "typed and refused"),
            event(
                serde_json::json!({"type": "assistant", "uuid": "refusal", "isApiErrorMessage": true,
                "message": {"stop_reason": "refusal", "content": [{"type": "text", "text": "blocked"}]}}),
            ),
        ]
        .concat(),
        ShadowProvider::Codex => [
            event(serde_json::json!({"type": "event_msg", "payload": {
                "type": "task_started", "turn_id": "turn"}})),
            reply,
            event(serde_json::json!({"type": "event_msg", "payload": {
                "type": "task_complete", "turn_id": "turn"}})),
        ]
        .concat(),
    }
}

fn log_binding(runtime: &Path, event: &BindingEvent) {
    use crate::services::tui_prompt_dedupe::binding_events as log;

    let BindingRecord::Bound {
        old,
        new: BindingTarget::Source(new),
        cause,
        parent_hint,
        evidence,
    } = event.record.clone()
    else {
        panic!("only bound sources are logged: {event:?}");
    };
    let provider = match event.provider {
        ShadowProvider::Claude => "claude",
        ShadowProvider::Codex => "codex",
    };
    let logged = log::BindingEvent {
        seq: event.seq,
        channel_id: event.channel_id,
        provider: provider.into(),
        tmux_session: event.tmux_session.clone(),
        execution_nonce: Some(event.execution_nonce.clone()),
        old,
        new: log::BindingTarget::Source(new),
        cause,
        parent_hint,
        evidence: log::BindingEvidence {
            hook_event: Some(evidence.hook_event),
            received_at: evidence.received_at,
        },
        committed_at: event.committed_at,
    };
    let dir = runtime.join(log::BINDING_EVENTS_DIR);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join(format!("{}.log", event.channel_id)))
        .unwrap()
        .write_all(&codex_line(serde_json::to_value(logged).unwrap()))
        .unwrap();
}

async fn check_boundary_after_clear(first_channel: u64, unread: Unread) {
    use crate::services::session_host::terminal_choice::{Range, install_ranges};
    use crate::services::tui_o::alarm::tests::{router, sent};
    use crate::services::tui_o::turn_mode::TestConfirmation;
    use crate::services::tui_o::writer::actor::run_channel;
    use crate::services::tui_prompt_dedupe::binding_events::set_test_root;

    let providers = [ShadowProvider::Claude, ShadowProvider::Codex];
    for (channel, provider) in (first_channel..).zip(providers) {
        let _turns = TestConfirmation::new(channel);
        let (harness, path, first) = switched_over_on(channel, b"");
        harness.gate.acquired();
        set_test_root(Some(harness._runtime.path()));
        let bindings = Arc::new(FakeBindings::new());
        let bind = |seq, old: Option<&SourceId>, new: &SourceId, cause| {
            let mut event = bound(seq, old, BindingTarget::Source(new.clone()), cause, None);
            (event.channel_id, event.provider) = (channel, provider);
            log_binding(harness._runtime.path(), &event);
            bindings.commit(event);
        };
        let start = || {
            let (router, recorder, health) = router(Some(900));
            let writer = ChannelWriter::new(
                harness.channel(),
                harness.gate.clone(),
                harness.port.clone(),
                harness.lease.clone(),
                router,
            );
            let (stop, stopped) = watch::channel(false);
            let task = tokio::spawn(run_channel(
                writer,
                provider,
                bindings.clone(),
                stopped,
                watch::channel(false).0,
            ));
            let pending = move || {
                health
                    .current_at(std::time::Instant::now())
                    .contains(&format!("tui_o:boundary_pending:{channel}"))
            };
            (stop, task, pending, recorder)
        };
        let replies = || {
            let mut posts = harness.port.posts();
            posts.retain(|post| {
                ["already posted", "unread", "new reply", "next reply"].contains(&post.as_str())
            });
            posts
        };
        bind(1, None, &first, BindingCause::Startup);
        let (stop, task, pending, recorder) = start();
        polls(3).await;
        let previous = finished_turn(provider);
        append(&path, &previous);
        polls(6).await;
        assert_eq!(replies(), ["already posted"], "{provider:?}");
        if provider == ShadowProvider::Claude {
            let posts = harness.port.posts();
            for prompt in ["typed in the terminal", "typed and refused"] {
                let announced = posts.iter().filter(|post| post.contains(prompt)).count();
                assert_eq!(announced, 1, "{prompt}: {posts:?}");
            }
        }
        let (old_path, old) = transcript(&path, "resume.jsonl", "resume", &previous);
        bind(2, Some(&first), &old, BindingCause::Resume);
        polls(3).await;
        assert!(pending());
        if unread != Unread::Nothing {
            append(
                &old.path,
                &message(provider, "assistant", "unread", "unread"),
            );
        }
        let official = |to| {
            let range = Range {
                provider: String::new(),
                conversation: old.session_id.clone(),
                file: Some(old_path.canonicalize().unwrap()),
                from: previous.len() as u64,
                to,
            };
            install_ranges(channel, vec![range]);
        };
        if unread == Unread::PostedOfficially {
            official(None);
        }
        let fresh = message(provider, "assistant", "fresh", "new reply");
        let (new_path, new) = transcript(&path, "fresh.jsonl", "fresh", &fresh);
        bind(3, Some(&old), &new, BindingCause::Clear);
        polls(14).await;
        let held = unread == Unread::PostedOfficially;
        assert_eq!(pending(), held, "{provider:?} after clear");

        if unread == Unread::PostedOfficially {
            official(Some(old_path.metadata().unwrap().len()));
        }
        append(
            &new_path,
            &message(provider, "assistant", "next", "next reply"),
        );
        polls(3).await;
        let missing = unread == Unread::Missing;
        assert!(!pending(), "{provider:?} during the next turn");
        assert_eq!(
            sent(&recorder)
                .iter()
                .filter(|(to, _)| *to == channel)
                .count(),
            usize::from(missing)
        );
        halt(stop, task).await;
        assert!(retired(&harness, &old));
        let posted = ["already posted", "new reply", "next reply"];
        assert_eq!(replies(), posted, "{provider:?}");

        let (stop, task, pending, recorder) = start();
        polls(3).await;
        halt(stop, task).await;
        assert!(!pending(), "{provider:?} after restart");
        assert!(sent(&recorder).iter().all(|(to, _)| *to != channel));
        assert_eq!(replies(), posted, "{provider:?}");
        install_ranges(channel, Vec::new());
        set_test_root(None);
    }
}

#[tokio::test(start_paused = true)]
async fn i8834_boundary_alarm_clears_after_a_proven_switch_with_all_replies_posted() {
    check_boundary_after_clear(88340021, Unread::Nothing).await;
}

#[tokio::test(start_paused = true)]
async fn i8834_a_proven_switch_reports_a_missing_reply_once() {
    check_boundary_after_clear(88340023, Unread::Missing).await;
}

#[tokio::test(start_paused = true)]
async fn i8834_boundary_alarm_clears_once_the_unread_reply_is_in_a_closed_official_range() {
    check_boundary_after_clear(88340025, Unread::PostedOfficially).await;
}
