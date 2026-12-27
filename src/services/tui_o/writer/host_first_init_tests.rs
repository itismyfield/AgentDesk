use std::sync::atomic::AtomicBool;
use std::time::Duration;

use super::*;
use crate::services::tui_o::store::no_channel_store;
use crate::services::tui_o::writer::activation::test_hook::{self, Step};

fn fresh_on(channel: u64) -> Harness {
    let harness = Harness::build_channel(channel, |_| Vec::new());
    let store_dir = harness._runtime.path().join("o_store");
    std::fs::remove_dir_all(store_dir.join(channel.to_string())).unwrap();
    std::fs::remove_file(store_dir.join("o_era")).unwrap();
    p5_log(harness._runtime.path(), channel, b"");
    harness
}

fn codex_line(value: serde_json::Value) -> Vec<u8> {
    let mut line = serde_json::to_vec(&value).unwrap();
    line.push(b'\n');
    line
}

fn metadata(session: &str) -> Vec<u8> {
    let at = Utc::now().to_rfc3339();
    [
        codex_line(serde_json::json!({"type": "session_meta", "timestamp": at,
            "payload": {"id": session, "timestamp": at, "cwd": "/", "originator": "codex_cli_rs"}})),
        codex_line(serde_json::json!({"type": "turn_context", "timestamp": at,
            "payload": {"cwd": "/", "model": "m"}})),
        codex_line(serde_json::json!({"type": "event_msg", "timestamp": at,
            "payload": {"type": "token_count", "info": null}})),
    ]
    .concat()
}

fn answer(id: &str, text: &str) -> Vec<u8> {
    codex_line(
        serde_json::json!({"type": "response_item", "timestamp": Utc::now().to_rfc3339(),
        "payload": {"type": "message", "role": "assistant", "id": id,
        "content": [{"type": "output_text", "text": text}]}}),
    )
}

fn rollout(harness: &Harness, name: &str, bytes: &[u8]) -> (PathBuf, SourceId) {
    let path = harness._runtime.path().join(name);
    std::fs::write(&path, bytes).unwrap();
    let source = source_id_for("s-codex", &path).unwrap();
    (path, source)
}

fn bind_late(channel: u64, path: &Path) {
    let hook = p5::HookSignal::from_payload_for_test(
        "session_start",
        &serde_json::json!({"source": "startup"}),
    );
    let proposal = p5::Proposal {
        channel_id: channel,
        provider: "codex",
        tmux_session: "tmux-codex",
        session_id: Some("s-codex"),
        path: path.to_str().unwrap(),
        replaced: None,
        cause: p5::CauseSource::Hook(hook.cause_for_test()),
        hook: Some(&hook),
    };
    assert_eq!(
        p5::record_source(&proposal).unwrap(),
        p5::Committed::Appended
    );
}

fn start_codex(harness: &Harness, io: &Arc<TestIo>, ready: &Arc<Readiness>) -> Hosts {
    hosted_as(ShadowProvider::Codex, harness, io, (true, ready))
}

