//! Late binding, transient refusal, rotation and live OFF use the actual managed host.

use super::*;
use crate::config::Config;
use crate::services::tui_o::channel_policy;
use crate::services::tui_o::writer::host::{ManagedWriterHandle, start_managed};
use std::time::Duration;

pub(super) const GATEWAY: &str = "late-adopt-gateway";
pub(super) const WORKER: &str = "late-adopt-worker";

pub(super) fn config(foreign: bool) -> Config {
    serde_json::from_value(serde_json::json!({
        "server": {},
        "cluster": {
            "enabled": true,
            "instance_id": if foreign { WORKER } else { GATEWAY },
            "gateway_preferred_instance_id": GATEWAY
        },
        "tui_o": {"writer": {"channels": [CHANNEL], "late_adopt": true}},
        "agents": [{"id": "late", "name": "Late", "channels": {
            "claude": {"id": CHANNEL.to_string(), "runtime": "tui"}
        }}]
    }))
    .unwrap()
}

/// Never installs a state by hand: seed the actual temporary store through production code.
pub(super) fn seed(harness: &Harness, foreign: bool) -> test_override::ChannelsGuard {
    let config = config(foreign);
    let snapshot = BootChannels::validate(&config)
        .unwrap()
        .seeded_for_test(&config, |channels, _| {
            Ok(channel_policy::stored(
                Some(harness._runtime.path()),
                channels,
            ))
        })
        .unwrap();
    crate::config_live_reload::install(config);
    test_override::force_boot(snapshot)
}

pub(super) fn closed() -> Vec<u8> {
    let row = serde_json::json!({"type":"system", "subtype":"turn_duration", "durationMs":5});
    format!("{row}\n").into_bytes()
}

struct Late {
    harness: Harness,
    path: PathBuf,
    io: Arc<TestIo>,
    ready: Arc<Readiness>,
    _boot: test_override::ChannelsGuard,
}

impl Late {
    fn new() -> Self {
        let (harness, path) = fresh(|_| Vec::new());
        harness.gate.acquired();
        let boot = seed(&harness, false);
        let io = TestIo::over(&harness);
        io.late_enabled.store(true, Ordering::SeqCst);
        Self {
            harness,
            path,
            io,
            ready: Arc::default(),
            _boot: boot,
        }
    }

    fn start(&self) -> ManagedWriterHandle {
        p5::set_test_root(Some(self.harness._runtime.path()));
        let mut handles = start_managed(
            ShadowProvider::Claude,
            true,
            cutover::boot_ownership(),
            || HostParts {
                io: self.io.clone(),
                runtime_root: Some(root(&self.harness)),
                gate: self.harness.gate.clone(),
                readiness: self.ready.clone(),
            },
        );
        assert_eq!(handles.len(), 1);
        handles.pop().unwrap()
    }

    async fn adopted(&self) {
        for _ in 0..16 {
            tokio::time::sleep(Duration::from_secs(5)).await;
            tokio::task::yield_now().await;
            if self.ready.accepts(CHANNEL) {
                return;
            }
        }
        panic!(
            "same host did not become ready: {:?}, {:?}",
            adoption(CHANNEL),
            self.io.alarms.0.lock().unwrap()
        );
    }

    async fn assert_new_once(&self, end: u64) {
        self.adopted().await;
        assert_eq!(adoption(CHANNEL), Adoption::Committed);
        let init = self.harness.store.read_init(CHANNEL).unwrap().unwrap();
        assert_eq!(init.sources[0].delivery_start, end);
        assert!(
            self.harness.port.posts().is_empty(),
            "delivered history was reposted"
        );
        append(&self.path, &row("late-new", "unique new payload"));
        polls(3).await;
        assert_eq!(self.harness.port.posts(), ["unique new payload"]);
    }
}

