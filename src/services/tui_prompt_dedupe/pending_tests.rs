use super::*;
use crate::services::agent_protocol::RuntimeHandoffKind;
use crate::services::claude_tui::hook_server::adoption_retry::{
    AdoptionHttp, DurableKind, NotDurableReason, adopt_from_hook, deferred_adoption_count,
    reset_deferred_adoptions_for_tests,
};
use crate::services::claude_tui::hook_server::retry_deferred_claude_adoptions;
use crate::services::claude_tui::source_verify::SourceRejection;
use crate::services::session_host;
use crate::services::tui_prompt_dedupe::binding_context::{
    observe_spawn_nonce_marker, tests::fixture_after_shared_test_env_lock,
};
use crate::services::tui_prompt_dedupe::binding_events::{
    APPEND_FAULT, BINDING_EVENTS_DIR, forget_channel_for_tests, pinned_source, records_strict,
    set_test_root,
};
use crate::services::tui_prompt_dedupe::{
    AFTER_CHECK, AdoptSkip, TEST_LOCK, TuiRuntimeBinding, adopt_claude_continuation_explained,
    adopt_claude_continuation_session, clear_claude_session_rotation,
    lock_claude_session_rotations_for_tests, register_launched_tmux_runtime_binding,
    register_provider_session, register_rehydrated_tmux_runtime_binding, register_tmux_channel,
    reset_state_for_tests, runtime_binding_for_tmux_session,
};
use std::fs;
use std::sync::MutexGuard;

/// Real writers on a scratch log root and spawn-marker root, with the dedupe state serialised.
/// Fields drop in order: the env is restored while `TEST_LOCK` and then the env lock are held.
struct Lane {
    root: tempfile::TempDir,
    dir: tempfile::TempDir,
    _env: (tempfile::TempDir, [crate::config::TestEnvVarGuard; 2]),
    _rotations: MutexGuard<'static, ()>,
    _state: MutexGuard<'static, ()>,
    _env_lock: crate::config::test_env_lock::SharedTestEnvLockGuard,
}

impl Lane {
    fn new() -> Self {
        // Env lock, then `TEST_LOCK`, then the env change: a test holding `TEST_LOCK` never sees
        // the runtime root, and so the source-authority key, move under it.
        let env_lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
        let state = TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let env = fixture_after_shared_test_env_lock();
        let rotations = lock_claude_session_rotations_for_tests();
        let root = tempfile::tempdir().unwrap();
        set_test_root(Some(root.path()));
        restart(0);
        let dir = tempfile::tempdir().unwrap();
        Self {
            root,
            dir,
            _env: env,
            _rotations: rotations,
            _state: state,
            _env_lock: env_lock,
        }
    }

    fn path(&self, session: &str) -> PathBuf {
        self.dir.path().join(format!("{session}.jsonl"))
    }

    fn touch(&self, session: &str) -> PathBuf {
        let path = self.path(session);
        let row = serde_json::json!({"type": "mode", "sessionId": session});
        fs::write(&path, format!("{row}\n")).unwrap();
        path
    }

    fn log(&self, channel: u64) -> PathBuf {
        self.root
            .path()
            .join(BINDING_EVENTS_DIR)
            .join(format!("{channel}.log"))
    }

    fn judge(&self, channel: u64, tmux: &str, launch: &str) -> RestoreStep {
        let launch = LaunchTranscript {
            session_id: launch.to_owned(),
            transcript: self.path(launch),
        };
        let marker = observe_spawn_nonce_marker(tmux);
        let pinned = pinned_source(channel, tmux).unwrap();
        let records = records_strict(channel);
        judge_restore(
            tmux,
            records,
            (pinned.as_ref(), None),
            &marker,
            Some(&launch),
            Path::is_file,
            observe_transcript,
        )
    }
}

impl Drop for Lane {
    fn drop(&mut self) {
        APPEND_FAULT.with(|fault| fault.set(None));
        restart(0);
        set_test_root(None);
    }
}

fn uuid() -> String {
    uuid::Uuid::new_v4().to_string()
}

