use crate::services::discord::turn_presence::activity::observation_hook_test_support::{
    ReadTrace, ReadyPane,
};
use crate::services::discord::turn_presence::activity::tests::{
    BindingRoot, CHANNEL, Overtaken, Probe, SESSION, bound, claude, codex, codex_probe,
    compact_fixture, end, event, installed, prompt, publish, record, settled_reason,
    strict_reading, summary, write,
};
use crate::services::discord::turn_presence::activity::unbound::live::fixture_tests::Rig;
use crate::services::discord::turn_presence::activity::{
    Activity, CHUNK_BUDGET, LivePorts, MAX_TRANSCRIPT_BYTES, Outcome, Ports, Reading,
    STALE_OPEN_AFTER, Target, WATCHES, activity_now, judge, lock, reading_now, tail,
};
use crate::services::provider::ProviderKind;
use crate::services::provider::session_probe::SessionLiveness;
use crate::services::tui_o::shadow::ShadowProvider;
use crate::services::tui_o::shadow::binding_reader::source_id_for;
use crate::services::tui_o::writer::binding::{BindingRecord, BindingTarget};
use poise::serenity_prelude::ChannelId;
use serde_json::json;
use std::io::Write;
use std::path::Path;
use std::sync::{Arc, atomic::Ordering, mpsc};
use std::time::{Duration, Instant, SystemTime};

#[test]
fn compact_summary_idle_tail_preserves_closed_activity() {
    let rows = compact_fixture();
    {
        let root = tempfile::tempdir().unwrap();
        let (probe, path) = claude(root.path(), &rows[..3]);
        assert_eq!(probe.settle(), (Activity::Idle, "closed"));
        write(&path, &rows[3..]);
        assert_eq!(probe.settle(), (Activity::Idle, "closed"));
        probe.age(STALE_OPEN_AFTER + Duration::from_secs(1));
        assert_eq!(probe.settle(), (Activity::Idle, "closed"));
        write(&path, &[prompt("real-input-after-compaction")]);
        assert_eq!(probe.settle(), (Activity::Busy, "open"));
        write(&path, &[end()]);
        assert_eq!(probe.settle(), (Activity::Idle, "closed"));
    }
    {
        let root = tempfile::tempdir().unwrap();
        let (probe, _) = claude(root.path(), &rows);
        assert_eq!(probe.settle(), (Activity::Idle, "closed"));
    }
    {
        let root = tempfile::tempdir().unwrap();
        let (probe, path) = claude(root.path(), &rows[..1]);
        assert_eq!(probe.settle(), (Activity::Busy, "open"));
        write(&path, &rows[3..]);
        assert_eq!(probe.settle(), (Activity::Busy, "open"));
        write(&path, &rows[1..3]);
        assert_eq!(probe.settle(), (Activity::Idle, "closed"));
    }
}

#[test]
fn every_observation_maps_to_its_activity_and_reason() {
    use Activity::{Busy, Idle, Unknown};
    let root = tempfile::tempdir().unwrap();
    let dir = |name: &str| {
        let dir = root.path().join(name);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    };
    let mut observed = Vec::new();
    let mut note =
        |name: &'static str, answer: (Activity, &'static str)| observed.push((name, answer));

    let (probe, _) = claude(&dir("none"), &[]);
    for (name, target, present) in [
        ("no watcher, no session", Target::Unbound(None), true),
        (
            "no watcher, session gone",
            Target::Unbound(Some("gone".into())),
            false,
        ),
        (
            "no watcher, session live",
            Target::Unbound(Some("live".into())),
            true,
        ),
    ] {
        let probe = Probe {
            target,
            ..Probe::new(ShadowProvider::Claude, Vec::new())
        };
        probe.fake.present.store(present, Ordering::SeqCst);
        note(name, probe.settle());
    }
    *lock(&probe.fake.seq) = Err("log unreadable".into());
    note("seq unreadable", probe.settle());

    let (probe, _) = claude(&dir("events"), &[prompt("a")]);
    *lock(&probe.fake.events) = Err("log unreadable".into());
    note("events unreadable", probe.settle());

    let pending = BindingTarget::Pending {
        payload_session_id: "parent".into(),
        payload_transcript_path: root.path().join("later.jsonl"),
    };
    let probe = Probe::new(
        ShadowProvider::Claude,
        vec![event(1, SESSION, ShadowProvider::Claude, record(pending))],
    );
    note("pending", probe.settle());

    for (name, ready, provider) in [
        ("no source, ready", true, ShadowProvider::Claude),
        ("no source, not ready", false, ShadowProvider::Claude),
        ("codex no source", true, ShadowProvider::Codex),
    ] {
        let probe = Probe::new(provider, Vec::new());
        probe.fake.ready.store(ready, Ordering::SeqCst);
        note(name, probe.settle());
    }
    let (probe, path) = claude(&dir("missing"), &[]);
    std::fs::remove_file(&path).unwrap();
    note("bound file missing, ready pane", probe.settle());

    let (probe, _) = claude(&dir("closed"), &[prompt("a"), end()]);
    note("closed", probe.settle());
    let (probe, _) = claude(&dir("open"), &[prompt("a")]);
    note("open", probe.settle());
    probe.age(STALE_OPEN_AFTER + Duration::from_secs(1));
    note("stale open, pane idle", probe.ask());
    probe.fake.busy.store(true, Ordering::SeqCst);
    note("stale open, pane busy", probe.ask());
    let (probe, _) = codex_probe(&dir("codex-open"), &[codex("task_started", "A")]);
    note("codex open", probe.settle());
    probe.age(STALE_OPEN_AFTER + Duration::from_secs(1));
    probe.fake.busy.store(true, Ordering::SeqCst);
    note("codex stale open", probe.ask());

    let (probe, _) = claude(&dir("meta"), &[summary()]);
    note("metadata only, ready", probe.settle());
    probe.fake.ready.store(false, Ordering::SeqCst);
    note("metadata only, not ready", probe.ask());
    let (probe, path) = claude(&dir("meta-open"), &[summary()]);
    note("metadata, ready", probe.settle());
    write(&path, &[prompt("a")]);
    note("metadata then open", probe.ask());
    let anonymous = json!({"type":"assistant","apiBlockIndex":0,
        "message":{"id":"m","content":[{"type":"text","text":"hi"}]}});
    let (probe, _) = claude(&dir("anonymous"), &[anonymous]);
    note("evidence without a boundary", probe.settle());
    let (probe, _) = codex_probe(&dir("codex-meta"), &[]);
    note("codex metadata only", probe.settle());

    let (probe, path) = claude(&dir("large"), &[]);
    std::fs::File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_len(MAX_TRANSCRIPT_BYTES + 1)
        .unwrap();
    note("too large", probe.settle());
    let (probe, path) = claude(&dir("broken"), &[prompt("a")]);
    writeln!(
        std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap(),
        "{{\"type\":\"user\""
    )
    .unwrap();
    note("broken json", probe.settle());

    #[rustfmt::skip]
    let expected = [
        ("no watcher, no session", (Unknown, "session_identity_unresolved")),
        ("no watcher, session gone", (Unknown, "session_identity_unresolved")),
        ("no watcher, session live", (Unknown, "watcher_unbound")),
        ("seq unreadable", (Unknown, "binding_unreadable")),
        ("events unreadable", (Unknown, "binding_unreadable")),
        ("pending", (Unknown, "binding_pending")),
        ("no source, ready", (Idle, "no_turn_evidence_ready")),
        ("no source, not ready", (Unknown, "no_turn_evidence")),
        ("codex no source", (Unknown, "no_turn_evidence")),
        ("bound file missing, ready pane", (Unknown, "binding_unreadable")),
        ("closed", (Idle, "closed")),
        ("open", (Busy, "open")),
        ("stale open, pane idle", (Unknown, "open_without_progress")),
        ("stale open, pane busy", (Busy, "open_activity_busy")),
        ("codex open", (Busy, "open")),
        ("codex stale open", (Unknown, "open_without_progress")),
        ("metadata only, ready", (Idle, "no_turn_evidence_ready")),
        ("metadata only, not ready", (Unknown, "no_turn_evidence")),
        ("metadata, ready", (Idle, "no_turn_evidence_ready")),
        ("metadata then open", (Busy, "open")),
        ("evidence without a boundary", (Unknown, "no_turn_boundary")),
        ("codex metadata only", (Unknown, "no_turn_evidence")),
        ("too large", (Unknown, "catching_up")),
        ("broken json", (Unknown, "facts_halted")),
    ];
    assert_eq!(observed, expected);
}

