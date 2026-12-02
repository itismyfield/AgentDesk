use super::*;
use crate::services::claude::herdr_turn::composer;
use crate::services::claude_tui::host_input::{InputRefusal, InputRun};
use crate::services::tui_prompt_dedupe::binding_events as events;
use std::cell::Cell;
use std::os::unix::fs::MetadataExt;
#[cfg(test)]
use std::rc::Rc;

#[cfg(test)]
use super::super::test_support::AFTER_RESERVE;

struct ClearRig {
    rig: Rig,
    channel: u64,
    previous_root: Option<PathBuf>,
}
impl ClearRig {
    fn new() -> Self {
        let channel = 8_080_992;
        let rig = Rig::for_channel(Some(channel));
        rig.assistant("previous answer");
        rig.terminal();
        let previous_root = events::test_root();
        events::set_test_root(Some(rig._dir.path()));
        let r = Self {
            rig,
            channel,
            previous_root,
        };
        r.log_source(channel);
        r
    }
    fn path(&self, native: &str) -> PathBuf {
        self.rig.path.with_file_name(format!("{native}.jsonl"))
    }
    fn log_source(&self, channel: u64) {
        let native = self.rig.ctx.expected_native_session_id.as_deref().unwrap();
        let path = self.rig.path.to_str().unwrap();
        let payload = json!({"source":"startup","session_id":native,"transcript_path":path});
        let hook = events::HookSignal::from_payload("session_start", &payload);
        let meta = fs::metadata(path).unwrap();
        events::record_verified(
            &events::Proposal {
                channel_id: channel,
                provider: "claude",
                tmux_session: &self.rig.session,
                session_id: Some(native),
                path,
                replaced: None,
                cause: events::CauseSource::Hook(events::BindingCause::Startup),
                hook: Some(&hook),
            },
            &events::SourceId {
                session_id: native.into(),
                path: path.into(),
                dev: meta.dev(),
                ino: meta.ino(),
            },
        )
        .unwrap();
    }
    fn pending(&self, native: &str, channel: u64, path: &Path) {
        let text = path.to_str().unwrap();
        let payload = json!({"source":"clear","session_id":native,"transcript_path":text});
        let hook = events::HookSignal::from_payload("session_start", &payload);
        events::record_pending(&events::Proposal {
            channel_id: channel,
            provider: "claude",
            tmux_session: &self.rig.session,
            session_id: Some(native),
            path: text,
            replaced: None,
            cause: events::CauseSource::Hook(events::BindingCause::Clear),
            hook: Some(&hook),
        })
        .unwrap();
        let records = events::binding_events_since(channel, 0).unwrap();
        let last = records.last().unwrap();
        assert_eq!(last.channel_id, channel);
        assert!(matches!(&last.new, events::BindingTarget::Pending {
            payload_session_id, payload_transcript_path
        } if payload_session_id == native && payload_transcript_path.as_deref() == Some(text)));
    }
    fn start(&self, native: &str, source: &str) {
        note_hook(
            "claude",
            &HookEventKind::SessionStart,
            &self.rig.session,
            &json!({"source":source,"session_id":native,"transcript_path":self.path(native)}),
            Some(&self.rig.ctx),
            Some(Utc::now()),
            false,
        );
    }
    fn run(&self, native: &str, sent: &Cell<usize>) -> InputRun {
        composer::when_idle(
            &self.rig.session,
            &self.path(native),
            || {
                Some(
                    include_str!("../../../../tests/fixtures/tui_input/claude-2.1.293-idle.txt")
                        .into(),
                )
            },
            None,
            || {
                assert!(!self.path(native).exists());
                sent.set(sent.get() + 1);
                InputRun::Applied
            },
        )
    }
    fn closed(&self, native: &str) {
        let sent = Cell::new(0);
        let result = self.run(native, &sent);
        assert_eq!(sent.get(), 0, "no payload or Enter for an unproved clear");
        assert!(
            // A launch of this run with no current source waits; it is never settled.
            matches!(
                result,
                InputRun::Refused(InputRefusal::Waits(super::WaitCause::NoSource))
            ),
            "{result:?}"
        );
    }
}
impl Drop for ClearRig {
    fn drop(&mut self) {
        events::set_test_root(self.previous_root.as_deref());
    }
}