/// Writes a fresh spawn-nonce marker for `tmux`, as a (re)spawn of the pane does.
fn stamp(tmux: &str) -> String {
    let nonce = uuid::Uuid::new_v4().simple().to_string();
    fs::write(session_host::session_temp_path(tmux, "spawn_nonce"), &nonce).unwrap();
    nonce
}

/// What a dcserver restart forgets: every in-memory binding and the cached log writer.
fn restart(channel: u64) {
    forget_channel_for_tests(channel);
    reset_state_for_tests();
    reset_deferred_adoptions_for_tests();
}

fn claude(path: &Path, session: &str) -> TuiRuntimeBinding {
    TuiRuntimeBinding {
        runtime_kind: RuntimeHandoffKind::ClaudeTui,
        output_path: path.display().to_string(),
        relay_output_path: None,
        input_fifo_path: None,
        session_id: Some(session.to_owned()),
        last_offset: 0,
        relay_last_offset: None,
    }
}

fn clear(transcript: &Path) -> HookSignal {
    let payload = serde_json::json!({ "source": "clear", "transcript_path": transcript });
    HookSignal::from_payload("session_start", &payload)
}

/// A /clear SessionStart whose relay publish time is `secs` past a fixed epoch.
fn clear_at(transcript: &Path, secs: i64) -> HookSignal {
    let published_at = chrono::DateTime::from_timestamp(1_800_000_000 + secs, 0);
    HookSignal {
        published_at,
        ..clear(transcript)
    }
}

/// A prompt whose relay publish time is `secs` past the same epoch as `clear_at`.
fn prompt_at(transcript: &Path, secs: i64) -> HookSignal {
    let payload = serde_json::json!({ "transcript_path": transcript });
    HookSignal {
        published_at: chrono::DateTime::from_timestamp(1_800_000_000 + secs, 0),
        ..HookSignal::from_payload("user_prompt_submit", &payload)
    }
}

/// Launch A, then a /clear to B before B's transcript exists; the log ends in Pending{B}.
fn launch_then_clear(lane: &Lane, channel: u64, tmux: &str, a_exists: bool) -> (String, String) {
    let (a, b) = (uuid(), uuid());
    if a_exists {
        lane.touch(&a);
    }
    register_tmux_channel(tmux, channel);
    register_provider_session("claude", &a, tmux);
    register_launched_tmux_runtime_binding(tmux, claude(&lane.path(&a), &a));
    let adopted = adopt_claude_continuation_session(&a, &b, &clear(&lane.path(&b)));
    assert!(
        adopted.unwrap().is_none(),
        "B is not adopted before its transcript exists"
    );
    let records = records_strict(channel).unwrap().unwrap();
    assert!(matches!(
        records.last().unwrap().new,
        BindingTarget::Pending { .. }
    ));
    (a, b)
}

/// The restore a rehydrate pass runs for the pane, registering what it judged.
fn restore(channel: u64, tmux: &str, launch: &str, launch_path: &Path) -> PendingRestore {
    let launch = LaunchTranscript {
        session_id: launch.to_owned(),
        transcript: launch_path.to_path_buf(),
    };
    let bind = |session: &str, path: &Path| claude(path, session);
    restore_claude_pane(tmux, channel, Some(launch), bind).expect("the pane is judged")
}

fn seed(step: RestoreStep) -> LaunchSeed {
    match step {
        RestoreStep::SeedAfterLaunch(seed) => seed,
        other => panic!("expected a launch seed, got {other:?}"),
    }
}

fn exact(step: RestoreStep) -> ExactBinding {
    match step {
        RestoreStep::PublishExact(exact) => exact,
        other => panic!("expected an exact publish, got {other:?}"),
    }
}

const REGISTERED: Registration = Registration {
    binding: true,
    command_alias: true,
    persisted: Some(Persisted::Logged),
};

#[test]
fn torn_tail_is_not_corruption() {
    let lane = Lane::new();
    let (channel, tmux) = (7_503, "p2b-torn");
    stamp(tmux);
    let (a, b) = launch_then_clear(&lane, channel, tmux, true);
    restart(channel);
    let mut log = fs::OpenOptions::new()
        .append(true)
        .open(lane.log(channel))
        .unwrap();
    std::io::Write::write_all(&mut log, b"{\"seq\":3,\"chan").unwrap();

    assert_eq!(records_strict(channel).unwrap().unwrap().len(), 2);
    assert_eq!(seed(lane.judge(channel, tmux, &a)).payload_session_id, b);
}