#[tokio::test]
async fn new_thread_replies_once_after_parent_node_override_returns_pg() {
    use crate::services::tui_o::ownership::execution;
    use crate::services::tui_o::writer::host::{start_managed, test_io::TestHost};
    use crate::test_support::wait::{WAIT_CAP, await_within};

    let _root = crate::config::TestRuntimeRootGuard::new();
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let mut replies = Vec::new();
    let mut failures = Vec::new();
    for (parent, kind, name) in [
        (93_071u64, ClaudeTui, "claude"),
        (93_074, CodexTui, "codex"),
    ] {
        let provider = ShadowProvider::parse(name).unwrap();
        let _selected = test_override::force_channels(&[(parent, kind)]);
        for fresh in [false, true] {
            let channel = parent + 1 + u64::from(fresh);
            let thread = serde_json::from_value(serde_json::json!({
                "id": channel.to_string(), "parent_id": parent.to_string(), "type": 11, "name": "thread"
            })).unwrap();
            assert!(cutover::record_thread_child(&thread, fresh));
            let owned = || {
                cutover::boot_ownership()
                    .into_iter()
                    .filter(|(id, _, _)| *id == channel)
                    .collect()
            };
            let harness = Harness::before_adoption(channel);
            harness.gate.acquired();
            p5::set_test_root(Some(harness._runtime.path()));
            let gateway = TestIo::for_late_adoption(&harness);
            *gateway.facts.lock().unwrap() = Ok(ActivationFacts {
                node_override: Some("peer".into()),
                ..ActivationFacts::default()
            });
            let ready = Arc::new(Readiness::default());
            tokio::time::pause();
            let blocked = start_managed(provider, true, owned(), || HostParts {
                io: gateway.clone(),
                runtime_root: Some(root(&harness)),
                gate: harness.gate.clone(),
                readiness: ready.clone(),
            })
            .pop()
            .unwrap();
            polls(3).await;
            assert!(gateway.calls().contains(&("facts", channel)));
            if !fresh {
                let candidate = cutover::boot_snapshot()
                    .unwrap()
                    .output_candidate_for_test(channel)
                    .unwrap();
                assert_eq!(candidate.late_adoption_reason(), Some("node override"));
                assert!(gateway.alarms.halted().is_empty());
                assert!(gateway.alarms.released().is_empty());
            }
            assert!(!ready.accepts(channel));
            assert!(!harness.store.has_channel_dir(channel));
            assert!(harness.port.posts().is_empty());
            await_within(blocked.stop_and_join(), WAIT_CAP)
                .await
                .unwrap();
            tokio::time::resume();

            execution::tests::admission(&pool, name, channel, "local").await;
            assert!(execution::read(&pool, name, channel, "peer").await.is_err());
            let permit = execution::read(&pool, name, channel, "local")
                .await
                .unwrap()
                .unwrap();
            cutover::boot_snapshot()
                .unwrap()
                .install_execution(channel, Some(Ok(permit.clone())));
            let (path, source) = rollout(&harness, "reply.jsonl", b"");
            let owner = TestHost::new([(channel, source)]);
            *owner.permit.lock().unwrap() = Some(permit);
            tokio::time::pause();
            let returned = start_managed(provider, false, owned(), || HostParts {
                io: owner.clone(),
                runtime_root: Some(root(&harness)),
                gate: harness.gate.clone(),
                readiness: ready.clone(),
            })
            .pop()
            .unwrap();
            polls(3).await;
            let body = match provider {
                ShadowProvider::Claude => row("reply", name),
                ShadowProvider::Codex => answer("reply", name),
            };
            append(&path, &body);
            polls(6).await;
            replies.push(owner.posts.to(channel));
            failures.push((name, fresh, owner.alarms.0.lock().unwrap().clone()));
            await_within(returned.stop_and_join(), WAIT_CAP)
                .await
                .unwrap();
            tokio::time::resume();
        }
    }
    pool.close().await;
    db.drop().await;
    assert_eq!(
        replies,
        [["claude"], ["claude"], ["codex"], ["codex"]],
        "{failures:?}"
    );
}

async fn restart_posts_nothing(harness: &Harness, tasks: Hosts, source: &SourceId) {
    let channel = harness.channel_id;
    let posts = harness.port.posts();
    abort(tasks);
    polls(2).await;
    let written = std::fs::read(init_path(harness, channel)).unwrap();
    let era = harness.store.read_era().unwrap();
    let cursor = harness.channel().cursor(source).cloned();
    let (io, ready) = (TestIo::over(harness), Arc::new(Readiness::default()));
    let _tasks = start_codex(harness, &io, &ready);
    polls(3).await;
    assert!(ready.is_ready(channel), "{:?}", io.alarms.halted());
    assert_eq!(harness.port.posts(), posts, "a restart posts nothing new");
    assert!(
        !io.calls().contains(&("facts", channel)) && !io.calls().contains(&("adopted", channel)),
        "a restart recovers, it does not activate"
    );
    assert_eq!(std::fs::read(init_path(harness, channel)).unwrap(), written);
    assert_eq!(harness.store.read_era().unwrap(), era);
    assert_eq!(harness.channel().cursor(source).cloned(), cursor);
}

const WATCHDOG: Duration = Duration::from_secs(10);

