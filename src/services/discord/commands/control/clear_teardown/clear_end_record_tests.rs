//! A clear records a Claude pane's end for O only once it confirmed that end, without taking the
//! pane's source authority twice; any other end leaves no record.

use crate::services::session_host;
use std::os::unix::process::CommandExt;
use std::path::Path;

use poise::serenity_prelude::ChannelId;

use super::*;
use crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui;
use crate::services::provider_teardown::test_support::FakeTmux;
use crate::services::tui_o::store::clear_end;
use crate::services::tui_prompt_dedupe::binding_context::{BindingContext, PreparedIncarnation};
use crate::services::tui_prompt_dedupe::binding_events::{self as p5, BindingTarget};
use crate::services::tui_prompt_dedupe::{self as dedupe, TuiRuntimeBinding};

/// A live Claude pane of its own channel: a process tmux reports as the pane, the execution's
/// launch context and spawn nonce, and the source its binding log names.
struct Pane {
    channel: u64,
    tmux: String,
    nonce: String,
    pid: u32,
    fake: FakeTmux,
}

fn binding(path: &Path, session: &str) -> TuiRuntimeBinding {
    TuiRuntimeBinding {
        runtime_kind: ClaudeTui,
        output_path: path.display().to_string(),
        relay_output_path: None,
        input_fifo_path: None,
        session_id: Some(session.to_owned()),
        last_offset: 0,
        relay_last_offset: None,
    }
}

impl Pane {
    fn start(dir: &Path) -> Self {
        let id = uuid::Uuid::new_v4();
        let channel = 1_479_671_305_342_000_000 + u64::from(id.as_fields().1);
        let tmux = ProviderKind::Claude
            .build_tmux_session_name(&format!("adk-clear-record-{}", id.simple()));
        let fake = FakeTmux::install(&tmux);
        fake.become_missing_after_kill();
        let mut child = std::process::Command::new("/bin/sleep")
            .arg("30")
            .process_group(0)
            .spawn()
            .unwrap();
        let pid = child.id();
        std::thread::spawn(move || child.wait());
        fake.run_pane(pid);
        let nonce = uuid::Uuid::new_v4().simple().to_string();
        PreparedIncarnation::create(BindingContext {
            schema: 1,
            provider: "claude".into(),
            created_at: chrono::Utc::now(),
            execution_nonce: nonce.clone(),
            tmux_session: tmux.clone(),
            channel_id: Some(channel),
            owner_runtime_root: session_host::current_tmux_owner_marker(),
            host: None,
            expected_native_session_id: Some("s1".into()),
            launch_mode: "fresh".into(),
            provider_root: None,
            first_prompt_digest: None,
            source_policy: None,
            resume_start: None,
        })
        .unwrap();
        std::fs::write(
            session_host::session_temp_path(&tmux, "spawn_nonce"),
            &nonce,
        )
        .unwrap();
        let transcript = dir.join(format!("{}.jsonl", id.simple()));
        std::fs::write(&transcript, b"{}\n").unwrap();
        dedupe::register_tmux_channel(&tmux, channel);
        dedupe::register_provider_session("claude", "s1", &tmux);
        dedupe::register_launched_tmux_runtime_binding(&tmux, binding(&transcript, "s1"));
        assert_eq!(p5::binding_events_since(channel, 0).unwrap().len(), 1);
        Self {
            channel,
            tmux,
            nonce,
            pid,
            fake,
        }
    }

    /// Runs the clear's session end, returning the source authority it would have contended on.
    fn end(&self, provider: ProviderKind, guarded: bool) -> Option<String> {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        session_host::source_authority_contention_key_for_tests(|| {
            runtime.block_on(async {
                let shared =
                    crate::services::discord::make_shared_data_for_tests_with_storage(None);
                let lock = Arc::new(tokio::sync::Mutex::new(()));
                let guard = guarded.then(|| lock.try_lock_owned().unwrap());
                let session = (Some(self.tmux.as_str()), None);
                let mut report = ClearReport::default();
                let channel = ChannelId::new(self.channel);
                let epoch = crate::services::herdr_launch::clear_epoch::begin_clear(
                    provider.as_str(),
                    &shared.token_hash,
                    self.channel,
                );
                end_session(
                    &shared,
                    &provider,
                    channel,
                    session,
                    guard,
                    (&epoch, false),
                    &mut report,
                )
                .await;
            })
        })
    }

    fn records(&self) -> Vec<clear_end::ClearEnd> {
        clear_end::read(&crate::config::runtime_root().unwrap(), self.channel).unwrap()
    }
}

impl Drop for Pane {
    fn drop(&mut self) {
        let _ = std::process::Command::new("/bin/kill")
            .args(["-9", &self.pid.to_string()])
            .output();
    }
}