#[test]
fn a_rebuilt_open_turn_takes_its_age_from_the_file() {
    let root = tempfile::tempdir().unwrap();
    let (probe, path) = claude(root.path(), &[prompt("a")]);
    let old = SystemTime::now() - STALE_OPEN_AFTER - Duration::from_secs(60);
    std::fs::File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_modified(old)
        .unwrap();
    assert_eq!(probe.settle(), (Activity::Unknown, "open_without_progress"));
    write(
        &path,
        &[json!({"type":"assistant","uuid":"b","apiBlockIndex":0,
        "message":{"id":"m","content":[{"type":"text","text":"still going"}]}})],
    );
    assert_eq!(probe.ask(), (Activity::Busy, "open"));
}

#[test]
fn bytes_past_the_chunk_budget_read_catching_up_before_any_judgment() {
    let root = tempfile::tempdir().unwrap();
    let big = json!({"type":"summary","summary":"x".repeat(CHUNK_BUDGET as usize + 1024)});
    let (probe, path) = claude(root.path(), &[summary()]);
    assert_eq!(probe.settle(), (Activity::Idle, "no_turn_evidence_ready"));
    write(&path, std::slice::from_ref(&big));
    assert_eq!(probe.ask(), (Activity::Unknown, "catching_up"));
    assert_eq!(probe.ask(), (Activity::Idle, "no_turn_evidence_ready"));
    write(&path, &[prompt("a"), big]);
    assert_eq!(probe.ask(), (Activity::Unknown, "catching_up"));
    assert_eq!(probe.ask(), (Activity::Busy, "open"));
    assert_eq!(probe.counts(), (1, 1), "reading on never rebuilds");
}

#[test]
fn presence_requires_live_host_without_changing_existing_open_or_closed_judgments() {
    let root = tempfile::tempdir().unwrap();
    for provider in [ShadowProvider::Claude, ShadowProvider::Codex] {
        let dir = root.path().join(format!("{provider:?}"));
        std::fs::create_dir_all(&dir).unwrap();
        let (open, _) = match provider {
            ShadowProvider::Claude => claude(&dir.join("open"), &[prompt("A")]),
            ShadowProvider::Codex => codex_probe(&dir, &[codex("task_started", "A")]),
        };
        assert_eq!(open.settle(), (Activity::Busy, "open"));
        assert_eq!(open.ask_presence(), (Activity::Busy, "open"));
        let closed_dir = dir.join("closed");
        std::fs::create_dir_all(&closed_dir).unwrap();
        let (closed, _) = match provider {
            ShadowProvider::Claude => claude(&closed_dir, &[prompt("A"), end()]),
            ShadowProvider::Codex => codex_probe(
                &closed_dir,
                &[codex("task_started", "A"), codex("task_complete", "A")],
            ),
        };
        assert_eq!(closed.settle(), (Activity::Idle, "closed"));
        for (liveness, reason) in [
            (SessionLiveness::Missing, "host_dead"),
            (SessionLiveness::ProbeFailed, "host_probe_failed"),
            (SessionLiveness::Unknown, "host_unobservable"),
        ] {
            *lock(&open.fake.liveness) = liveness;
            *lock(&closed.fake.liveness) = liveness;
            assert_eq!(open.ask_presence(), (Activity::Unknown, reason));
            assert_eq!(closed.ask_presence(), (Activity::Unknown, reason));
            assert_eq!(open.ask(), (Activity::Busy, "open"));
            assert_eq!(closed.ask(), (Activity::Idle, "closed"));
        }
        *lock(&open.fake.liveness) = SessionLiveness::Alive;
        assert_eq!(open.ask_presence(), (Activity::Busy, "open"));
    }
}