#[test]
fn latest_pending_clear_submits_once_before_file_and_preserves_old_binding() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    for count in [1, 2] {
        let r = ClearRig::new();
        let mut latest = String::new();
        for _ in 0..count {
            latest = uuid::Uuid::new_v4().to_string();
            r.pending(&latest, r.channel, &r.path(&latest));
            r.start(&latest, "clear");
        }
        let sent = Cell::new(0);
        assert!(matches!(r.run(&latest, &sent), InputRun::Applied));
        assert_eq!(sent.get(), 1);
        assert!(
            observe(&r.rig.session, Some(&r.path(&latest))).is_none(),
            "no replay"
        );
        let binding = tui_prompt_dedupe::runtime_binding_for_tmux_session(&r.rig.session).unwrap();
        assert_eq!(binding.output_path, r.rig.path.to_string_lossy());
        assert_eq!(binding.session_id, r.rig.ctx.expected_native_session_id);
    }
}

#[test]
fn pending_of_another_nonce_cannot_authorize_the_current_clear() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let r = ClearRig::new();
    let native = uuid::Uuid::new_v4().to_string();
    let marker = crate::services::tmux_common::session_temp_path(&r.rig.session, "spawn_nonce");
    let other = uuid::Uuid::new_v4().simple().to_string();
    let mut foreign = r.rig.ctx.clone();
    foreign.execution_nonce = other.clone();
    crate::services::tui_prompt_dedupe::binding_context::PreparedIncarnation::create(foreign)
        .unwrap();
    fs::write(&marker, &other).unwrap();
    r.pending(&native, r.channel, &r.path(&native));
    assert_eq!(
        events::binding_events_since(r.channel, 0)
            .unwrap()
            .last()
            .unwrap()
            .execution_nonce
            .as_deref(),
        Some(other.as_str())
    );
    fs::write(marker, &r.rig.ctx.execution_nonce).unwrap();
    r.start(&native, "clear");
    r.closed(&native);
}

#[test]
fn resume_signal_cannot_replace_the_clear_session_start() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let r = ClearRig::new();
    let native = uuid::Uuid::new_v4().to_string();
    r.pending(&native, r.channel, &r.path(&native));
    r.start(&native, "resume");
    r.closed(&native);
}

#[test]
fn clear_start_without_pending_or_stop_without_clear_start_sends_no_keys() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    for only_start in [true, false] {
        let r = ClearRig::new();
        let native = uuid::Uuid::new_v4().to_string();
        if only_start {
            r.start(&native, "clear");
        } else {
            r.pending(&native, r.channel, &r.path(&native));
            note_hook(
                "claude",
                &HookEventKind::Stop,
                &r.rig.session,
                &json!({"session_id":native,"transcript_path":r.path(&native)}),
                Some(&r.rig.ctx),
                Some(Utc::now()),
                false,
            );
        }
        r.closed(&native);
    }
}

#[test]
fn observing_an_unloaded_fold_never_repairs_its_unfinished_log() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let r = ClearRig::new();
    let native = uuid::Uuid::new_v4().to_string();
    r.pending(&native, r.channel, &r.path(&native));
    r.start(&native, "clear");
    assert!(observe(&r.rig.session, Some(&r.path(&native))).is_some());
    let log = r
        .rig
        ._dir
        .path()
        .join(events::BINDING_EVENTS_DIR)
        .join(format!("{}.log", r.channel));
    events::forget_channel_for_tests(r.channel);
    OpenOptions::new()
        .append(true)
        .open(&log)
        .unwrap()
        .write_all(b"{unfinished")
        .unwrap();
    let bytes = fs::read(&log).unwrap();
    r.closed(&native);
    assert_eq!(
        fs::read(log).unwrap(),
        bytes,
        "readiness cannot reload, truncate or sync a writer"
    );
}

#[test]
fn old_stop_and_old_clear_cannot_authorize_the_latest_pending() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let r = ClearRig::new();
    let old = uuid::Uuid::new_v4().to_string();
    let new = uuid::Uuid::new_v4().to_string();
    r.pending(&old, r.channel, &r.path(&old));
    r.start(&old, "clear");
    r.pending(&new, r.channel, &r.path(&new));
    note_hook(
        "claude",
        &HookEventKind::Stop,
        &r.rig.session,
        &json!({"session_id":new,"transcript_path":r.path(&new)}),
        Some(&r.rig.ctx),
        Some(Utc::now()),
        false,
    );
    r.closed(&old);
    r.closed(&new);
}

#[test]
fn another_channel_or_path_pending_cannot_open_the_new_source() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    for wrong_channel in [true, false] {
        let r = ClearRig::new();
        let native = uuid::Uuid::new_v4().to_string();
        if wrong_channel {
            r.log_source(r.channel + 1);
            r.pending(&native, r.channel + 1, &r.path(&native));
        } else {
            r.pending(
                &native,
                r.channel,
                &r.path(&uuid::Uuid::new_v4().to_string()),
            );
        }
        r.start(&native, "clear");
        r.closed(&native);
    }
}