#[cfg(unix)]
#[tokio::test(start_paused = true)]
async fn late_claude_first_output_after_failed_first_session() {
    if !test_override::isolated_binding_case(concat!(
        module_path!(),
        "::late_claude_first_output_after_failed_first_session"
    )) {
        return;
    }
    use crate::services::provider::ProviderKind;
    use crate::services::tmux_common as tc;
    use crate::services::tui_o::store::clear_end::{self, Appended, ClearEnd};
    use crate::services::tui_prompt_dedupe::binding_context::{
        PreparedIncarnation, SpawnNonceMarker, observe_spawn_nonce_marker, stable_host_identity,
    };
    use crate::test_support::wait::{WAIT_CAP, await_within, join_within};

    for (before_start, old_output) in [(true, false), (false, false), (false, true)] {
        let f = Late::new();
        let runtime = f.harness._runtime.path();
        let _root = crate::config::set_agentdesk_root_for_test(runtime);
        p5::set_test_root(Some(runtime));
        let tmux = ProviderKind::Claude.build_tmux_session_name("first-writer-end");
        let mut predecessor = std::process::Command::new(if before_start {
            "/usr/bin/true"
        } else {
            "/bin/cat"
        })
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .spawn()
        .unwrap();
        if before_start {
            assert!(predecessor.wait().unwrap().success());
        } else {
            assert!(predecessor.try_wait().unwrap().is_none());
        }
        let bind = |session: &str, path: &Path| {
            let launch = PreparedIncarnation::prepare_pinned(
                "claude",
                &tmux,
                Some(CHANNEL),
                Some(session),
                false,
                Some(runtime.to_owned()),
                (None, None),
            )
            .unwrap();

            launch
                .finish_spawn(tc::spawn_markers::stamp_spawn_markers(&tmux, Some(&launch)))
                .unwrap();
            let result = p5::record_source(&p5::Proposal {
                channel_id: CHANNEL,
                provider: "claude",
                tmux_session: &tmux,
                session_id: Some(session),
                path: path.to_str().unwrap(),
                replaced: None,
                cause: p5::CauseSource::Launch,
                hook: None,
            });
            assert_eq!(result.unwrap(), p5::Committed::Appended);
        };
        let end_predecessor = move |logical: &str| {
            drop(predecessor.stdin.take());
            let waiter = std::thread::spawn(move || predecessor.wait());
            assert!(join_within(waiter, WAIT_CAP).unwrap().success());
            let SpawnNonceMarker::Known(execution_nonce) = observe_spawn_nonce_marker(logical)
            else {
                panic!("the predecessor has no execution nonce")
            };
            let (source, binding_seq) =
                p5::claude_fold::settled_pane_source(CHANNEL, logical, Some(&execution_nonce))
                    .unwrap();
            let end = ClearEnd {
                channel: CHANNEL,
                provider: "claude".into(),
                tmux_session: logical.into(),
                execution_nonce,
                source,
                binding_seq,
                host: stable_host_identity(),
                ended_at: chrono::Utc::now(),
                basis: "confirmed_clear".into(),
            };
            assert_eq!(clear_end::append(runtime, end).unwrap(), Appended::Durable);
            {
                let fence = tc::runtime_hint_fence::RuntimeHintFence::acquire(logical).unwrap();
                crate::services::session_host::with_tmux_source_authority(logical, |authority| {
                    tc::cleanup_session_temp_files_under_source_authority(
                        authority, logical, &fence,
                    )
                })
                .unwrap();
            }
            assert_eq!(
                observe_spawn_nonce_marker(logical),
                SpawnNonceMarker::Absent
            );
        };
        let mut retire = Some(end_predecessor);
        let successor = runtime.join("successor.jsonl");
        let bind_successor = || {
            std::fs::write(&successor, b"{\"type\":\"mode\",\"sessionId\":\"s2\"}\n").unwrap();
            bind("s2", &successor);
        };

        if old_output {
            let mut pending: serde_json::Value =
                serde_json::from_slice(&row("old-body", "undelivered predecessor body")).unwrap();
            pending["sessionId"] = serde_json::json!("s1");
            append(&f.path, format!("{pending}\n").as_bytes());
        }
        bind("s1", &f.path);
        if before_start {
            retire.take().unwrap()(&tmux);
            bind_successor();
        }
        let handle = f.start();
        if !before_start {
            polls(1).await;
            assert_eq!(adoption(CHANNEL), Adoption::Deferred);
            assert!(!f.harness.store.has_channel_dir(CHANNEL));
            retire.take().unwrap()(&tmux);
            bind_successor();
        }
        if old_output {
            polls(4).await;
            assert_eq!(adoption(CHANNEL), Adoption::Deferred);
            assert!(!f.harness.store.has_channel_dir(CHANNEL));
            assert!(f.harness.port.posts().is_empty());
        } else {
            f.adopted().await;
            let init = f.harness.store.read_init(CHANNEL).unwrap().unwrap();
            assert_eq!(
                f.harness.store.read_init_origin(CHANNEL).unwrap(),
                crate::services::tui_o::store::InitOrigin::LateClaudeTakeover
            );
            let [source] = init.sources.as_slice() else {
                panic!("first adoption must read only the successor: {init:?}");
            };
            assert_eq!(source.source_id, source_id_for("s2", &successor).unwrap());
            assert_eq!(source.delivery_start, 0);
            append(&successor, &row("successor", "successor's first body"));
            polls(4).await;
            assert_eq!(f.harness.port.posts(), ["successor's first body"]);
        }
        await_within(handle.stop_and_join(), WAIT_CAP)
            .await
            .unwrap();
    }
}