#[test]
fn presence_keeps_codex_parent_busy_until_its_own_closer() {
    let root = tempfile::tempdir().unwrap();
    let (probe, path) = codex_probe(root.path(), &[codex("task_started", "A")]);
    assert_eq!(probe.settle(), (Activity::Busy, "open"));
    for kind in ["task_complete", "turn_aborted"] {
        write(&path, &[codex(kind, "B")]);
        assert_eq!(probe.ask_presence(), (Activity::Busy, "open"), "{kind}");
    }
    write(&path, &[codex("task_complete", "A")]);
    assert_eq!(probe.ask_presence(), (Activity::Idle, "closed"));
}

#[test]
fn presence_host_read_overtaken_by_a_poll_or_rebind_answers_unknown() {
    let root = tempfile::tempdir().unwrap();
    for case in ["closed", "rebound", "backlog", "unreadable"] {
        let (probe, path) = claude(&root.path().join(case), &[prompt("A")]);
        assert_eq!(probe.settle(), (Activity::Busy, "open"));
        let (started, entered) = mpsc::channel();
        let (release, released) = mpsc::channel();
        let (finished, completion) = mpsc::channel();
        let (overtook, overtaking) = mpsc::channel();
        *lock(&probe.fake.host_pause) = Some((started, released));
        let (later, paused) = std::thread::scope(|scope| {
            let release = release;
            scope.spawn(|| finished.send(probe.ask_presence()).unwrap());
            entered.recv_timeout(Duration::from_secs(5)).unwrap();
            let expected = match case {
                "closed" => {
                    write(&path, &[end()]);
                    (Activity::Idle, "closed")
                }
                "rebound" => {
                    *lock(&probe.fake.seq) = Ok(9);
                    (Activity::Unknown, "catching_up")
                }
                "backlog" => {
                    write(
                        &path,
                        &[
                            json!({"type":"summary","summary":"x".repeat(CHUNK_BUDGET as usize + 1024)}),
                        ],
                    );
                    (Activity::Unknown, "catching_up")
                }
                "unreadable" => {
                    *lock(&probe.fake.seq) = Err("unreadable binding".into());
                    (Activity::Unknown, "binding_unreadable")
                }
                _ => unreachable!(),
            };
            scope.spawn(|| overtook.send(probe.ask_presence()).unwrap());
            let later = overtaking.recv_timeout(Duration::from_secs(5)).unwrap();
            assert_eq!(later, expected, "{case}");
            release.send(()).unwrap();
            let paused = completion.recv_timeout(Duration::from_secs(5)).unwrap();
            (later, paused)
        });
        assert_eq!(
            paused,
            (Activity::Unknown, "superseded"),
            "{case}: {later:?}"
        );
    }
}

#[test]
fn b2_stamped_unknown_advances_revision_and_revokes_busy() {
    let root = tempfile::tempdir().unwrap();
    let (probe, _) = codex_probe(root.path(), &[codex("task_started", "A")]);
    assert_eq!(probe.settle(), (Activity::Busy, "open"));
    let busy = strict_reading(&probe);
    assert_eq!(publish(&busy, || 1), Some(1));
    probe.age(STALE_OPEN_AFTER + Duration::from_secs(1));
    let unknown = strict_reading(&probe);
    assert_eq!(unknown.observed.activity, Activity::Unknown);
    assert_eq!(publish(&unknown, || 2), Some(2));
    assert!(unknown.stamp.as_ref().unwrap().revision > busy.stamp.as_ref().unwrap().revision);
    assert_eq!(publish(&busy, || 3), None);
}

#[test]
fn b2_superseded_host_read_cannot_borrow_successor_stamp() {
    let root = tempfile::tempdir().unwrap();
    for (host_read, activity, reason) in [
        (true, Activity::Busy, "open"),
        (false, Activity::Idle, "no_turn_evidence_ready"),
    ] {
        let probe = if host_read {
            claude(root.path(), &[prompt("A")]).0
        } else {
            Probe::new(ShadowProvider::Claude, vec![])
        };
        assert_eq!(probe.settle(), (activity, reason));
        let (started, entered) = mpsc::channel();
        let (release, released) = mpsc::channel();
        let pause = if host_read {
            &probe.fake.host_pause
        } else {
            &probe.fake.pause
        };
        *lock(pause) = Some((started, released));
        std::thread::scope(|scope| {
            let old = scope.spawn(|| strict_reading(&probe));
            entered.recv_timeout(Duration::from_secs(5)).unwrap();
            lock(&probe.watch).revision += 1;
            let successor = strict_reading(&probe);
            release.send(()).unwrap();
            let old = old.join().unwrap();
            assert_eq!(successor.observed.activity, activity);
            assert_eq!(old.observed.reason, "superseded");
            let mut calls = 0;
            assert_eq!(
                publish(&old, || {
                    calls += 1;
                    1
                }),
                None
            );
            assert_eq!(calls, 0);
            assert_eq!(
                publish(&successor, || {
                    calls += 1;
                    2
                }),
                Some(2)
            );
            assert_eq!(calls, 1);
        });
    }
}

#[test]
fn a_watcher_session_change_rebuilds_from_that_session_s_records() {
    let root = tempfile::tempdir().unwrap();
    let old = root.path().join("old.jsonl");
    let current = root.path().join("current.jsonl");
    write(&old, &[prompt("old")]);
    write(&current, &[prompt("cur"), end()]);
    let (old_id, current_id) = (
        source_id_for("o", &old).unwrap(),
        source_id_for("c", &current).unwrap(),
    );
    let events = vec![
        bound(1, "past-session", &old_id, ShadowProvider::Claude),
        bound(2, SESSION, &current_id, ShadowProvider::Claude),
    ];
    let probe = Probe::new(ShadowProvider::Claude, events);
    assert_eq!(probe.settle(), (Activity::Idle, "closed"));
    let moved = Probe {
        target: Target::Bound("past-session".into()),
        ..probe
    };
    assert_eq!(moved.ask(), (Activity::Unknown, "catching_up"));
    assert_eq!(moved.settle(), (Activity::Busy, "open"));
    assert_eq!(moved.counts(), (2, 2));
}