#[test]
fn resolved_pending_restores_exactly_that_session_on_the_next_restart() {
    let lane = Lane::new();
    let resolve = |channel: u64, tmux: &str, respawn: bool| {
        stamp(tmux);
        let (a, b) = launch_then_clear(&lane, channel, tmux, false);
        restart(channel);
        if respawn {
            stamp(tmux);
        }
        let b_path = lane.touch(&b);
        assert!(register_rehydrated_tmux_runtime_binding(
            "claude",
            tmux,
            channel,
            claude(&b_path, &b)
        ));
        let records = records_strict(channel).unwrap().unwrap();
        assert!(matches!(
            records[2].new,
            BindingTarget::Resolved { pending_seq: 2, .. }
        ));
        restart(channel);
        (a, b)
    };

    let (channel, tmux) = (7_508, "p2b-resolved");
    let (a, b) = resolve(channel, tmux, false);
    let exact = exact(lane.judge(channel, tmux, &a));
    assert_eq!(
        (exact.session_id.as_str(), exact.transcript.clone()),
        (b.as_str(), lane.path(&b)),
        "Resolved B restores B"
    );
    assert_eq!(exact.launch_session_id, a);
    let bound = exact.outcome(REGISTERED);
    assert_eq!(
        bound,
        PendingRestore::BoundFromLedger {
            pending_seq: 2,
            exact_wait: None
        }
    );
    fs::remove_file(lane.path(&b)).unwrap();
    let waiting = self::exact(lane.judge(channel, tmux, &a)).outcome(REGISTERED);
    let wait = ExactPathWait {
        session_id: b.clone(),
        transcript: lane.path(&b),
    };
    let expected = PendingRestore::BoundFromLedger {
        pending_seq: 2,
        exact_wait: Some(wait),
    };
    assert_eq!(waiting, expected, "a missing Resolved B waits for B");
    assert!(!waiting.memo(), "and is judged again");
    lane.touch(&b);
    let back = self::exact(lane.judge(channel, tmux, &a)).outcome(REGISTERED);
    assert_eq!(back, bound, "B comes back without a new log record");

    let (channel, tmux) = (7_509, "p2b-resolved-respawn");
    let (a, _) = resolve(channel, tmux, true);
    let skip = RestoreStep::Finished(PendingRestore::NotEligible(NotEligible::NonceMismatch));
    assert_eq!(
        lane.judge(channel, tmux, &a),
        skip,
        "a Resolved from another execution is not restored"
    );
}

/// A pane launched on an existing A, bound and logging to `channel`.
fn launched(lane: &Lane, channel: u64, tmux: &str) -> String {
    let a = uuid();
    lane.touch(&a);
    stamp(tmux);
    register_tmux_channel(tmux, channel);
    register_provider_session("claude", &a, tmux);
    register_launched_tmux_runtime_binding(tmux, claude(&lane.path(&a), &a));
    a
}

fn bound_session(tmux: &str) -> Option<String> {
    runtime_binding_for_tmux_session(tmux).and_then(|b| b.session_id)
}

#[test]
fn a_waiting_pending_stays_queued_when_the_candidate_behind_it_is_refused() {
    let lane = Lane::new();
    let (channel, tmux) = (7_519, "p2b-yield");
    let a = launched(&lane, channel, tmux);
    let (h, b, c) = (uuid(), uuid(), uuid());
    register_provider_session("claude", &h, tmux);
    let pending = AdoptionHttp::Durable(DurableKind::Pending);
    assert_eq!(adopt_from_hook(&a, &b, &clear(&lane.path(&b))), pending);
    lane.touch(&c);
    APPEND_FAULT.with(|fault| fault.set(Some("write")));
    let refused = adopt_from_hook(&h, &c, &clear(&lane.path(&c)));
    APPEND_FAULT.with(|fault| fault.set(None));
    assert_eq!(refused, AdoptionHttp::NotDurable(NotDurableReason::Append));
    assert_eq!(deferred_adoption_count(), 2, "C waits behind B");

    // C's command now names another pane, so the poll refuses C; B keeps its place.
    register_provider_session("claude", &h, "p2b-yield-elsewhere");
    retry_deferred_claude_adoptions();
    assert_eq!(deferred_adoption_count(), 1, "B stays queued");
    lane.touch(&b);
    retry_deferred_claude_adoptions();
    let records = records_strict(channel).unwrap().unwrap();
    let last = &records.last().unwrap().new;
    assert!(
        matches!(last, BindingTarget::Resolved { source, .. } if source.session_id == b),
        "B resolved: {last:?}"
    );
    assert_eq!(bound_session(tmux), Some(b));
}