/// Startup binds of `sources` in order, each `old` naming the one before, as restarts log them.
fn startup_binds(f: &Late, sources: &[SourceId]) {
    let mut log = Vec::new();
    for (index, source) in sources.iter().enumerate() {
        let event = p5::BindingEvent {
            seq: index as u64 + 1,
            channel_id: CHANNEL,
            provider: "claude".into(),
            tmux_session: "tmux".into(),
            execution_nonce: None,
            old: index.checked_sub(1).map(|before| sources[before].clone()),
            new: p5::BindingTarget::Source(source.clone()),
            cause: p5::BindingCause::Startup,
            parent_hint: None,
            evidence: p5::BindingEvidence {
                hook_event: Some("SessionStart".into()),
                received_at: chrono::Utc::now(),
            },
            committed_at: chrono::Utc::now(),
        };
        log.extend(serde_json::to_vec(&event).unwrap());
        log.push(b'\n');
    }
    p5_log(f.harness._runtime.path(), CHANNEL, &log);
}

/// A delivered transcript of its own, as one restart left it.
fn delivered_elsewhere(f: &Late, name: &str, session: &str) -> SourceId {
    let path = f.harness._runtime.path().join(format!("{name}.jsonl"));
    std::fs::write(
        &path,
        [row(name, "delivered before a restart"), closed()].concat(),
    )
    .unwrap();
    source_id_for(session, &path).unwrap()
}

/// A log of `rows` restarts logged before this process: one new transcript each, the second with
/// an empty session id, the current one last with Legacy's frontier at its end.
fn restarted(f: &Late, rows: usize) -> (Vec<SourceId>, u64) {
    let mut sources: Vec<SourceId> = (1..rows)
        .map(|index| {
            let session = if index == 2 {
                String::new()
            } else {
                format!("s{index}")
            };
            delivered_elsewhere(f, &format!("restart-{index}"), &session)
        })
        .collect();
    append(&f.path, &row("late-old", "old delivered payload"));
    append(&f.path, &closed());
    let end = std::fs::metadata(&f.path).unwrap().len();
    sources.push(source_id_for(&format!("s{rows}"), &f.path).unwrap());
    startup_binds(f, &sources);
    (sources, end)
}

#[tokio::test(start_paused = true)]
async fn late_adopt_after_clear_without_a_new_turn_starts_at_retained_eof() {
    use crate::test_support::wait::{WAIT_CAP, await_within};

    if !test_override::isolated_binding_case(concat!(
        module_path!(),
        "::late_adopt_after_clear_without_a_new_turn_starts_at_retained_eof"
    )) {
        return;
    }
    let f = Late::new();
    let source = source_id_for("s1", &f.path).unwrap();
    startup_binds(&f, &[source]);
    let history = [row("before-clear", "old payload"), closed()].concat();
    append(&f.path, &history);
    let handle = f.start();
    f.assert_new_once(history.len() as u64).await;
    await_within(handle.stop_and_join(), WAIT_CAP)
        .await
        .unwrap();
}