#[tokio::test(start_paused = true)]
async fn a_close_racing_the_first_init_returns_only_after_its_write() {
    const CODEX: u64 = 61_805;
    let harness = fresh_on(CODEX);
    harness.gate.acquired();
    let _selected = test_override::force_candidates(&[(CODEX, CodexTui)]);
    let (observer, closing) = (Arc::clone(&harness.gate), Arc::clone(&harness.gate));
    let root = harness._runtime.path().to_path_buf();
    let locked = Arc::new(AtomicBool::new(false));
    let checked = Arc::clone(&locked);
    let (closed_tx, closed) = std::sync::mpsc::channel();
    test_hook::set(CODEX, Step::BeforeWrite, move || {
        let held = std::thread::spawn(move || observer.locked_for_test());
        checked.store(held.join().unwrap(), Ordering::SeqCst);
        std::thread::spawn(move || {
            closing.close();
            closed_tx.send(no_channel_store(&root, CODEX)).unwrap();
        });
        Ok(())
    });
    let (io, ready) = (TestIo::over(&harness), Arc::new(Readiness::default()));
    let _tasks = start_codex(&harness, &io, &ready);
    polls(3).await;
    assert!(
        locked.load(Ordering::SeqCst),
        "the write holds the gate lock"
    );
    let absent = closed.recv_timeout(WATCHDOG).expect("the close returned");
    assert!(!absent, "a close that returned saw no init");
    assert!(harness.store.read_init(CODEX).unwrap().is_some());
}

#[tokio::test(start_paused = true)]
async fn a_gate_closed_before_the_held_write_creates_nothing_until_owned_again() {
    const HELD: u64 = 61_806;
    let harness = Harness::build_channel(HELD, |_| Vec::new());
    let store_dir = harness._runtime.path().join("o_store");
    std::fs::remove_dir_all(store_dir.join(HELD.to_string())).unwrap();
    std::fs::remove_file(store_dir.join("o_era")).unwrap();
    let closed = serde_json::json!({"type":"system", "subtype":"turn_duration", "durationMs":5});
    let delivered = [row("m0", "delivered"), format!("{closed}\n").into_bytes()].concat();
    let path = harness._runtime.path().join("held.jsonl");
    std::fs::write(&path, &delivered).unwrap();
    let source = source_id_for("s1", &path).unwrap();
    let startup = p5_event(HELD, "claude", p5::BindingTarget::Source(source));
    p5_log(harness._runtime.path(), HELD, &startup);
    harness.gate.acquired();
    let _selected = test_override::force_candidates(&[(HELD, ClaudeTui)]);
    let (io, ready) = (TestIo::over(&harness), Arc::new(Readiness::default()));
    let closing = Arc::clone(&harness.gate);
    let reached = Arc::new(AtomicBool::new(false));
    let seen = Arc::clone(&reached);
    test_hook::set(HELD, Step::Snapshot, move || {
        closing.close();
        seen.store(true, Ordering::SeqCst);
        Ok(())
    });
    let tasks = hosted(&harness, &io, true, &ready);
    polls(3).await;
    assert!(reached.load(Ordering::SeqCst), "the held activation pinned");
    assert!(
        !harness.store.has_channel_dir(HELD),
        "no init past a closed gate"
    );
    assert_eq!(io.alarms.halted(), []);
    assert_eq!(io.alarms.released(), []);
    assert_eq!(adoption(HELD), Adoption::Deferred);
    harness.gate.acquired();
    polls(3).await;
    assert_eq!(
        adoption(HELD),
        Adoption::Committed,
        "{:?}",
        io.alarms.halted()
    );
    assert!(harness.store.read_init(HELD).unwrap().is_some());
    abort(tasks);
}