/// Continuation adoption follows the payload's own transcript once the Claude source check passes.
/// Transcripts live under `<home>/projects/<project>/<session>.jsonl`, as Claude writes them.
mod verified_adoption {
    use super::*;
    use crate::services::tui_o::shadow::capture::file_identity;
    use crate::services::tui_prompt_dedupe::binding_events::{SourceId, binding_events_since};

    fn first_row(session: &str) -> String {
        format!(
            "{}\n",
            serde_json::json!({"type": "mode", "sessionId": session})
        )
    }

    /// `<home>/projects/<project>/<session>.jsonl`, written with `body` when it is given.
    fn at(home: &Path, project: &str, session: &str, body: Option<&str>) -> PathBuf {
        let path = home
            .join("projects")
            .join(project)
            .join(format!("{session}.jsonl"));
        if let Some(body) = body {
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, body).unwrap();
        }
        path
    }

    fn signal(event: &str, source: Option<&str>, transcript: Option<&Path>) -> HookSignal {
        let payload = serde_json::json!({ "source": source, "transcript_path": transcript });
        HookSignal::from_payload(event, &payload)
    }

    fn stop(transcript: &Path) -> HookSignal {
        signal("stop", None, Some(transcript))
    }

    /// A launched pane bound to `a_path`, logging to `channel` under a fresh spawn nonce.
    fn pane(channel: u64, tmux: &str, a: &str, a_path: &Path) {
        stamp(tmux);
        register_tmux_channel(tmux, channel);
        register_provider_session("claude", a, tmux);
        register_launched_tmux_runtime_binding(tmux, claude(a_path, a));
    }

    fn adopt(a: &str, b: &str, hook: &HookSignal) -> (Option<(String, String)>, Option<AdoptSkip>) {
        adopt_claude_continuation_explained(a, b, hook).expect("binding event persisted")
    }

    fn log(channel: u64) -> Vec<BindingEvent> {
        binding_events_since(channel, 0).unwrap()
    }

    fn last(channel: u64) -> BindingTarget {
        log(channel).pop().unwrap().new
    }

    fn bound(tmux: &str) -> TuiRuntimeBinding {
        runtime_binding_for_tmux_session(tmux).unwrap()
    }

    /// Whether the log pins the pane's current binding to a file identity.
    fn pinned(channel: u64, tmux: &str) -> bool {
        let binding = bound(tmux);
        let session = binding.session_id.unwrap_or_default();
        let pin = pinned_source(channel, tmux).unwrap();
        pin.is_some_and(|pin| {
            pin.session_id == session && pin.path == Path::new(&binding.output_path)
        })
    }

    fn source(session: &str, path: &Path) -> SourceId {
        let (dev, ino) =
            file_identity(&crate::services::tui_o::shadow::capture::stat::path(path).unwrap());
        let (session_id, path) = (session.to_owned(), path.to_path_buf());
        SourceId {
            session_id,
            path,
            dev,
            ino,
        }
    }

    fn rejected(channel: u64) -> Option<String> {
        match last(channel) {
            BindingTarget::Rejected { reason, .. } => Some(reason),
            _ => None,
        }
    }

    /// Writes a new file with `body` and renames it over `path`, so the path names another inode.
    fn replace(path: &Path, body: &str) {
        let replacement = path.with_extension("tmp");
        fs::write(&replacement, body).unwrap();
        fs::rename(&replacement, path).unwrap();
    }

    #[test]
    fn a_payload_transcript_that_fails_the_check_is_refused_and_audited() {
        let _lane = Lane::new();
        let home = tempfile::tempdir().unwrap();
        let other_home = tempfile::tempdir().unwrap();
        for (index, case) in ["subagent", "foreign first record", "other root", "no path"]
            .into_iter()
            .enumerate()
        {
            let (channel, tmux) = (7_610 + index as u64, format!("n2a-refused-{index}"));
            let (a, b) = (uuid(), uuid());
            let a_path = at(home.path(), "-work-a", &a, Some(&first_row(&a)));
            pane(channel, &tmux, &a, &a_path);
            // Next to A so the pre-check `parent + id` rule would have adopted it.
            let sibling = at(home.path(), "-work-a", &b, Some(&first_row(&b)));
            let (payload, want, reason) = match case {
                "subagent" => {
                    let child = a_path.with_extension("").join("subagents/agent-x.jsonl");
                    fs::create_dir_all(child.parent().unwrap()).unwrap();
                    fs::write(&child, first_row(&b)).unwrap();
                    let why = SourceRejection::NotTopLevelTranscript;
                    (
                        Some(child),
                        AdoptSkip::SourceRejected(why),
                        Some("not_top_level_transcript"),
                    )
                }
                "foreign first record" => {
                    fs::write(&sibling, first_row(&uuid())).unwrap();
                    let why = SourceRejection::FirstRecordMismatch;
                    (
                        Some(sibling),
                        AdoptSkip::SourceRejected(why),
                        Some("first_record_mismatch"),
                    )
                }
                "other root" => {
                    let elsewhere = at(other_home.path(), "-work-a", &b, Some(&first_row(&b)));
                    let why = SourceRejection::NotTopLevelTranscript;
                    (
                        Some(elsewhere),
                        AdoptSkip::SourceRejected(why),
                        Some("not_top_level_transcript"),
                    )
                }
                _ => (None, AdoptSkip::PayloadPathMissing, None),
            };
            let records = log(channel).len();

            let result = adopt(&a, &b, &signal("stop", None, payload.as_deref()));

            assert_eq!(result, (None, Some(want)), "{case}");
            assert_eq!(
                bound(&tmux).output_path,
                a_path.display().to_string(),
                "{case}"
            );
            assert_eq!(
                log(channel).len(),
                records + usize::from(reason.is_some()),
                "{case}"
            );
            assert_eq!(rejected(channel).as_deref(), reason, "{case}");
        }
    }

    fn judge_at(channel: u64, tmux: &str, a: &str, a_path: &Path) -> RestoreStep {
        let launch = LaunchTranscript {
            session_id: a.to_owned(),
            transcript: a_path.to_path_buf(),
        };
        let (records, marker) = (records_strict(channel), observe_spawn_nonce_marker(tmux));
        let pinned = pinned_source(channel, tmux).unwrap();
        judge_restore(
            tmux,
            records,
            (pinned.as_ref(), None),
            &marker,
            Some(&launch),
            Path::is_file,
            observe_transcript,
        )
    }

    /// Makes `path` unopenable, or openable again, while a stat of it still succeeds.
    fn readable(path: &Path, readable: bool) {
        use std::os::unix::fs::PermissionsExt;
        let mode = if readable { 0o644 } else { 0o000 };
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    }

    type Hook = std::rc::Rc<dyn Fn() -> AdoptionHttp>;

    /// Runs `hook` at the restore's check-to-record seam; the slot holds its answer, or `None` when
    /// the restore's authority held it off and it runs after the restore, as a waiting hook does.
    fn hook_at_restore_seam(
        hook: Hook,
    ) -> std::rc::Rc<std::cell::RefCell<Option<Option<AdoptionHttp>>>> {
        let slot = std::rc::Rc::new(std::cell::RefCell::new(None));
        let seam_slot = slot.clone();
        let seam = move || {
            let mut answer = None;
            let held_off =
                session_host::source_authority_contention_key_for_tests(|| answer = Some(hook()));
            *seam_slot.borrow_mut() = Some(answer.filter(|_| held_off.is_none()));
        };
        AFTER_CHECK.with_borrow_mut(|after| *after = Some(Box::new(seam)));
        slot
    }

    #[test]
    fn nested_source_authority_contention() {
        use crate::services::session_host::{
            SOURCE_AUTHORITY_CONTENDED, source_authority_contention_key_for_tests as observe,
            with_session_temp_source_authority,
        };
        use crate::test_support::wait::{WAIT_CAP, join_within, recv_within};
        use std::cell::Cell;
        use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
        use std::rc::Rc;
        use std::sync::mpsc;

        let key = uuid();
        let held = key.clone();
        let (ready, started) = mpsc::channel();
        let (release, released) = mpsc::channel();
        let holder = std::thread::spawn(move || {
            with_session_temp_source_authority(&held, || {
                ready.send(()).unwrap();
                released.recv_timeout(WAIT_CAP)
            })
        });

        let calls = Rc::new(Cell::new(0));
        let counted = calls.clone();
        let mut entered = 0;
        let previous = SOURCE_AUTHORITY_CONTENDED.take();
        let result = catch_unwind(AssertUnwindSafe(|| {
            recv_within(&started, WAIT_CAP);
            observe(|| {
                let mut acquire = || with_session_temp_source_authority(&key, || entered += 1);
                assert_eq!(observe(&mut acquire).as_deref(), Some(key.as_str()));
                let other =
                    catch_unwind(|| observe(|| resume_unwind(Box::new("other")))).unwrap_err();
                assert_eq!(other.downcast_ref::<&str>(), Some(&"other"));
                assert_eq!(observe(|| {}), None);
                SOURCE_AUTHORITY_CONTENDED.set(Some(Box::new(move || {
                    counted.set(counted.get() + 1);
                    release.send(()).unwrap();
                })));
                acquire();
            })
        }));
        let consumed = SOURCE_AUTHORITY_CONTENDED.replace(previous).is_none();
        let released = join_within(holder, WAIT_CAP);

        let observed = result.unwrap_or_else(|payload| resume_unwind(payload));
        assert_eq!(observed.as_deref(), Some(key.as_str()));
        assert_eq!(entered, 0);
        assert_eq!(calls.get(), 1);
        assert!(consumed);
        assert_eq!(released, Ok(()));
        assert!(with_session_temp_source_authority(&key, || true));
    }

    /// The pane's bound source, its pin and its log's current all name `session`'s `path`, and no
    /// record after `since` names `left` again.
    fn settled_on(
        channel: u64,
        tmux: &str,
        (session, path): (&str, &Path),
        left: &str,
        since: u64,
    ) {
        let binding = bound(tmux);
        assert_eq!(binding.session_id.as_deref(), Some(session));
        assert_eq!(binding.output_path, path.display().to_string());
        forget_channel_for_tests(channel);
        assert_eq!(
            pinned_source(channel, tmux).unwrap(),
            Some(source(session, path))
        );
        let records = log(channel);
        let current = records.iter().rev().find_map(|r| match &r.new {
            BindingTarget::Source(s) | BindingTarget::Resolved { source: s, .. } => Some(s),
            _ => None,
        });
        assert_eq!(current.map(|s| s.session_id.as_str()), Some(session));
        let back = records.iter().filter(|r| r.seq > since).any(|r| {
            matches!(&r.new, BindingTarget::Source(s) | BindingTarget::Resolved { source: s, .. } if s.session_id == left)
        });
        assert!(!back, "nothing re-registers {left} after the adoption");
    }

    #[test]
    fn a_hook_adopting_c_while_the_restore_rechecks_b_keeps_c_after_polls_and_a_restart() {
        let _lane = Lane::new();
        let home = tempfile::tempdir().unwrap();
        let (channel, tmux, a, b, c) = (7_790, "n2a-restore-hook-race", uuid(), uuid(), uuid());
        let a_path = at(home.path(), "-work-a", &a, None);
        pane(channel, tmux, &a, &a_path);
        let b_path = at(home.path(), "-work-a", &b, None);
        let clear_b = signal("session_start", Some("clear"), Some(&b_path));
        assert_eq!(adopt(&a, &b, &clear_b), (None, None));
        at(home.path(), "-work-a", &b, Some(&first_row(&b)));
        // The first poll resolves B; the next one judges B again from the log's new seq.
        let first = restore(channel, tmux, &a, &a_path);
        assert!(
            matches!(
                first,
                PendingRestore::BoundFromLedger {
                    exact_wait: None,
                    ..
                }
            ),
            "{first:?}"
        );
        let resolved = log(channel).pop().unwrap().seq;
        let older = std::time::SystemTime::now() - std::time::Duration::from_secs(60);
        fs::File::options()
            .write(true)
            .open(&b_path)
            .unwrap()
            .set_modified(older)
            .unwrap();
        let c_path = at(home.path(), "-work-a", &c, Some(&first_row(&c)));
        let clear_c = signal("session_start", Some("clear"), Some(&c_path));
        let (ha, hc) = (a.clone(), c.clone());
        let hook: Hook = std::rc::Rc::new(move || adopt_from_hook(&ha, &hc, &clear_c));
        let seam = hook_at_restore_seam(hook.clone());

        restore(channel, tmux, &a, &a_path);
        let answer = seam
            .borrow_mut()
            .take()
            .expect("the restore reached its record");
        let answer = answer.unwrap_or_else(|| hook());
        assert_eq!(answer, AdoptionHttp::Durable(DurableKind::Adopted));
        settled_on(channel, tmux, (&c, &c_path), &b, resolved);

        let polled = restore(channel, tmux, &a, &a_path);
        assert!(
            matches!(
                polled,
                PendingRestore::BoundFromLedger {
                    exact_wait: None,
                    ..
                }
            ),
            "{polled:?}"
        );
        settled_on(channel, tmux, (&c, &c_path), &b, resolved);

        restart(channel);
        let restarted = restore(channel, tmux, &a, &a_path);
        assert!(
            matches!(
                restarted,
                PendingRestore::BoundFromLedger {
                    exact_wait: None,
                    ..
                }
            ),
            "{restarted:?}"
        );
        settled_on(channel, tmux, (&c, &c_path), &b, resolved);
    }
}

