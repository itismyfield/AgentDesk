use crate::services::discord::turn_presence::activity::tests::{
    CHANNEL, Probe, SESSION, bound, claude, codex, codex_probe, compact_fixture, end, installed,
    prompt, publish, settled_reason, summary, write,
};
use crate::services::discord::turn_presence::activity::unbound::live::fixture_tests::Rig;
use crate::services::discord::turn_presence::activity::{
    Activity, CHUNK_BUDGET, Outcome, Ports, Reading, STALE_OPEN_AFTER, judge, lock, reading_now,
};
use crate::services::provider::ProviderKind;
use crate::services::provider::session_probe::SessionLiveness;
use crate::services::tui_o::shadow::ShadowProvider;
use serde_json::json;
use std::io::Write;
use std::sync::{Arc, mpsc};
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