#[test]
fn pending_seq_change_invalidates_both_observed_and_reserved_proofs() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let r = Rc::new(ClearRig::new());
    let native = uuid::Uuid::new_v4().to_string();
    r.pending(&native, r.channel, &r.path(&native));
    r.start(&native, "clear");
    let proof = observe(&r.rig.session, Some(&r.path(&native))).unwrap();
    let transient = uuid::Uuid::new_v4().to_string();
    r.pending(&transient, r.channel, &r.path(&transient));
    r.pending(&native, r.channel, &r.path(&native));
    assert!(
        reserve(proof).is_none(),
        "same native/path with a newer Pending seq"
    );
    r.start(&native, "clear");
    let after = r.clone();
    let changed = Rc::new(Cell::new(false));
    let check = changed.clone();
    let same = native.clone();
    AFTER_RESERVE.with(|slot| {
        *slot.borrow_mut() = Some(Box::new(move || {
            let last = uuid::Uuid::new_v4().to_string();
            after.pending(&last, after.channel, &after.path(&last));
            after.pending(&same, after.channel, &after.path(&same));
            check.set(true);
        }))
    });
    let sent = Cell::new(0);
    assert!(matches!(
        r.run(&native, &sent),
        InputRun::Refused(InputRefusal::Unknown)
    ));
    assert!(
        changed.get(),
        "the real caller reached reserve before Pending changed"
    );
    assert_eq!(sent.get(), 0);
}

#[test]
fn clear_known_non_delivery_releases_the_certificate_and_old_output_stays_fenced() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let r = ClearRig::new();
    let native = uuid::Uuid::new_v4().to_string();
    r.pending(&native, r.channel, &r.path(&native));
    r.start(&native, "clear");
    let old = tui_prompt_dedupe::runtime_binding_for_tmux_session(&r.rig.session).unwrap();
    let reservation = reserve(observe(&r.rig.session, Some(&r.path(&native))).unwrap()).unwrap();
    assert!(reservation.current());
    reservation.not_sent();
    r.rig.assistant("late old output");
    r.rig.terminal();
    assert!(observe(&r.rig.session, Some(&r.rig.path)).is_none());
    let sent = Cell::new(0);
    assert!(matches!(r.run(&native, &sent), InputRun::Applied));
    assert_eq!(sent.get(), 1);
    assert_eq!(
        tui_prompt_dedupe::runtime_binding_for_tmux_session(&r.rig.session),
        Some(old)
    );
    super::forget_session(&r.rig.session);
    r.start(&native, "clear");
    r.closed(&native);
    assert_eq!(
        sent.get(),
        1,
        "a sent clear certificate cannot bootstrap after restart"
    );
}

#[test]
fn clear_crash_after_reservation_cannot_reuse_the_authenticated_start() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let r = ClearRig::new();
    let native = uuid::Uuid::new_v4().to_string();
    r.pending(&native, r.channel, &r.path(&native));
    r.start(&native, "clear");
    let old = tui_prompt_dedupe::runtime_binding_for_tmux_session(&r.rig.session).unwrap();
    let reservation = reserve(observe(&r.rig.session, Some(&r.path(&native))).unwrap()).unwrap();
    assert!(reservation.current());
    drop(reservation);
    super::forget_session(&r.rig.session);
    r.start(&native, "clear");
    r.closed(&native);
    assert_eq!(
        tui_prompt_dedupe::runtime_binding_for_tmux_session(&r.rig.session),
        Some(old)
    );
}

#[test]
fn old_clear_release_cannot_release_a_new_pending_on_the_same_native_source() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let r = ClearRig::new();
    let native = uuid::Uuid::new_v4().to_string();
    r.pending(&native, r.channel, &r.path(&native));
    r.start(&native, "clear");
    let first = reserve(observe(&r.rig.session, Some(&r.path(&native))).unwrap()).unwrap();
    let old = first.clear.clone().unwrap();
    first.not_sent();
    let intermediate = uuid::Uuid::new_v4().to_string();
    r.pending(&intermediate, r.channel, &r.path(&intermediate));
    r.pending(&native, r.channel, &r.path(&native));
    r.start(&native, "clear");
    let latest = reserve(observe(&r.rig.session, Some(&r.path(&native))).unwrap()).unwrap();
    assert!(latest.current());
    assert_ne!(
        old,
        latest.clear.as_ref().unwrap().clone(),
        "the later Pending has distinct evidence"
    );
    super::super::clear::release(&latest.source, Some(&old));
    drop(latest);
    super::forget_session(&r.rig.session);
    r.start(&native, "clear");
    r.closed(&native);
}