/// While the pane waits on its `/clear` successor, a hook naming a headless SDK transcript in the
/// same project dir is refused at the source check; the successor still binds once written.
#[test]
fn a_hook_naming_a_headless_sdk_transcript_never_becomes_the_pane_source() {
    let lane = Lane::new();
    let (channel, tmux) = (7_633, "headless-hook");
    let (a, b) = launch_then_clear(&lane, channel, tmux, true);
    // An SDK prompt can push the first entrypoint past the probe bound; that file fails closed too.
    let long_prompt = serde_json::json!({"type": "attachment", "content": "x".repeat(1 << 20)});
    for (at, prefix) in [(20, String::new()), (22, format!("{long_prompt}\n"))] {
        let sdk = uuid();
        let sdk_path = lane.path(&sdk);
        let queued = serde_json::json!({"type": "queue-operation", "sessionId": sdk});
        let prompt = serde_json::json!({"type": "user", "sessionId": sdk, "entrypoint": "sdk-cli"});
        fs::write(&sdk_path, format!("{queued}\n{prefix}{prompt}\n")).unwrap();

        let refused =
            adopt_claude_continuation_explained(&a, &sdk, &prompt_at(&sdk_path, at)).unwrap();

        let not_tui = AdoptSkip::SourceRejected(SourceRejection::NotTuiTranscript);
        assert_eq!(refused, (None, Some(not_tui)));
        let bound = runtime_binding_for_tmux_session(tmux).unwrap();
        assert_eq!(bound.output_path, lane.path(&a).display().to_string());
        let records = records_strict(channel).unwrap().unwrap();
        assert!(
            !records
                .iter()
                .any(|r| matches!(&r.new, BindingTarget::Source(s) if s.session_id == sdk)),
            "the headless session is never logged as the pane's source"
        );
    }
    let b_path = lane.touch(&b);
    let adopted = adopt_claude_continuation_session(&a, &b, &prompt_at(&b_path, 30)).unwrap();
    assert_eq!(
        adopted,
        Some((tmux.to_owned(), b_path.display().to_string()))
    );
}

#[path = "pending_history_tests.rs"]
mod history;

#[cfg(unix)]
#[path = "pending_renumber_tests.rs"]
mod renumber;