#[tokio::test(start_paused = true)]
async fn a_transition_waits_while_its_activation_waits_on_the_serial_lock() {
    const FIRST: u64 = 61_807;
    const NEXT: u64 = 61_808;
    let (held_tx, held) = std::sync::mpsc::channel();
    let (go_tx, go) = std::sync::mpsc::channel::<()>();
    let first = std::thread::spawn(move || {
        let mut runtime = tokio::runtime::Builder::new_current_thread();
        let runtime = runtime.enable_all().start_paused(true).build().unwrap();
        runtime.block_on(async move {
            let harness = fresh_on(FIRST);
            harness.gate.acquired();
            let _selected = test_override::force_candidates(&[(FIRST, CodexTui)]);
            test_hook::set(FIRST, Step::BeforeWrite, move || {
                held_tx.send(()).unwrap();
                go.recv().unwrap();
                Ok(())
            });
            let (io, ready) = (TestIo::over(&harness), Arc::new(Readiness::default()));
            let _tasks = start_codex(&harness, &io, &ready);
            polls(3).await;
            harness.store.read_init(FIRST).unwrap().is_some()
        })
    });
    held.recv_timeout(WATCHDOG)
        .expect("FIRST holds the serial lock");
    let harness = fresh_on(NEXT);
    harness.gate.acquired();
    let _selected = test_override::force_candidates(&[(NEXT, CodexTui)]);
    let (observer, changing) = (Arc::clone(&harness.gate), Arc::clone(&harness.gate));
    let (entered_tx, entered) = std::sync::mpsc::channel();
    test_hook::set(NEXT, Step::BeforeLock, move || {
        let locked = std::thread::spawn(move || observer.locked_for_test());
        entered_tx.send(locked.join().unwrap()).unwrap();
        Ok(())
    });
    let transition = std::thread::spawn(move || {
        let locked = entered
            .recv_timeout(WATCHDOG)
            .expect("NEXT began its activation");
        let (asked_tx, asked) = std::sync::mpsc::channel();
        let lost = std::thread::spawn(move || {
            let at = std::time::Instant::now();
            asked_tx.send(()).unwrap();
            changing.lost();
            let _ = asked_tx.send(());
            at.elapsed()
        });
        asked.recv().unwrap();
        let waited = matches!(
            asked.recv_timeout(Duration::from_millis(200)),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout)
        );
        go_tx.send(()).unwrap();
        (locked, waited, lost.join().unwrap())
    });
    let (io, ready) = (TestIo::over(&harness), Arc::new(Readiness::default()));
    let _tasks = start_codex(&harness, &io, &ready);
    polls(3).await;
    let (locked, waited, took) = transition.join().unwrap();
    assert!(locked, "NEXT activates under its gate's admission");
    assert!(
        waited,
        "the transition waited while FIRST held the serial lock"
    );
    eprintln!("[first_init] the lease transition waited {took:?}");
    assert!(first.join().unwrap(), "FIRST committed");
    assert!(harness.store.read_init(NEXT).unwrap().is_some());
    let lost = crate::services::tui_o::ownership::GatewayOwnership::Lost;
    assert_eq!(harness.gate.current(), lost);
}

#[cfg(unix)]
enum ColdBinding {
    Bound,
    Pending,
    SessionlessStartup,
}