#[test]
fn pending_rejected_and_resolved_binds_are_read_one_seq_at_a_time() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("resolved.jsonl");
    write(&path, &[prompt("a")]);
    let source = source_id_for("parent", &path).unwrap();
    let pending = BindingTarget::Pending {
        payload_session_id: "parent".into(),
        payload_transcript_path: path.clone(),
    };
    let claude = ShadowProvider::Claude;
    let steps = [
        event(1, SESSION, claude, record(pending)),
        event(
            2,
            SESSION,
            claude,
            BindingRecord::Rejected {
                detail: "late".into(),
                closes: None,
            },
        ),
        event(
            3,
            SESSION,
            claude,
            BindingRecord::Resolved {
                resolves_seq: 1,
                source,
            },
        ),
    ];
    let probe = Probe::new(claude, Vec::new());
    let mut observed = Vec::new();
    for (seq, _) in steps.iter().enumerate() {
        *lock(&probe.fake.seq) = Ok(seq as u64 + 1);
        *lock(&probe.fake.events) = Ok(steps[..=seq].to_vec());
        observed.push(probe.settle());
    }
    use Activity::{Busy, Unknown};
    assert_eq!(
        observed,
        [
            (Unknown, "binding_pending"),
            (Unknown, "binding_pending"),
            (Busy, "open")
        ]
    );
}

#[test]
fn a_superseded_worker_installs_nothing() {
    let root = tempfile::tempdir().unwrap();
    let (probe, _) = claude(root.path(), &[prompt("a")]);
    assert_eq!(probe.ask(), (Activity::Unknown, "catching_up"));
    *lock(&probe.fake.seq) = Ok(2);
    assert_eq!(probe.ask(), (Activity::Unknown, "catching_up"));
    let mut jobs = std::mem::take(&mut *lock(&probe.fake.jobs));
    assert_eq!(jobs.len(), 2);
    let newer = jobs.pop().unwrap();
    jobs.pop().unwrap()();
    assert_eq!(
        probe.ask(),
        (Activity::Unknown, "catching_up"),
        "stale worker installed"
    );
    newer();
    assert_eq!(probe.ask(), (Activity::Busy, "open"));
}

#[test]
fn a_pane_read_overtaken_by_a_new_generation_or_read_answers_unknown() {
    let root = tempfile::tempdir().unwrap();
    let dir = |name: &str| root.path().join(name);
    let rows = [summary()];
    let rebind = |probe: &Probe, _: &Path| *lock(&probe.fake.seq) = Ok(9);
    let opened = |_: &Probe, path: &Path| write(path, &[prompt("a")]);
    let broken = |_: &Probe, path: &Path| {
        let mut file = std::fs::OpenOptions::new().append(true).open(path).unwrap();
        writeln!(file, "{{\"type\":\"user\"").unwrap();
    };
    let big = json!({"type":"summary","summary":"x".repeat(CHUNK_BUDGET as usize + 1024)});
    let past_budget = |_: &Probe, path: &Path| write(path, &[big.clone(), prompt("a")]);
    let unterminated = |_: &Probe, path: &Path| {
        let mut file = std::fs::OpenOptions::new().append(true).open(path).unwrap();
        write!(file, "{}", prompt("a")).unwrap();
    };
    let cases: [Overtaken; 6] = [
        {
            let (probe, path) = claude(&dir("rebound"), &rows);
            (probe, path, &rebind, (Activity::Unknown, "catching_up"))
        },
        {
            let probe = Probe::new(ShadowProvider::Claude, Vec::new());
            (
                probe,
                dir("none"),
                &rebind,
                (Activity::Unknown, "catching_up"),
            )
        },
        {
            let (probe, path) = claude(&dir("opened"), &rows);
            (probe, path, &opened, (Activity::Busy, "open"))
        },
        {
            let (probe, path) = claude(&dir("broken"), &rows);
            (probe, path, &broken, (Activity::Unknown, "facts_halted"))
        },
        {
            let (probe, path) = claude(&dir("past-budget"), &rows);
            (
                probe,
                path,
                &past_budget,
                (Activity::Unknown, "catching_up"),
            )
        },
        {
            let (probe, path) = claude(&dir("unterminated"), &rows);
            (
                probe,
                path,
                &unterminated,
                (Activity::Unknown, "catching_up"),
            )
        },
    ];
    let (mut observed, mut expected) = (Vec::new(), Vec::new());
    for (probe, path, overtake, later) in &cases {
        assert_eq!(probe.settle(), (Activity::Idle, "no_turn_evidence_ready"));
        let (started, entered) = mpsc::channel();
        let (release, released) = mpsc::channel();
        *lock(&probe.fake.pause) = Some((started, released));
        let (overtaking, paused) = std::thread::scope(|scope| {
            let release = release;
            let first = scope.spawn(|| probe.ask());
            entered.recv().unwrap();
            overtake(probe, path);
            let overtaking = probe.ask();
            release.send(()).unwrap();
            (overtaking, first.join().unwrap())
        });
        let name = path
            .strip_prefix(root.path())
            .unwrap()
            .display()
            .to_string();
        observed.push((name.clone(), overtaking, paused));
        expected.push((name, *later, (Activity::Unknown, "superseded")));
    }
    assert_eq!(observed, expected);
}