#[test]
fn only_a_confirmed_claude_pane_end_is_recorded() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let _state = dedupe::TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let _rotations = dedupe::lock_claude_session_rotations_for_tests();
    dedupe::reset_state_for_tests();
    let logs = tempfile::tempdir().unwrap();
    p5::set_test_root(Some(logs.path()));
    let cases = [
        "confirmed",
        "lost_kill_ack",
        "unguarded",
        "codex",
        "survivor",
        "rebound",
    ];
    for case in cases {
        let pane = Pane::start(logs.path());
        let provider = match case {
            "codex" => ProviderKind::Codex,
            _ => ProviderKind::Claude,
        };
        match case {
            "lost_kill_ack" => pane.fake.lose_kill_ack_after_exit(),
            "survivor" => pane.fake.keep_pane_alive(),
            "rebound" => pane.fake.hold_kills(),
            _ => {}
        }
        let contended = std::thread::scope(|scope| {
            if case == "rebound" {
                // The pane binds a new source while its kill is still in flight.
                scope.spawn(|| {
                    while !pane.fake.killing() {
                        std::thread::sleep(std::time::Duration::from_millis(10));
                    }
                    p5::set_test_root(Some(logs.path()));
                    let next = logs.path().join(format!("{}-next.jsonl", pane.nonce));
                    std::fs::write(&next, b"{}\n").unwrap();
                    dedupe::register_launched_tmux_runtime_binding(
                        &pane.tmux,
                        binding(&next, "s2"),
                    );
                    p5::set_test_root(None);
                    pane.fake.release_kills();
                });
            }
            pane.end(provider, case != "unguarded")
        });
        assert_eq!(
            contended, None,
            "{case}: the source authority is never taken twice"
        );
        let records = pane.records();
        if case == "rebound" {
            assert_eq!(p5::binding_events_since(pane.channel, 0).unwrap().len(), 2);
        }
        if case != "confirmed" {
            assert_eq!(records, [], "{case}");
            continue;
        }
        let logged = p5::binding_events_since(pane.channel, 0).unwrap();
        let BindingTarget::Source(source) = &logged[0].new else {
            panic!("the launch logged its source");
        };
        let [record] = records.as_slice() else {
            panic!("one record: {records:?}");
        };
        assert_eq!(
            (
                record.provider.as_str(),
                record.tmux_session.as_str(),
                record.basis.as_str()
            ),
            ("claude", pane.tmux.as_str(), "confirmed_clear")
        );
        assert_eq!(
            (
                &record.source,
                record.execution_nonce.as_str(),
                record.binding_seq
            ),
            (source, pane.nonce.as_str(), 1)
        );
    }
    p5::set_test_root(None);
}