#[cfg(unix)]
async fn cold_claude_boot(channel: u64, binding: ColdBinding) {
    use crate::services::tui_o::writer::{ProducerObservation, ProducerPresence};
    use crate::services::tui_prompt_dedupe::binding_context::PreparedIncarnation;

    let runtime = crate::config::TestRuntimeRootGuard::new();
    let hosts = crate::config::session_hosts::force_for_test(None, &[(channel, "local")]);
    let config = serde_json::from_value(serde_json::json!({
        "server": {},
        "agents": [{"id": "c", "name": "C",
            "channels": {"claude": {"id": channel.to_string(), "runtime": "tui"}}}],
        "tui_o": {"writer": {"channels": [channel], "late_adopt": true},
            "turn": {"channels": [channel]}}
    }))
    .unwrap();
    let initial = |_: &_, _| {
        Ok(std::collections::BTreeMap::from([(
            channel,
            Adoption::Pending,
        )]))
    };
    let boot = BootChannels::validate(&config)
        .unwrap()
        .seeded_for_test(&config, initial)
        .unwrap();
    let selected = test_override::force_boot(boot);
    let harness = Harness::before_adoption(channel);
    let root = harness._runtime.path();
    let pending = matches!(binding, ColdBinding::Pending);
    let sessionless = matches!(binding, ColdBinding::SessionlessStartup);
    let tmux = format!("expired-first-init-{channel}");
    let old_native = uuid::Uuid::new_v4().to_string();
    let path = root.join(format!("{old_native}.jsonl"));
    std::fs::write(&path, row("old", "expired output")).unwrap();
    let old = source_id_for(if sessionless { "" } else { &old_native }, &path).unwrap();
    std::fs::remove_file(&path).unwrap();

    let prepare = |native: &str| {
        PreparedIncarnation::prepare_at(
            "claude",
            &tmux,
            Some(channel),
            Some(native),
            false,
            Some(root.to_owned()),
        )
        .unwrap()
        .context
        .execution_nonce
    };
    let bind = |seq, new, old, nonce: &str| {
        let event = p5::BindingEvent {
            seq,
            channel_id: channel,
            provider: "claude".into(),
            tmux_session: tmux.clone(),
            execution_nonce: Some(nonce.into()),
            old,
            new,
            cause: p5::BindingCause::Startup,
            parent_hint: None,
            evidence: p5::BindingEvidence {
                hook_event: (!sessionless).then(|| "SessionStart".into()),
                received_at: Utc::now(),
            },
            committed_at: Utc::now(),
        };
        let mut bytes = serde_json::to_vec(&event).unwrap();
        bytes.push(b'\n');
        bytes
    };
    let mut retired = if sessionless {
        uuid::Uuid::new_v4().simple().to_string()
    } else {
        prepare(&old_native)
    };
    let mut history = bind(1, p5::BindingTarget::Source(old.clone()), None, &retired);
    if pending {
        let session = uuid::Uuid::new_v4().to_string();
        let pending_path = root.join(format!("{session}.jsonl"));
        retired = prepare(&session);
        history.extend(bind(
            2,
            p5::BindingTarget::Pending {
                payload_session_id: session,
                payload_transcript_path: Some(pending_path.display().to_string()),
            },
            Some(old.clone()),
            &retired,
        ));
    }
    p5_log(root, channel, &history);

    harness.gate.acquired();
    let io = TestIo::for_late_adoption(&harness);
    if !sessionless {
        *io.producer.lock().unwrap() = ProducerObservation {
            presence: ProducerPresence::Absent,
            incarnation: Some(retired),
        };
    }
    let readiness = Arc::new(Readiness::default());
    assert!(cutover::intake_route::prelaunch_reserved(channel));
    let changed = Arc::new(AtomicBool::new(false));
    if pending {
        let gate = Arc::clone(&harness.gate);
        let seen = Arc::clone(&changed);
        test_hook::set(channel, Step::BeforeAdmit, move || {
            gate.uncertain_for_test();
            assert!(gate.reacquired().is_some());
            seen.store(true, Ordering::SeqCst);
            Ok(())
        });
    }
    let tasks = hosted(&harness, &io, true, &readiness);
    polls(3).await;
    if sessionless {
        for presence in [ProducerPresence::Present, ProducerPresence::Absent] {
            assert_eq!(adoption(channel), Adoption::Deferred);
            assert!(!readiness.accepts(channel));
            io.producer.lock().unwrap().presence = presence;
            tokio::time::advance(Duration::from_secs(6)).await;
            polls(3).await;
        }
    }
    if pending {
        assert!(changed.load(Ordering::SeqCst));
        assert_eq!(harness.store.read_init(channel).unwrap(), None);
        assert!(!readiness.accepts(channel));
        tokio::time::sleep(Duration::from_secs(6)).await;
        polls(3).await;
    }
    assert_eq!(
        adoption(channel),
        Adoption::Committed,
        "{:?}",
        io.alarms.halted()
    );
    assert!(readiness.accepts(channel), "{:?}", io.alarms.halted());
    let floor = 1 + u64::from(pending);
    let init = harness.store.read_init(channel).unwrap().unwrap();
    assert_eq!(init.initial_binding_seq, Some(floor));
    assert!(init.sources.is_empty());
    assert_eq!(
        harness.store.peek_binding_checkpoint(channel).unwrap(),
        Some(floor)
    );

    let native = uuid::Uuid::new_v4().to_string();
    let new = root.join(format!("{native}.jsonl"));
    let prompt = serde_json::json!({"type":"user", "sessionId":native, "uuid":"new-input",
        "message":{"role":"user", "content":"next input"}});
    std::fs::write(&new, format!("{prompt}\n")).unwrap();
    let payload = serde_json::json!({"source":"startup"});
    let hook = p5::HookSignal::from_payload_for_test("session_start", &payload);
    let proposal = p5::Proposal {
        channel_id: channel,
        provider: "claude",
        tmux_session: &tmux,
        session_id: Some(&native),
        path: new.to_str().unwrap(),
        replaced: None,
        cause: p5::CauseSource::Hook(hook.cause_for_test()),
        hook: Some(&hook),
    };
    assert_eq!(
        p5::record_source(&proposal).unwrap(),
        p5::Committed::Appended
    );
    polls(3).await;
    append(
        &new,
        &[
            row("fresh", "fresh output"),
            b"{\"type\":\"system\",\"subtype\":\"turn_duration\",\"durationMs\":5}\n".to_vec(),
        ]
        .concat(),
    );
    polls(3).await;
    let bodies = harness
        .port
        .posts()
        .into_iter()
        .filter(|post| post != "-# ✅ 완료")
        .collect::<Vec<_>>();
    assert_eq!(bodies, ["fresh output"], "{:?}", io.alarms.halted());
    assert!(io.alarms.halted().is_empty());
    assert!(
        harness
            .store
            .peek_cursors(channel)
            .unwrap()
            .iter()
            .all(|cursor| cursor.source != old)
    );
    abort(tasks);
    drop((selected, hosts, runtime));
}