#[test]
fn a_reading_publishes_only_while_its_watch_is_unmoved() {
    let root = tempfile::tempdir().unwrap();
    let (probe, path) = claude(root.path(), &[summary()]);
    assert_eq!(probe.settle(), (Activity::Idle, "no_turn_evidence_ready"));
    let ports: Arc<dyn Ports> = probe.fake.clone();
    let read = || {
        let (observed, stamp) = judge(
            &probe.watch,
            &ports,
            probe.provider,
            CHANNEL,
            probe.target.clone(),
        );
        let watch = Some(probe.watch.clone());
        Reading::bound(observed, stamp, watch, Some(SESSION))
    };
    let fresh = read();
    assert_eq!(fresh.session(), Some(SESSION));
    assert_eq!(publish(&fresh, || "published"), Some("published"));
    let stale = read();
    write(&path, &[prompt("a")]);
    assert_eq!(probe.ask(), (Activity::Busy, "open"));
    assert_eq!(publish(&stale, || "published"), None);
    let stale = read();
    let mut file = std::fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .unwrap();
    write!(file, "{}", end()).unwrap();
    assert_eq!(probe.ask(), (Activity::Unknown, "catching_up"));
    assert_eq!(publish(&stale, || "published"), None);
}

#[test]
fn a_bound_transcript_gone_missing_reads_unknown_until_it_is_back() {
    let root = tempfile::tempdir().unwrap();
    let (probe, path) = claude(root.path(), &[prompt("a")]);
    let aside = root.path().join("aside.jsonl");
    std::fs::rename(&path, &aside).unwrap();
    assert_eq!(probe.settle(), (Activity::Unknown, "binding_unreadable"));
    assert_eq!(probe.ask(), (Activity::Unknown, "binding_unreadable"));
    assert_eq!(probe.counts(), (1, 1), "no retry before the delay");
    std::fs::rename(&aside, &path).unwrap();
    if let Outcome::Unreadable { retry_at } = &mut lock(&probe.watch).outcome {
        *retry_at = Instant::now();
    }
    assert_eq!(probe.settle(), (Activity::Busy, "open"));
    assert_eq!(probe.counts(), (2, 2), "one retry reads the file again");
}

#[test]
fn effect_point_errors_resume_typed_blocks_and_halt_broken_json() {
    let root = tempfile::tempdir().unwrap();
    let blocked = json!({"type":"response_item","payload":{"type":"unknown_item","id":"x"}});
    let (probe, path) = codex_probe(root.path(), &[codex("task_started", "A")]);
    assert_eq!(probe.settle(), (Activity::Busy, "open"));
    write(&path, &[blocked.clone(), codex("turn_aborted", "B")]);
    assert_eq!(probe.ask(), (Activity::Unknown, "facts_resumed"));
    assert_eq!(probe.settle(), (Activity::Unknown, "facts_resumed"));
    write(&path, &[codex("turn_aborted", "A")]);
    assert_eq!(probe.ask(), (Activity::Idle, "closed"));
    let before = probe.counts();
    writeln!(
        std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap(),
        "{{\"type\":\"event_msg\""
    )
    .unwrap();
    write(&path, &[codex("task_complete", "A")]);
    for _ in 0..3 {
        assert_eq!(probe.ask(), (Activity::Unknown, "facts_halted"));
    }
    assert_eq!(
        probe.counts().1,
        before.1,
        "a halted source never rebuilds for the same key"
    );
}

#[test]
fn a_replaced_or_shrunk_transcript_reads_facts_halted() {
    for replace in [false, true] {
        let root = tempfile::tempdir().unwrap();
        let (probe, path) = claude(root.path(), &[prompt("a")]);
        assert_eq!(probe.settle(), (Activity::Busy, "open"));
        match replace {
            true => {
                std::fs::remove_file(&path).unwrap();
                write(&path, &[prompt("a"), end()]);
            }
            false => std::fs::write(&path, "").unwrap(),
        }
        for _ in 0..3 {
            assert_eq!(
                probe.ask(),
                (Activity::Unknown, "facts_halted"),
                "replace={replace}"
            );
        }
    }
}

#[test]
fn broken_records_read_facts_halted_on_first_read_restart_and_after_a_closed_turn() {
    let cut = |row: serde_json::Value| {
        let row = row.to_string();
        row[..row.len() - 3].to_string()
    };
    let assistant = |id: &str| {
        json!({"type":"response_item","payload":{"type":"message",
        "role":"assistant","id":id,"content":[{"type":"output_text","text":"done"}]}})
    };
    let sequences = [
        vec![
            cut(codex("task_started", "A")),
            codex("turn_aborted", "B").to_string(),
            assistant("A").to_string(),
        ],
        vec![
            codex("task_started", "A").to_string(),
            cut(codex("task_started", "C")),
            codex("task_complete", "A").to_string(),
            assistant("C").to_string(),
        ],
    ];
    let mut observed = Vec::new();
    for sequence in &sequences {
        for earlier in [false, true] {
            let root = tempfile::tempdir().unwrap();
            let prior = match earlier {
                true => vec![codex("task_started", "Z"), codex("task_complete", "Z")],
                false => Vec::new(),
            };
            let (probe, path) = codex_probe(root.path(), &prior);
            let before = probe.settle();
            let mut file = std::fs::OpenOptions::new()
                .append(true)
                .open(&path)
                .unwrap();
            sequence
                .iter()
                .for_each(|line| writeln!(file, "{line}").unwrap());
            let first = probe.ask();
            let spawns = probe.counts().1;
            let again = probe.ask();
            let restarted = Probe::new(
                ShadowProvider::Codex,
                lock(&probe.fake.events).clone().unwrap(),
            );
            observed.push((
                before,
                first,
                again,
                probe.counts().1 == spawns,
                restarted.settle(),
            ));
        }
    }
    use Activity::{Idle, Unknown};
    let halted = (Unknown, "facts_halted");
    let expected = |before| (before, halted, halted, true, halted);
    assert_eq!(
        observed,
        [
            expected((Unknown, "no_turn_evidence")),
            expected((Idle, "closed")),
            expected((Unknown, "no_turn_evidence")),
            expected((Idle, "closed")),
        ]
    );
}