#[tokio::test(start_paused = true)]
async fn herdr_claude_clear_records_confirmed_clear_end_and_keeps_reader_count_bounded() {
    use crate::config::{TestEnvVarGuard, set_agentdesk_root_for_test};
    use crate::db::dispatched_sessions::hosted_execution::{
        ExpectedExecution, HostedExecution, HostedLocation, HostedOwner, HostedState, ProcessStamp,
        SourceRef,
    };
    use crate::services::tui_o::shadow::{ShadowProvider, SourceId, binding_reader::source_id_for};
    use crate::services::tui_o::store::spool::source_key;
    use crate::services::tui_o::writer::{
        WriterAlarm,
        binding::BindingLog,
        pieces::UnitDeriver,
        rotation::{RETIRE_QUIET, Sources},
        test_support::{row, switched_over_on},
    };
    use std::cell::Cell;
    use std::collections::VecDeque;
    use std::ffi::OsStr;
    use std::io::Write;
    use std::time::SystemTime;

    let channel = 1_479_671_305_342_000_000 + u64::from(uuid::Uuid::new_v4().as_fields().0);
    let (harness, _, initial) = switched_over_on(channel, &row("m0", "initial"));
    let root = harness._runtime.path();
    let _runtime = set_agentdesk_root_for_test(root);
    let _config = TestEnvVarGuard::set_path_after_shared_test_env_lock(
        "AGENTDESK_CONFIG",
        &root.join("fixture-config.yaml"),
    );
    let _host = TestEnvVarGuard::set_value_after_shared_test_env_lock(
        "AGENTDESK_INSTANCE_ID",
        OsStr::new("clear-proof-test"),
    );
    struct BindingRoot(Option<std::path::PathBuf>);
    impl Drop for BindingRoot {
        fn drop(&mut self) {
            p5::set_test_root(self.0.as_deref());
        }
    }
    let _binding_root = BindingRoot(p5::test_root());
    p5::set_test_root(Some(root));
    let log = p5::log_path(channel).unwrap().unwrap();
    std::fs::create_dir_all(log.parent().unwrap()).unwrap();

    let runtime_root = session_host::current_tmux_owner_marker();
    let host = dedupe::binding_context::stable_host_identity().unwrap();
    let logical = format!("clear-proof-{channel}");
    let execution_for = |source: &SourceId| {
        let nonce = uuid::Uuid::new_v4().simple().to_string();
        PreparedIncarnation::create(BindingContext {
            schema: 1,
            provider: "claude".into(),
            created_at: chrono::Utc::now(),
            execution_nonce: nonce.clone(),
            tmux_session: logical.clone(),
            channel_id: Some(channel),
            owner_runtime_root: runtime_root.clone(),
            host: Some(host.clone()),
            expected_native_session_id: Some(source.session_id.clone()),
            launch_mode: "fresh".into(),
            provider_root: None,
            first_prompt_digest: None,
            source_policy: None,
            resume_start: None,
        })
        .unwrap();
        let owner = HostedOwner {
            provider: "claude".into(),
            discord_token_hash: "test".into(),
            channel_id: channel.to_string(),
            logical_key: logical.clone(),
            owner_node: host.clone(),
            runtime_root: runtime_root.clone(),
        };
        let source_ref = SourceRef {
            runtime_root: runtime_root.clone(),
            channel: channel.to_string(),
            provider: "claude".into(),
            logical_key: logical.clone(),
            execution_nonce: nonce.clone(),
            initial_source: Some(source_key(source)),
            baseline_event_seq: None,
        };
        let mut execution = HostedExecution::pending(owner, nonce.clone(), source_ref);
        execution.state = HostedState::Bound;
        execution.location = Some(HostedLocation {
            host: "herdr".into(),
            execution_node: host.clone(),
            endpoint_config_key: "proof-test".into(),
            socket_addr: root.join("fixture.sock").display().to_string(),
            named_session: "proof-test".into(),
            pane_id: "%1".into(),
        });
        execution.expected = Some(ExpectedExecution {
            binding_provider: "claude".into(),
            binding_nonce: nonce,
            root: ProcessStamp {
                pid: 1,
                start: "fixture-root".into(),
            },
            provider_process: ProcessStamp {
                pid: 2,
                start: "fixture-claude".into(),
            },
            provenance: "fixture".into(),
        });
        execution
    };

    let seq = Cell::new(0);
    let hook = Cell::new("SessionStart");
    let bind =
        |event_channel, execution: &HostedExecution, old: Option<SourceId>, new: BindingTarget| {
            seq.set(seq.get() + 1);
            let at = chrono::Utc::now();
            let event = p5::BindingEvent {
                seq: seq.get(),
                channel_id: event_channel,
                provider: "claude".into(),
                tmux_session: logical.clone(),
                execution_nonce: Some(execution.execution_nonce.clone()),
                old,
                new,
                cause: p5::BindingCause::Startup,
                parent_hint: None,
                evidence: p5::BindingEvidence {
                    hook_event: Some(hook.get().into()),
                    received_at: at,
                },
                committed_at: at,
            };
            let mut file = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&log)
                .unwrap();
            let mut logged = serde_json::to_value(&event).unwrap();
            logged["verified"] = true.into();
            logged["published_at"] = serde_json::json!(at);
            serde_json::to_writer(&mut file, &logged).unwrap();
            writeln!(&mut file).unwrap();
            event.seq
        };

    let (mut current, mut execution) = (initial.clone(), execution_for(&initial));
    let mut settled = bind(
        channel,
        &execution,
        None,
        BindingTarget::Source(current.clone()),
    );
    let bindings = Arc::new(BindingLog);
    let mut writer = harness.writer();
    let mut sources = Sources::new(channel, ShadowProvider::Claude, bindings.clone());
    let mut deriver = UnitDeriver::new(channel, ShadowProvider::Claude);
    let mut owed = VecDeque::new();
    sources
        .resume(&mut writer, &mut deriver, &mut owed)
        .unwrap();
    sources.follow(&mut writer).unwrap();

    let mut pending = execution.clone();
    pending.state = HostedState::Pending;
    pending.location = None;
    pending.expected = None;
    let wrong_nonce = execution_for(&current);
    record_herdr_end(channel, &pending).unwrap();
    record_herdr_end(channel, &wrong_nonce).unwrap();
    assert!(clear_end::read(root, channel).unwrap().is_empty());

    for restart in 1..=5 {
        record_herdr_end(channel, &execution).unwrap();
        let mut retired = execution.clone();
        retired.state = HostedState::Retired;
        record_herdr_end(channel, &retired).unwrap();
        let records = clear_end::read(root, channel).unwrap();
        assert_eq!(records.len(), restart);
        let end = records.last().unwrap();
        assert_eq!(end.basis, "confirmed_clear");
        assert_eq!(end.execution_nonce, execution.execution_nonce);
        assert_eq!(end.binding_seq, settled);
        assert_eq!(end.source, current);

        let name = format!("s{}", restart + 1);
        let path = root.join(format!("{name}.jsonl"));
        std::fs::write(&path, row(&format!("m{restart}"), "fresh")).unwrap();
        let next = source_id_for(&name, &path).unwrap();
        let successor = execution_for(&next);
        let pending_seq = bind(
            channel,
            &successor,
            Some(current.clone()),
            BindingTarget::Pending {
                payload_session_id: name,
                payload_transcript_path: Some(path.display().to_string()),
            },
        );
        settled = bind(
            channel,
            &successor,
            Some(current.clone()),
            BindingTarget::Resolved {
                pending_seq,
                source: next.clone(),
            },
        );

        drop(sources);
        drop(writer);
        writer = harness.writer();
        p5::forget_channel_for_tests(channel);
        sources = Sources::new(channel, ShadowProvider::Claude, bindings.clone());
        deriver = UnitDeriver::new(channel, ShadowProvider::Claude);
        owed.clear();
        sources
            .resume(&mut writer, &mut deriver, &mut owed)
            .unwrap();
        sources.follow(&mut writer).unwrap();
        let rotation = writer.store().rotation().unwrap();
        assert_eq!(
            rotation.successors[&source_key(&current)].proof,
            Some(pending_seq)
        );
        assert!(writer.store().cursors().filter(|c| !c.retired).count() <= 2);

        sources
            .capture(&mut writer, &mut deriver, &mut owed)
            .unwrap();
        let now = SystemTime::now();
        sources.tend_at(&mut writer, now).unwrap();
        assert!(!writer.store().cursor(&current).unwrap().retired);
        tokio::time::advance(RETIRE_QUIET).await;
        sources.tend_at(&mut writer, now + RETIRE_QUIET).unwrap();
        assert!(writer.store().cursor(&current).unwrap().retired);
        assert_eq!(writer.store().cursors().filter(|c| !c.retired).count(), 1);
        (current, execution) = (next, successor);
    }
    let valid_len = std::fs::metadata(&log).unwrap().len();
    let invalid = bind(
        channel + 1,
        &execution,
        Some(current.clone()),
        BindingTarget::Source(current.clone()),
    );
    record_herdr_end(channel, &execution).unwrap();
    assert_eq!(clear_end::read(root, channel).unwrap().len(), 5);
    std::fs::OpenOptions::new()
        .write(true)
        .open(&log)
        .unwrap()
        .set_len(valid_len)
        .unwrap();
    p5::forget_channel_for_tests(channel);
    seq.set(invalid - 1);
    bind(
        channel,
        &execution,
        Some(current.clone()),
        BindingTarget::Pending {
            payload_session_id: "open".into(),
            payload_transcript_path: None,
        },
    );
    record_herdr_end(channel, &execution).unwrap();
    assert_eq!(clear_end::read(root, channel).unwrap().len(), 5);
    bind(
        channel,
        &execution,
        Some(current.clone()),
        BindingTarget::Source(current.clone()),
    );
    record_herdr_end(channel, &execution).unwrap();
    assert_eq!(clear_end::read(root, channel).unwrap().len(), 5);
    let pending_seq = bind(
        channel,
        &execution,
        Some(current.clone()),
        BindingTarget::Pending {
            payload_session_id: current.session_id.clone(),
            payload_transcript_path: Some(current.path.display().to_string()),
        },
    );
    let resolved = bind(
        channel,
        &execution,
        Some(current.clone()),
        BindingTarget::Resolved {
            pending_seq,
            source: current.clone(),
        },
    );
    record_herdr_end(channel, &execution).unwrap();
    let records = clear_end::read(root, channel).unwrap();
    assert_eq!(records.len(), 6);
    assert_eq!(records.last().unwrap().binding_seq, resolved);
    for (old, event, count) in [
        (&current, "SessionStart", 7),
        (&initial, "user_prompt_submit", 8),
    ] {
        bind(
            channel,
            &execution,
            Some(old.clone()),
            BindingTarget::Pending {
                payload_session_id: "waiting".into(),
                payload_transcript_path: None,
            },
        );
        hook.set(event);
        let settled = bind(
            channel,
            &execution,
            Some(old.clone()),
            BindingTarget::Source(initial.clone()),
        );
        record_herdr_end(channel, &execution).unwrap();
        let records = clear_end::read(root, channel).unwrap();
        assert_eq!(records.len(), count);
        assert_eq!(records.last().unwrap().binding_seq, settled);
    }
    assert!(
        !harness
            .alarms
            .taken()
            .iter()
            .any(|alarm| matches!(alarm, WriterAlarm::TooManyReaders { .. }))
    );
}