#[cfg(unix)]
#[tokio::test(start_paused = true)]
async fn a_deleted_bound_claude_source_at_boot_admits_and_posts_only_the_next_launch() {
    cold_claude_boot(9_299_101, ColdBinding::Bound).await;
}

#[cfg(unix)]
#[tokio::test(start_paused = true)]
async fn a_deleted_bound_claude_source_plus_dead_pending_does_not_hold_the_next_launch() {
    cold_claude_boot(9_299_102, ColdBinding::Pending).await;
}

#[cfg(unix)]
#[tokio::test(start_paused = true)]
async fn deleted_sessionless_startup_without_incarnation_posts_only_the_next_launch() {
    cold_claude_boot(9_299_103, ColdBinding::SessionlessStartup).await;
}

#[cfg(unix)]
#[test]
fn a_retired_hosted_pending_closes_the_older_own_pane_prefix_at_boot() {
    use crate::services::tui_o::writer::binding::{
        BindingCause, BindingEvent, BindingEvidence, BindingRecord, BindingTarget,
    };
    use crate::services::tui_o::writer::host::first_init_test_support::{
        only_dead_pending, prelaunch_needs_absence,
    };
    use crate::services::tui_prompt_dedupe::binding_context::PreparedIncarnation;

    const CHANNEL: u64 = 9_299_103;
    let root = crate::config::TestRuntimeRootGuard::new();
    let pane = "expired-before-a-second-hosted-execution";
    let prepare = |native| {
        PreparedIncarnation::prepare_at(
            "claude",
            pane,
            Some(CHANNEL),
            Some(native),
            false,
            Some(root.path().to_owned()),
        )
        .unwrap()
    };
    let (old, next) = (prepare("old"), prepare("next"));
    let path = root.path().join("old.jsonl");
    std::fs::write(&path, b"old file that was already settled").unwrap();
    let source = source_id_for("old", &path).unwrap();
    std::fs::remove_file(path).unwrap();
    let pending_path = root.path().join("next.jsonl");
    let bind = |seq, nonce: &str, old, new| BindingEvent {
        seq,
        channel_id: CHANNEL,
        provider: ShadowProvider::Claude,
        tmux_session: pane.into(),
        execution_nonce: nonce.into(),
        committed_at: Utc::now(),
        record: BindingRecord::Bound {
            old,
            new,
            cause: BindingCause::Startup,
            parent_hint: None,
            evidence: BindingEvidence {
                hook_event: String::new(),
                received_at: Utc::now(),
                reclaims: false,
            },
        },
    };
    let nonce = next.context.execution_nonce.as_str();
    crate::services::tmux_common::spawn_markers::stamp_spawn_markers(pane, Some(&next)).unwrap();
    let mut events = [
        bind(
            1,
            &old.context.execution_nonce,
            None,
            BindingTarget::Source(source.clone()),
        ),
        bind(
            2,
            nonce,
            Some(source),
            BindingTarget::Pending {
                payload_session_id: "next".into(),
                payload_transcript_path: pending_path.clone(),
            },
        ),
    ];
    let held = |events: &[BindingEvent], end| !only_dead_pending(events, CHANNEL, end);
    assert!(held(&events, None));
    assert!(held(&events, Some(old.context.execution_nonce.as_str())));
    assert!(!held(&events, Some(nonce)));
    std::fs::write(&pending_path, b"").unwrap();
    assert!(prelaunch_needs_absence(&events));
    assert!(!held(&events, Some(nonce)));
    std::fs::write(&pending_path, b"unsettled bytes").unwrap();
    assert!(held(&events, Some(nonce)));
    std::fs::remove_file(pending_path).unwrap();
    events[0].tmux_session.push_str("-foreign");
    assert!(held(&events, Some(nonce)));
}

#[path = "host_codex_takeover_tests.rs"]
mod codex_takeover;

#[path = "host_claude_takeover_tests.rs"]
mod claude_takeover;