#[tokio::test(flavor = "current_thread")]
async fn a_channel_outside_turn_mode_never_reaches_the_probe() {
    use crate::services::discord::health::{
        HealthRegistry, register_inject_runtime, turn_deliver::external_turn_hold,
    };
    let _runtime = crate::config::TestRuntimeRootGuard::new();
    let root = tempfile::tempdir().unwrap();
    let _binding = BindingRoot::enter(root.path());
    let channel = 6_100_041_u64;
    let registry = HealthRegistry::new();
    let shared = register_inject_runtime(&registry, &[channel], None).await;
    let provider = ProviderKind::Claude;
    let path = root.path().join("parent.jsonl");
    write(&path, &[prompt("a")]);
    crate::services::discord::turn_presence::activity::tests::log_turn_source(
        &provider,
        channel,
        "outside-parent",
        "archived",
        &path,
    );
    let held = external_turn_hold(&shared, &provider, ChannelId::new(channel)).await;
    crate::services::discord::kickoff_idle_queues(&shared, &provider).await;
    assert_eq!(held, None);
    assert!(!lock(&WATCHES).contains_key(&channel), "the probe ran");
}

#[tokio::test(flavor = "current_thread")]
async fn s1_actual_tail_initial_resume_and_poll_have_bounded_hash_free_reads() {
    let channel = 69_183_800;
    let rig = Rig::hosted_for(channel, &ProviderKind::Codex).await;
    let shared = rig.shared.clone();
    let pane = "s1-io-probe-ready-hook";
    let _ready = ReadyPane::mark(pane);
    let ports = LivePorts {
        root: Some(rig.root.path().to_owned()),
    };
    assert!(
        ports.final_ready(pane),
        "the live probe missed the installed ready pane"
    );
    let path = rig.root.path().join("parent.jsonl");
    let meta = json!({"type":"session_meta","payload":{"id":"parent","cwd":rig.root.path(),"padding":"x".repeat(180)}});
    for _ in 0..160 {
        write(&path, std::slice::from_ref(&meta));
    }
    let start = codex("task_started", "A");
    let close = codex("task_complete", "A");
    let blocked = json!({"type":"response_item","payload":{"type":"unknown_item"}});
    write(&path, &[start, blocked.clone(), close.clone()]);
    let snapshot = std::fs::metadata(&path).unwrap().len();
    let tail = 4096;
    let start = snapshot - tail;
    assert!(start > 4096);
    let _limits = tail::overrides::Guard::new(channel, 1, tail, 4096, 4096);
    let trace = ReadTrace::new(channel);
    let turn = rig.bind_transcript(&ProviderKind::Codex, &path).await;
    let _ = activity_now(&shared, &ProviderKind::Codex, ChannelId::new(channel)).await;
    let watch = lock(&WATCHES).get(&channel).unwrap().clone();
    installed(&watch).await;
    assert!(matches!(lock(&watch).outcome, Outcome::Tail(_)));
    for _ in 0..8 {
        if activity_now(&shared, &ProviderKind::Codex, ChannelId::new(channel))
            .await
            .activity
            == Activity::Idle
        {
            break;
        }
        installed(&watch).await;
    }
    assert_eq!(
        activity_now(&shared, &ProviderKind::Codex, ChannelId::new(channel))
            .await
            .activity,
        Activity::Idle
    );
    let before = match &lock(&watch).outcome {
        Outcome::Tail(reader) => reader.diagnostics().2,
        _ => panic!("Tail mode lost"),
    };
    write(&path, &[blocked, close]);
    assert_eq!(
        activity_now(&shared, &ProviderKind::Codex, ChannelId::new(channel))
            .await
            .reason,
        "facts_resumed"
    );
    installed(&watch).await;
    assert_eq!(
        match &lock(&watch).outcome {
            Outcome::Tail(reader) => reader.diagnostics().2,
            _ => panic!("resume changed mode"),
        },
        before,
        "actual worker refilled bootstrap budget"
    );
    assert_eq!(
        activity_now(&shared, &ProviderKind::Codex, ChannelId::new(channel))
            .await
            .activity,
        Activity::Idle
    );
    let eof = std::fs::metadata(&path).unwrap().len();
    let stages = trace.take();
    for required in ["initial", "resume", "effect"] {
        let reads: Vec<_> = stages
            .iter()
            .filter(|(stage, _)| *stage == required)
            .flat_map(|(_, r)| r)
            .collect();
        assert!(
            reads.iter().any(|(a, b, _)| b > a),
            "{required}: real worker trace had no positive read: {stages:?}"
        );
        assert!(
            reads.iter().all(|(_, _, hash)| !*hash),
            "{required}: actual Tail hashed a prefix"
        );
        assert!(
            reads
                .iter()
                .filter(|(a, b, _)| b > a)
                .all(|(a, b, _)| *a >= start - 4096 && *b <= eof),
            "{required}: actual read outside tail/guard/partial bounds: {reads:?}"
        );
    }
    eprintln!(
        "S1_ACTIVITY_IO window={start} snapshot={snapshot} eof={eof} stages={stages:?} skip=0"
    );
    let transcript = std::fs::read(&path).unwrap();
    drop(turn);
    drop(shared);
    drop(rig);
    let channel = 69_183_801;
    let rig = Rig::hosted_for(channel, &ProviderKind::Codex).await;
    let shared = rig.shared.clone();
    let path = rig.root.path().join("parent.jsonl");
    std::fs::write(&path, transcript).unwrap();
    let _limits = tail::overrides::Guard::new(channel, eof, 4096, 4096, 4096);
    let full = ReadTrace::new(channel);
    let _turn = rig.bind_transcript(&ProviderKind::Codex, &path).await;
    assert_eq!(
        settled_reason(&shared, &ProviderKind::Codex, channel).await,
        "closed"
    );
    assert!(
        full.take()
            .iter()
            .flat_map(|(_, r)| r)
            .any(|(a, b, hash)| *hash && b > a),
        "same actual worker boundary never observed Full prefix hashing"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn s1_read_now_unbound_invalidates_the_same_bound_watch_before_core_await() {
    let _runtime = crate::config::TestRuntimeRootGuard::new();
    let shared = crate::services::discord::make_shared_data_for_tests();
    let channel = ChannelId::new(69_183_600);
    let probe = Probe::new(ShadowProvider::Claude, Vec::new());
    let ports: Arc<dyn Ports> = probe.fake.clone();
    let (observed, stamp) = judge(
        &probe.watch,
        &ports,
        probe.provider,
        channel.get(),
        probe.target.clone(),
    );
    let old = Reading::bound(observed, stamp, Some(probe.watch.clone()), Some(SESSION));
    assert_eq!(probe.fake.spawns.load(Ordering::SeqCst), 1);
    lock(&WATCHES).insert(channel.get(), probe.watch.clone());
    let (generation, revision) = {
        let watch = lock(&probe.watch);
        (watch.generation, watch.revision)
    };
    let core = shared.core.lock().await;
    let read = reading_now(&shared, &ProviderKind::Claude, channel);
    tokio::pin!(read);
    assert!(
        futures::poll!(&mut read).is_pending(),
        "read escaped held core"
    );
    assert!(
        lock(&probe.watch).key.is_none(),
        "Unbound allocated another watch or waited before invalidation"
    );
    {
        let watch = lock(&probe.watch);
        assert_eq!(
            (watch.generation, watch.revision),
            (generation + 1, revision + 1)
        );
    }
    assert!(old.publish_if_current(|| ()).await.is_none());
    drop(core);
    let unbound = read.await;
    assert_eq!(unbound.observed.activity, Activity::Unknown);
    assert!(unbound.publish_if_current(|| ()).await.is_some());
    assert!(lock(&probe.watch).key.is_none());
    assert!(unbound.session().is_none() && unbound.source().is_none());
    let (observed, stamp) = judge(
        &probe.watch,
        &ports,
        probe.provider,
        channel.get(),
        probe.target.clone(),
    );
    let next = Reading::bound(observed, stamp, Some(probe.watch.clone()), Some(SESSION));
    let jobs = std::mem::take(&mut *lock(&probe.fake.jobs));
    assert_eq!(jobs.len(), 2);
    let mut jobs = jobs.into_iter();
    jobs.next().unwrap()();
    assert!(
        matches!(lock(&probe.watch).outcome, Outcome::Rebuilding),
        "old Bound worker installed after Unbound and new Bound"
    );
    assert!(old.publish_if_current(|| ()).await.is_none());
    assert!(unbound.publish_if_current(|| ()).await.is_none());
    assert!(next.publish_if_current(|| ()).await.is_some());
    jobs.next().unwrap()();
}

#[test]
fn osc7501_supervisor_reads_quiet_work_and_completion_without_settling_input_pg() {
    use crate::db::dispatched_sessions::hosted_execution::{
        HostedLookup, HostedLookupKey, HostedRecord, load_hosted_execution_pg,
    };
    use crate::services::discord::turn_presence::activity::tests::companion_age_open_watch;
    use crate::services::discord::turn_presence::supervisor::tests::LiveSupervisor;
    use crate::services::session_host::{HostKind, registry::session_core_rig_tests::FakeCore};

    let mut seen = Vec::new();
    for (id, kind, provider) in [
        (71_341_801, HostKind::HerdrCore, ProviderKind::Codex),
        (71_341_802, HostKind::Rex, ProviderKind::Claude),
    ] {
        let core = FakeCore::start(kind);
        let install = core.thread_installer(("test-node", &id.to_string(), &provider), &[]);
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .on_thread_start(install)
            .build()
            .unwrap();
        runtime.block_on(async {
            let rig = Rig::hosted_for(id, &provider).await;
            let path = rig.root.path().join("parent.jsonl");
            if provider == ProviderKind::Codex {
                write(&path, &[json!({"type":"session_meta","payload":{"id":"parent","source":"cli","originator":"codex-tui","cwd":rig.root.path()}}), codex("task_started", "a")]);
            } else {
                write(&path, &[prompt("a")]);
            }
            let _turn = rig.bind_transcript(&provider, &path).await;
            let name = provider.build_tmux_session_name(&format!("s1e-{id}"));
            let key = crate::services::discord::adk_session::build_namespaced_session_key(&rig.shared.token_hash, &provider, &name);
            let HostedLookup::Found(row) = load_hosted_execution_pg(rig.pool(), HostedLookupKey::SessionKey(&key)).await else { panic!("missing fixture") };
            let HostedRecord::Known(mut record) = row.record else { panic!("missing execution") };
            let _hosts = core.take_over_stored(rig.pool(), &mut record, &[]).await;
            assert_eq!(settled_reason(&rig.shared, &provider, id).await, "open");
            let supervisor = LiveSupervisor::new(rig.shared.clone(), provider.clone(), id);
            let mut now = tokio::time::Instant::now();
            if provider == ProviderKind::Codex {
                companion_age_open_watch(id, STALE_OPEN_AFTER + Duration::from_secs(1));
            }
            supervisor.tick_at(now).await;
            let fallback = if provider == ProviderKind::Codex { "open_without_progress" } else { "open" };
            assert_eq!(supervisor.state()["reason"], fallback);
            now += LiveSupervisor::SUPERVISOR_TICK;
            for report in ["working", "blocked", "done", "error", "idle"] {
                core.world().sessions[0].report(report);
                supervisor.tick_at(now).await;
                let state = supervisor.state();
                let snapshot = crate::services::discord::turn_presence::supervisor::snapshot();
                if report != "error" {
                    assert_eq!(snapshot[id.to_string()][0], report);
                }
                assert_eq!(snapshot[id.to_string()][1].is_i64(), report != "working");
                seen.push(json!([state["activity"], state["reason"]]));
                now += LiveSupervisor::SUPERVISOR_TICK;
            }
            core.world().pid = Some(u32::MAX);
            core.world().sessions[0].report("working");
            supervisor.tick_at(now).await;
            assert_eq!(supervisor.state()["reason"], fallback);
            now += LiveSupervisor::SUPERVISOR_TICK;
            core.world().pid = Some(std::process::id());
            core.reachable(false);
            supervisor.tick_at(now).await;
            assert_eq!(supervisor.state()["reason"], fallback);
            core.reachable(true);
            let evidence = reading_now(&rig.shared, &provider, rig.channel).await;
            assert!(evidence.closed_boundary().is_err());
            assert_ne!(evidence.observed.activity, Activity::Idle);
            assert!(core.world().calls.iter().all(|call| !call.contains("capture") && !call.contains("screen")));
            drop(supervisor);
            rig.close().await;
        });
    }
    let expected = [
        json!(["busy", "osc_working"]),
        json!(["busy", "osc_blocked"]),
        json!(["idle", "osc_done"]),
        json!(["idle", "osc_error"]),
        json!(["idle", "osc_idle"]),
    ];
    assert_eq!(seen, [expected.clone(), expected].concat());
}

#[test]
fn codex_async_question_waits_after_the_turn_ends_and_yields_to_the_next_input_pg() {
    use crate::db::dispatched_sessions::hosted_execution::{
        HostedLookup, HostedLookupKey, HostedRecord, load_hosted_execution_pg,
    };
    use crate::services::discord::turn_presence::supervisor::{snapshot, tests::LiveSupervisor};
    use crate::services::session_host::{HostKind, registry::session_core_rig_tests::FakeCore};

    for (id, kind) in [
        (71_341_803, HostKind::HerdrCore),
        (71_341_804, HostKind::Rex),
    ] {
        let provider = ProviderKind::Codex;
        let core = FakeCore::start(kind);
        let install = core.thread_installer(("test-node", &id.to_string(), &provider), &[]);
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .on_thread_start(install)
            .build()
            .unwrap();
        runtime.block_on(async {
            let rig = Rig::hosted_for(id, &provider).await;
            let path = rig.root.path().join("parent.jsonl");
            let question = json!({"type":"event_msg", "payload":{"type":"item_completed", "item":{
                "type":"AgentMessage", "id":"call_q", "phase":"final_answer", "delivery":"async",
                "questions":[{"title":"Choice?", "options":["One", "Two"]}],
                "content":[{"type":"Text", "text":"Choice?\n- One\n- Two"}]
            }}});
            let answer = json!({"type":"response_item", "payload":{"type":"message",
                "role":"user", "content":[{"type":"input_text", "text":"One"}]}});
            write(&path, &[
                json!({"type":"session_meta","payload":{"id":"parent","source":"cli","originator":"codex-tui","cwd":rig.root.path()}}),
                codex("task_started", "a"),
                question.clone(),
                codex("task_complete", "a"),
            ]);
            let _turn = rig.bind_transcript(&provider, &path).await;
            let name = provider.build_tmux_session_name(&format!("s1e-{id}"));
            let key = crate::services::discord::adk_session::build_namespaced_session_key(&rig.shared.token_hash, &provider, &name);
            let HostedLookup::Found(row) = load_hosted_execution_pg(rig.pool(), HostedLookupKey::SessionKey(&key)).await else { panic!("missing fixture") };
            let HostedRecord::Known(mut record) = row.record else { panic!("missing execution") };
            let _hosts = core.take_over_stored(rig.pool(), &mut record, &[]).await;
            settled_reason(&rig.shared, &provider, id).await;
            let mut now = tokio::time::Instant::now();
            let supervisor = LiveSupervisor::new(rig.shared.clone(), provider.clone(), id);
            let shown = || snapshot()[id.to_string()][0].clone();
            for report in ["done", "idle"] {
                core.world().sessions[0].report("working");
                core.world().sessions[0].report(report);
                supervisor.tick_at(now).await;
                assert_eq!(shown(), "blocked", "{report}");
                assert_eq!(supervisor.state()["activity"], "idle", "{report}");
                now += LiveSupervisor::SUPERVISOR_TICK;
            }
            let open = activity_now(&rig.shared, &provider, rig.channel).await;
            assert_eq!(open.activity, Activity::Idle);

            drop(supervisor);
            lock(&WATCHES).remove(&id);
            settled_reason(&rig.shared, &provider, id).await;
            let restarted = LiveSupervisor::new(rig.shared.clone(), provider.clone(), id);
            restarted.tick_at(now).await;
            assert_eq!(shown(), "blocked");
            now += LiveSupervisor::SUPERVISOR_TICK;

            write(&path, &[codex("task_started", "b"), answer.clone()]);
            core.world().sessions[0].report("working");
            restarted.tick_at(now).await;
            assert_eq!(shown(), "working");
            now += LiveSupervisor::SUPERVISOR_TICK;
            write(&path, &[codex("task_complete", "b")]);
            core.world().sessions[0].report("done");
            restarted.tick_at(now).await;
            assert_eq!(shown(), "done");
            now += LiveSupervisor::SUPERVISOR_TICK;

            let multiple = json!([{"title":"Choice?"}, {"title":"Why?", "options":null}]);
            let developer = json!([{"type":"Text", "text":"Pick the storage"}]);
            let mut seen = Vec::new();
            for (turn, changed) in [
                ("c", json!({"phase":"commentary"})),
                ("d", json!({"questions":[{"title":"Choice?"}], "content":developer})),
                ("e", json!({"questions":multiple, "content":null})),
            ] {
                let mut asked = question.clone();
                let item = asked["payload"]["item"].as_object_mut().unwrap();
                item.extend(changed.as_object().unwrap().clone());
                write(&path, &[codex("task_started", turn), answer.clone(), asked, codex("task_complete", turn)]);
                restarted.tick_at(now).await;
                seen.push(shown());
                now += LiveSupervisor::SUPERVISOR_TICK;
            }
            assert_eq!(seen, ["done", "blocked", "blocked"]);
            core.world().sessions[0].end(Some(0));
            restarted.tick_at(now).await;
            assert_ne!(shown(), "blocked");
            drop(restarted);
            rig.close().await;
        });
    }
}