#[tokio::test(start_paused = true)]
async fn late_adopt_zero_frontier_starts_at_eof_without_reposting() {
    use crate::test_support::wait::{WAIT_CAP, await_within};

    if !test_override::isolated_binding_case(concat!(
        module_path!(),
        "::late_adopt_zero_frontier_starts_at_eof_without_reposting"
    )) {
        return;
    }
    let f = Late::new();
    let source = source_id_for("s1", &f.path).unwrap();
    startup_binds(&f, &[source]);
    let history = [row("late-old", "old delivered payload"), closed()].concat();
    append(&f.path, &history);
    let handle = f.start();
    f.assert_new_once(history.len() as u64).await;
    await_within(handle.stop_and_join(), WAIT_CAP)
        .await
        .unwrap();
}

#[tokio::test(start_paused = true)]
async fn late_adopt_history_logged_before_the_reservation_commits_and_posts_new_once() {
    if !test_override::isolated_binding_case(concat!(
        module_path!(),
        "::late_adopt_history_logged_before_the_reservation_commits_and_posts_new_once"
    )) {
        return;
    }
    let f = Late::new();
    let (sources, end) = restarted(&f, 24);
    let handle = f.start();
    f.assert_new_once(end).await;
    let init = f.harness.store.read_init(CHANNEL).unwrap().unwrap();
    let starts: Vec<_> = (init.sources.iter())
        .map(|source| (source.source_id.clone(), source.delivery_start))
        .collect();
    let len = |source: &SourceId| std::fs::metadata(&source.path).unwrap().len();
    let past = sources[..23]
        .iter()
        .rev()
        .map(|source| (source.clone(), len(source)));
    let expected: Vec<_> = [(sources[23].clone(), end)]
        .into_iter()
        .chain(past)
        .collect();
    assert_eq!(
        starts, expected,
        "every earlier transcript starts at its end"
    );
    handle.stop_and_join().await.unwrap();
    // A restart over the committed store posts neither history nor the delivered body again.
    let _restarted = seed(&f.harness, false);
    assert_eq!(adoption(CHANNEL), Adoption::Committed);
    let handle = f.start();
    append(&f.path, &row("late-after", "after restart payload"));
    polls(3).await;
    assert_eq!(
        f.harness.port.posts(),
        ["unique new payload", "after restart payload"]
    );
    handle.stop_and_join().await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn late_adopt_under_a_busy_legacy_takes_eof_after_the_stall() {
    use crate::test_support::wait::{WAIT_CAP, await_within};

    if !test_override::isolated_binding_case(concat!(
        module_path!(),
        "::late_adopt_under_a_busy_legacy_takes_eof_after_the_stall"
    )) {
        return;
    }
    let f = Late::new();
    f.io.busy.store(true, Ordering::SeqCst);
    let source = source_id_for("s1", &f.path).unwrap();
    startup_binds(&f, std::slice::from_ref(&source));
    let history = [row("late-old", "old payload"), closed()].concat();
    append(&f.path, &history);
    let handle = f.start();
    polls(3).await;
    assert_eq!(adoption(CHANNEL), Adoption::Deferred);
    assert!(f.harness.store.read_init(CHANNEL).unwrap().is_none());
    assert!(f.io.alarms.0.lock().unwrap().is_empty());
    f.io.busy.store(false, Ordering::SeqCst);
    f.assert_new_once(history.len() as u64).await;
    assert!(f.io.alarms.0.lock().unwrap().is_empty());
    await_within(handle.stop_and_join(), WAIT_CAP)
        .await
        .unwrap();
}

#[tokio::test(start_paused = true)]
async fn late_adopt_with_no_bound_source_commits_before_any_turn() {
    use crate::test_support::wait::{WAIT_CAP, await_within};

    if !test_override::isolated_binding_case(concat!(
        module_path!(),
        "::late_adopt_with_no_bound_source_commits_before_any_turn"
    )) {
        return;
    }
    let f = Late::new();
    let handle = f.start();
    f.adopted().await;
    assert_eq!(adoption(CHANNEL), Adoption::Committed);
    let init = f.harness.store.read_init(CHANNEL).unwrap().unwrap();
    assert!(init.sources.is_empty());
    await_within(handle.stop_and_join(), WAIT_CAP)
        .await
        .unwrap();
}