#[test]
fn authenticated_pending_after_restart_needs_no_volatile_binding_and_sends_once() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let r = ClearRig::new();
    let native = uuid::Uuid::new_v4().to_string();
    r.pending(&native, r.channel, &r.path(&native));
    r.start(&native, "clear");
    tui_prompt_dedupe::clear_tmux_runtime_binding(&r.rig.session);
    super::forget_session(&r.rig.session);
    let sent = Cell::new(0);
    assert!(matches!(r.run(&native, &sent), InputRun::Applied));
    assert_eq!(sent.get(), 1);
    assert!(tui_prompt_dedupe::runtime_binding_for_tmux_session(&r.rig.session).is_none());
    super::forget_session(&r.rig.session);
    let sent = Cell::new(0);
    let result = r.run(&native, &sent);
    assert_eq!(sent.get(), 0, "no payload or Enter for a consumed clear");
    assert!(
        matches!(result, InputRun::Refused(InputRefusal::Unproven(_))),
        "{result:?}"
    );
}

#[test]
fn a_restored_clear_cannot_use_a_transcript_end_without_the_clear_offset() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let r = ClearRig::new();
    let native = uuid::Uuid::new_v4().to_string();
    let path = r.path(&native);
    r.pending(&native, r.channel, &path);
    r.start(&native, "clear");
    tui_prompt_dedupe::clear_tmux_runtime_binding(&r.rig.session);
    super::forget_session(&r.rig.session);

    let end = json!({"type":"system","subtype":"turn_duration","sessionId":native});
    fs::write(&path, format!("{end}\n")).unwrap();
    let source = Source::current(&r.rig.session, Some(&path)).unwrap();
    assert_eq!(source.native, native);
    assert!(ledger().entries.get(&source).unwrap().clear_start);
    assert_eq!(evidence::read(&path).unwrap().end, End::Hard);
    assert!(observe(&r.rig.session, Some(&path)).is_none());
}

/// A restored clear over an init-only or absent transcript keeps its offset for the turns after it.
#[cfg(test)]
fn restored_clear(init: bool) -> (ClearRig, PathBuf, impl Fn()) {
    let r = ClearRig::new();
    let native = uuid::Uuid::new_v4().to_string();
    let path = r.path(&native);
    r.pending(&native, r.channel, &path);
    r.start(&native, "clear");
    let at = path.clone();
    let row = move |kind: &str, extra: Value| {
        let mut value = json!({"type":kind,"sessionId":native,"timestamp":Utc::now()});
        value
            .as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&at)
            .unwrap();
        writeln!(file, "{value}").unwrap();
    };
    if init {
        row("system", json!({"subtype":"init"}));
    }
    tui_prompt_dedupe::clear_tmux_runtime_binding(&r.rig.session);
    super::forget_session(&r.rig.session);
    assert!(
        observe(&r.rig.session, Some(&path)).is_some(),
        "restored open start"
    );
    let turn = move || {
        row(
            "user",
            json!({"message":{"role":"user","content":"the next question"}}),
        );
        let reply = json!({"role":"assistant","stop_reason":"end_turn","content":[{"type":"text","text":"answer"}]});
        row("assistant", json!({"message":reply}));
        row("system", json!({"subtype":"turn_duration"}));
    };
    (r, path, turn)
}

#[test]
fn a_restored_clear_admits_the_input_after_its_sent_turn_ends() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let (r, path, turn) = restored_clear(true);
    reserve(observe(&r.rig.session, Some(&path)).unwrap())
        .unwrap()
        .sent();
    turn();
    // The relay binds the new transcript once its first input is written.
    let binding = TuiRuntimeBinding {
        runtime_kind: RuntimeHandoffKind::ClaudeTui,
        output_path: path.display().to_string(),
        relay_output_path: None,
        input_fifo_path: None,
        session_id: path.file_stem().and_then(|s| s.to_str()).map(Into::into),
        last_offset: 0,
        relay_last_offset: None,
    };
    tui_prompt_dedupe::register_tmux_runtime_binding(&r.rig.session, binding);
    assert!(
        observe(&r.rig.session, Some(&path)).is_some(),
        "the sent turn ended"
    );
}

#[test]
fn a_restored_clear_admits_the_input_after_a_pane_typed_turn_ends() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    for init in [true, false] {
        let (r, path, turn) = restored_clear(init);
        turn();
        assert!(
            observe(&r.rig.session, Some(&path)).is_some(),
            "init={init}"
        );
    }
}
