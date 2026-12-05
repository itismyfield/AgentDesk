use super::*;
use crate::services::discord::make_shared_data_for_tests;

#[cfg(unix)]
#[path = "post_terminal_disposal_tests/compact_summary_tests.rs"]
mod compact_summary_tests;

#[cfg(unix)]
#[tokio::test]
async fn watcher_reacquires_claude_from_current_transcript_without_pane() {
    use crate::services::discord::{inflight, session_transition::SessionTransitionLease};
    use crate::services::tui_prompt_dedupe::{
        TuiRuntimeBinding, binding_context as context, binding_events as events,
        register_tmux_runtime_binding,
    };
    use serde_json::{Value, json};
    use std::{fs, io::Write, os::unix::fs::PermissionsExt, path::Path};

    const CHILD: &str = "ADK_WATCHER_REACQUIRE_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let root = tempfile::tempdir().unwrap();
        let tmux = root.path().join("tmux");
        fs::write(&tmux, "#!/bin/sh\nexit 1\n").unwrap();
        fs::set_permissions(&tmux, fs::Permissions::from_mode(0o700)).unwrap();
        let exact = format!(
            "{}::watcher_reacquires_claude_from_current_transcript_without_pane",
            module_path!().split_once("::").unwrap().1
        );
        let result = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", &exact, "--nocapture"])
            .env(CHILD, "1")
            .env("AGENTDESK_ROOT_DIR", root.path())
            .env("PATH", root.path())
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        assert!(String::from_utf8_lossy(&result.stdout).contains("1 passed; 0 failed"));
        return;
    }

    let root = std::path::PathBuf::from(std::env::var_os("AGENTDESK_ROOT_DIR").unwrap());
    events::set_test_root(Some(&root));
    let channel = ChannelId::new(8_081_001);
    let session = "AgentDesk-claude-reacquire";
    let native = uuid::Uuid::new_v4().to_string();
    let projects = root.join("projects");
    let project = projects.join("repo");
    fs::create_dir_all(&project).unwrap();
    let path = project.join(format!("{native}.jsonl"));
    let tmux_path = |suffix| crate::services::tmux_common::session_temp_path(session, suffix);
    let nonce_path = tmux_path("spawn_nonce");
    fs::create_dir_all(Path::new(&nonce_path).parent().unwrap()).unwrap();
    let ctx: context::BindingContext = serde_json::from_value(json!({
        "schema":1,"provider":"claude","created_at":chrono::Utc::now(),
        "execution_nonce":uuid::Uuid::new_v4().simple().to_string(),
        "tmux_session":session,"channel_id":channel.get(),"owner_runtime_root":"fixture",
        "expected_native_session_id":native,"launch_mode":"fresh","provider_root":projects
    }))
    .unwrap();
    context::PreparedIncarnation::create(ctx.clone()).unwrap();
    fs::write(nonce_path, &ctx.execution_nonce).unwrap();
    fs::write(tmux_path("generation"), "fixture-generation").unwrap();
    let append = |mut row: Value| {
        row["sessionId"] = json!(native);
        if row["timestamp"].is_null() {
            row["timestamp"] = json!(chrono::Utc::now());
        }
        writeln!(
            fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&path)
                .unwrap(),
            "{row}"
        )
        .unwrap();
    };
    append(json!({"type":"system","subtype":"turn_duration"}));
    let turn_start = fs::metadata(&path).unwrap().len();
    let source =
        crate::services::tui_o::shadow::binding_reader::source_id_for(&native, &path).unwrap();
    let output_path = path.to_str().unwrap();
    events::record_verified(
        &events::Proposal {
            channel_id: channel.get(),
            provider: "claude",
            tmux_session: session,
            session_id: Some(&native),
            path: output_path,
            replaced: None,
            cause: events::CauseSource::Hook(events::BindingCause::Startup),
            hook: None,
        },
        &events::SourceId {
            session_id: source.session_id,
            path: source.path,
            dev: source.dev,
            ino: source.ino,
        },
    )
    .unwrap();
    register_tmux_runtime_binding(
        session,
        TuiRuntimeBinding {
            runtime_kind: crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui,
            output_path: output_path.to_owned(),
            relay_output_path: None,
            input_fifo_path: None,
            session_id: Some(native.clone()),
            last_offset: 0,
            relay_last_offset: None,
        },
    );

    let shared = make_shared_data_for_tests();
    let poll = async |mut offset| {
        let outcome = crate::test_support::wait::await_within(
            poll_watcher_output_or_continue(
                &PollWatcherContext {
                    http: &Arc::new(serenity::Http::new("fixture-no-network")),
                    shared: &shared,
                    channel_id: channel,
                    watcher_provider: &ProviderKind::Claude,
                    tmux_session_name: session,
                    output_path,
                    watcher_thread_channel_id: None,
                    watcher_instance_id: 8081,
                    host: &Arc::new(HostSnapshot::new(WatchHost::Legacy)),
                },
                &PollWatcherControls {
                    cancel: &Arc::new(AtomicBool::new(false)),
                    paused: &Arc::new(AtomicBool::new(false)),
                    resume_offset: &Arc::new(std::sync::Mutex::new(None)),
                    pause_epoch: &Arc::new(AtomicU64::new(0)),
                    turn_delivered: &Arc::new(AtomicBool::new(false)),
                    last_heartbeat_ts_ms: &Arc::new(AtomicI64::new(0)),
                    jsonl_notify: &Arc::new(tokio::sync::Notify::new()),
                    dead_marker_notify: &Arc::new(tokio::sync::Notify::new()),
                },
                &mut RelayOffsetState {
                    current_offset: &mut offset,
                    terminal_delivery_observed: &mut false,
                    last_relayed_offset: &mut None,
                    last_observed_generation_mtime_ns: &mut None,
                    rotation_tick: &mut 0,
                    watcher_turn_identity: &mut None,
                    watcher_turn_nonce: &mut None,
                },
                &mut LoopPollState {
                    retained_source: &mut None,
                    prompt_too_long_killed: false,
                    all_data: &String::new(),
                    utf8_decoder: &mut Utf8ChunkDecoder::default(),
                    completion_footer_idle: &mut WatcherCompletionFooterIdleState::default(),
                    last_activity_heartbeat_at: &mut None,
                    tmux_death: &mut None,
                },
                &mut PostTerminalState {
                    turn_result_relayed: true,
                    post_terminal_continuation_logged: &mut false,
                    last_post_terminal_suppressed_range: &mut None,
                    active_stream_inflight_reacquire_logged: &mut false,
                    restored_turn: &None,
                    restored_injected_prompt_message_id: None,
                },
            ),
            std::time::Duration::from_secs(20),
        )
        .await;
        assert!(
            matches!(outcome, PollOutcome::OutputReady { .. }),
            "{outcome:?}"
        );
        inflight::load_inflight_state(&ProviderKind::Claude, channel.get())
    };
    let user =
        || append(json!({"type":"user","uuid":uuid::Uuid::new_v4(),"message":{"content":"work"}}));
    let progress = || {
        append(json!({"type":"assistant","message":{"content":[{"type":"text","text":"working"}]}}))
    };
    user();
    assert!(poll(turn_start).await.is_none(), "submission alone");
    append(
        json!({"type":"assistant","timestamp":chrono::Utc::now() - chrono::Duration::minutes(1),
        "message":{"content":[{"type":"text","text":"expired"}]}}),
    );
    assert!(poll(turn_start).await.is_none(), "expired progress");
    progress();
    let intake = SessionTransitionLease::try_acquire(shared.as_ref(), channel).unwrap();
    assert!(
        poll(turn_start).await.is_none(),
        "intake holds the transition"
    );
    drop(intake);
    progress();
    let watcher = poll(0)
        .await
        .expect("current transcript progress must reacquire with no pane");
    assert_eq!(watcher.turn_source, inflight::TurnSource::ExternalInput);
    assert_eq!(watcher.turn_start_offset, Some(turn_start));
    assert_eq!(
        poll(turn_start).await.unwrap().save_generation,
        watcher.save_generation
    );
    assert!(inflight::clear_inflight_state(
        &ProviderKind::Claude,
        channel.get()
    ));

    append(json!({"type":"system","subtype":"turn_duration"}));
    assert!(
        poll(turn_start).await.is_none(),
        "terminal in the same read"
    );

    let earlier_range = fs::metadata(&path).unwrap().len();
    append(json!({"type":"mode","padding":"x".repeat(20_000)}));
    let next_turn = fs::metadata(&path).unwrap().len();
    user();
    progress();
    assert!(
        poll(earlier_range).await.is_none(),
        "the next active turn lies beyond the watcher's read"
    );
    let intake = InflightTurnState::new(
        ProviderKind::Claude,
        channel.get(),
        None,
        11,
        12,
        13,
        "intake".to_owned(),
        Some(native.clone()),
        Some(session.to_owned()),
        Some(output_path.to_owned()),
        None,
        next_turn,
    );
    inflight::save_inflight_state(&intake).unwrap();
    assert_eq!(poll(next_turn).await.unwrap().user_msg_id, 12);
    assert!(inflight::clear_inflight_state(
        &ProviderKind::Claude,
        channel.get()
    ));

    let old = path.with_extension("old");
    fs::rename(&path, &old).unwrap();
    fs::copy(old, &path).unwrap();
    progress();
    assert!(poll(next_turn).await.is_none(), "replacement inode");
}

// PATH/root isolation follows continuation_marker_tests; no live tmux or transport.
#[cfg(unix)]
#[tokio::test]
async fn suppressed_poll_keeps_shared_delivery_frontier() {
    use std::os::unix::fs::PermissionsExt;
    const CHILD: &str = "ADK_5755_DISPOSAL_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let root = tempfile::tempdir().unwrap();
        let tmux = root.path().join("tmux");
        std::fs::write(&tmux, "#!/bin/sh\nexit 1\n").unwrap();
        std::fs::set_permissions(&tmux, std::fs::Permissions::from_mode(0o700)).unwrap();
        let exact = format!(
            "{}::suppressed_poll_keeps_shared_delivery_frontier",
            module_path!().split_once("::").unwrap().1
        );
        let result = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", &exact, "--nocapture"])
            .env(CHILD, "1")
            .env("AGENTDESK_ROOT_DIR", root.path())
            .env("PATH", root.path())
            .output()
            .unwrap();
        assert!(result.status.success(), "{result:?}");
        assert!(String::from_utf8_lossy(&result.stdout).contains("1 passed; 0 failed"));
        return;
    }
    let payload = "{\"type\":\"result\",\"subtype\":\"success\",\"result\":\"늦은 결과\"}\n";
    let end = payload.len() as u64;
    for (index, (case, range, stale, carried, pending_utf8)) in [
        ("no receipt", None, false, "", false),
        ("covered", Some((0, end)), false, "", false),
        ("stale generation", Some((0, end)), true, "", false),
        ("uncovered end", Some((0, end - 1)), false, "", false),
        ("uncovered start", Some((1, end)), false, "", false),
        ("empty range", Some((end, end)), false, "", false),
        ("reversed range", Some((end, 0)), false, "", false),
        (
            "carried fragment",
            Some((0, end)),
            false,
            "{\"type\":\"result\",\"result\":\"",
            false,
        ),
        ("pending UTF8", Some((0, end)), false, "", true),
    ]
    .into_iter()
    .enumerate()
    {
        let disk_payload = if pending_utf8 {
            "한".to_owned()
        } else if !carried.is_empty() {
            format!("{carried}다음 결과\"}}\n")
        } else {
            payload.to_owned()
        };
        let start = if pending_utf8 {
            1
        } else {
            carried.len() as u64
        };
        let end = disk_payload.len() as u64;
        let range = if pending_utf8 || !carried.is_empty() {
            range.map(|_| (0, end))
        } else {
            range
        };
        let shared = make_shared_data_for_tests();
        let channel =
            ChannelId::new(57_550_000 + u64::from(std::process::id()) * 10 + index as u64);
        let session = format!("disposal-{}", channel.get());
        let generation = crate::services::tmux_common::session_temp_path(&session, "generation");
        std::fs::create_dir_all(std::path::Path::new(&generation).parent().unwrap()).unwrap();
        std::fs::write(&generation, "fixture-generation").unwrap();
        let generation_mtime = read_generation_file_mtime_ns(&session);
        assert_ne!(generation_mtime, 0);
        let path = crate::services::tmux_common::session_temp_path(&session, "jsonl");
        std::fs::write(&path, &disk_payload).unwrap();
        use crate::services::discord::outbound::delivery_record::{
            DeliveredCommit, DeliveryRecord, delivery_record_path,
        };
        if let Some(range) = range {
            let record = DeliveryRecord {
                delivered_frontier: Some(DeliveredCommit {
                    range,
                    generation_mtime_ns: if stale { 11 } else { generation_mtime },
                    attempts: 1,
                    panel_msg_id: Some(5755),
                    panel_channel_id: Some(channel.get()),
                }),
                ..Default::default()
            };
            let record_path = delivery_record_path(&ProviderKind::Claude, channel.get()).unwrap();
            std::fs::create_dir_all(record_path.parent().unwrap()).unwrap();
            std::fs::write(record_path, serde_json::to_vec(&record).unwrap()).unwrap();
        }
        let coord = shared.tmux_relay_coord(channel);
        coord.confirmed_end_offset.store(7, Ordering::Release);
        coord
            .confirmed_end_generation_mtime_ns
            .store(11, Ordering::Release);
        let (mut offset, mut local_end, mut local_generation) = (start, Some(7), Some(11));
        let mut suppressed = None;
        let carried = carried.to_owned();
        let mut decoder = Utf8ChunkDecoder::default();
        if pending_utf8 {
            let decoded = decoder.decode_source(
                &"한".as_bytes()[..1],
                0,
                WatcherSourceAuthority {
                    source_file:
                        crate::services::cluster::stream_relay::SourceFileIdentity::Unavailable,
                    generation_mtime_ns: generation_mtime,
                    reset_incarnation: 0,
                    source_stamp: None,
                    claude_read: None,
                },
            );
            assert!(decoded.text.is_empty());
            assert!(decoder.has_pending());
        }
        let result = tokio::time::timeout(
            std::time::Duration::from_secs(20),
            poll_watcher_output_or_continue(
                &PollWatcherContext {
                    http: &Arc::new(serenity::Http::new("fixture-no-network")),
                    shared: &shared,
                    channel_id: channel,
                    watcher_provider: &ProviderKind::Claude,
                    tmux_session_name: &session,
                    output_path: &path,
                    watcher_thread_channel_id: None,
                    watcher_instance_id: 5755,
                    host: &Arc::new(HostSnapshot::new(WatchHost::Legacy)),
                },
                &PollWatcherControls {
                    cancel: &Arc::new(AtomicBool::new(false)),
                    paused: &Arc::new(AtomicBool::new(false)),
                    resume_offset: &Arc::new(std::sync::Mutex::new(None)),
                    pause_epoch: &Arc::new(AtomicU64::new(0)),
                    turn_delivered: &Arc::new(AtomicBool::new(false)),
                    last_heartbeat_ts_ms: &Arc::new(AtomicI64::new(0)),
                    jsonl_notify: &Arc::new(tokio::sync::Notify::new()),
                    dead_marker_notify: &Arc::new(tokio::sync::Notify::new()),
                },
                &mut RelayOffsetState {
                    current_offset: &mut offset,
                    terminal_delivery_observed: &mut true,
                    last_relayed_offset: &mut local_end,
                    last_observed_generation_mtime_ns: &mut local_generation,
                    rotation_tick: &mut 0,
                    watcher_turn_identity: &mut None,
                    watcher_turn_nonce: &mut None,
                },
                &mut LoopPollState {
                    retained_source: &mut None,
                    prompt_too_long_killed: false,
                    all_data: &carried,
                    utf8_decoder: &mut decoder,
                    completion_footer_idle: &mut WatcherCompletionFooterIdleState::default(),
                    last_activity_heartbeat_at: &mut None,
                    tmux_death: &mut None,
                },
                &mut PostTerminalState {
                    turn_result_relayed: true,
                    post_terminal_continuation_logged: &mut false,
                    last_post_terminal_suppressed_range: &mut suppressed,
                    active_stream_inflight_reacquire_logged: &mut false,
                    restored_turn: &None,
                    restored_injected_prompt_message_id: None,
                },
            ),
        )
        .await
        .unwrap();
        assert_eq!(offset, end, "{case}: read position advances without rewind");
        if case == "covered" {
            assert_eq!(result, PollOutcome::ContinueWatcherLoop, "{case}");
            assert_eq!(
                (local_end, local_generation),
                (Some(end), Some(generation_mtime))
            );
            assert_eq!(
                suppressed,
                Some((0, end)),
                "receipt-backed disposal reached"
            );
        } else {
            let PollOutcome::OutputReady {
                data,
                data_start_offset,
                source_authority,
                ..
            } = result
            else {
                panic!("{case}: unproven output was discarded: {result:?}");
            };
            assert_eq!(
                data,
                &disk_payload.as_bytes()[start as usize..],
                "{case}: all unread bytes survive"
            );
            assert_eq!(data_start_offset, start);
            assert_eq!(source_authority.generation_mtime_ns, generation_mtime);
            assert_eq!((local_end, local_generation), (Some(7), Some(11)), "{case}");
            assert_eq!(suppressed, None, "{case}: unknown is not settled");
            if pending_utf8 {
                assert!(decoder.has_pending(), "poll retained the incomplete scalar");
                assert_eq!(
                    decoder
                        .decode_source(&data, data_start_offset, source_authority)
                        .text,
                    "한",
                    "the next decode recovers the original scalar without replacement bytes"
                );
            } else if !carried.is_empty() {
                let complete = format!("{carried}{}", String::from_utf8(data).unwrap());
                assert_eq!(
                    serde_json::from_str::<serde_json::Value>(&complete).unwrap()["result"],
                    "다음 결과",
                    "carried JSON finishes on the ordinary decode path"
                );
            }
        }
        assert_eq!(
            (
                coord.confirmed_end_offset.load(Ordering::Acquire),
                coord
                    .confirmed_end_generation_mtime_ns
                    .load(Ordering::Acquire)
            ),
            (7, 11),
            "suppression must not manufacture delivery authority"
        );
    }
}

/// #5943: drive `poll_watcher_output_or_continue` through its RESUME branch.
///
/// Until this test, the only fixture that called that function passed
/// `Mutex::new(None)`, so the whole `if let Some(new_offset) = …` block —
/// including everything #5943 changed — never executed under test. The unit
/// tests in `tmux_watcher::watcher_resume` pin the rule; this pins the WIRING:
/// which offsets reach the rule, in which order, and that the marker is still
/// cleared afterwards.
///
/// It lives in this file rather than beside the code because
/// `loop_poll_prologue.rs` sits exactly at its 700-line namespace cap.
///
/// Two cases, differing only in where the watcher had already read to:
///
/// * a REWIND (read 10.9 MB worth, resume to 0 — the 2026-09-15 shape) must not
///   latch the marker into `terminal_delivery_observed`;
/// * a resume AT the current position must, because that is a forward handback
///   of a turn that really ended.
///
/// Kills three wiring mutants that all compile silently: moving
/// `current_offset = new_offset` back above the call (which makes every resume
/// look like a no-op and retires the fix), swapping the two adjacent `u64`
/// arguments (the signature cannot tell them apart), and deleting the
/// `turn_delivered.store(false, …)` that follows — the line
/// `relay_auto_heal`'s #5943 comment names as the reason dropping the producer's
/// clear is safe.
#[cfg(unix)]
#[tokio::test]
async fn poll_resume_branch_scopes_the_delivery_marker_to_the_current_turn_5943() {
    use std::os::unix::fs::PermissionsExt;
    const CHILD: &str = "ADK_5943_RESUME_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let root = tempfile::tempdir().unwrap();
        let tmux = root.path().join("tmux");
        std::fs::write(&tmux, "#!/bin/sh\nexit 1\n").unwrap();
        std::fs::set_permissions(&tmux, std::fs::Permissions::from_mode(0o700)).unwrap();
        let exact = format!(
            "{}::poll_resume_branch_scopes_the_delivery_marker_to_the_current_turn_5943",
            module_path!().split_once("::").unwrap().1
        );
        let result = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", &exact, "--nocapture"])
            .env(CHILD, "1")
            .env("AGENTDESK_ROOT_DIR", root.path())
            .env("PATH", root.path())
            .output()
            .unwrap();
        assert!(result.status.success(), "{result:?}");
        assert!(String::from_utf8_lossy(&result.stdout).contains("1 passed; 0 failed"));
        return;
    }
    let payload = "{\"type\":\"result\",\"subtype\":\"success\",\"result\":\"백로그\"}\n";
    let end = payload.len() as u64;
    for (index, (case, already_read, expect_latched)) in [
        ("rewind", 10_914_930u64, false),
        ("resume at the read position", 0, true),
    ]
    .into_iter()
    .enumerate()
    {
        let shared = make_shared_data_for_tests();
        let channel =
            ChannelId::new(59_430_000 + u64::from(std::process::id()) * 10 + index as u64);
        let session = format!("resume-{}", channel.get());
        let generation = crate::services::tmux_common::session_temp_path(&session, "generation");
        std::fs::create_dir_all(std::path::Path::new(&generation).parent().unwrap()).unwrap();
        std::fs::write(&generation, "fixture-generation").unwrap();
        let path = crate::services::tmux_common::session_temp_path(&session, "jsonl");
        std::fs::write(&path, payload).unwrap();

        // The bridge's marker is SET — which, since #5943 removed the redrive's
        // force-clear, is what a redrive resume actually finds.
        let turn_delivered = Arc::new(AtomicBool::new(true));
        let mut offset = already_read;
        let mut terminal_delivery_observed = false;
        let mut local_end = None;
        let mut local_generation = None;
        let all_data = String::new();
        let result = tokio::time::timeout(
            std::time::Duration::from_secs(20),
            poll_watcher_output_or_continue(
                &PollWatcherContext {
                    http: &Arc::new(serenity::Http::new("fixture-no-network")),
                    shared: &shared,
                    channel_id: channel,
                    watcher_provider: &ProviderKind::Claude,
                    tmux_session_name: &session,
                    output_path: &path,
                    watcher_thread_channel_id: None,
                    watcher_instance_id: 5943,
                    host: &Arc::new(HostSnapshot::new(WatchHost::Legacy)),
                },
                &PollWatcherControls {
                    cancel: &Arc::new(AtomicBool::new(false)),
                    paused: &Arc::new(AtomicBool::new(false)),
                    // The queued resume point: always the head of the transcript.
                    resume_offset: &Arc::new(std::sync::Mutex::new(Some(0))),
                    pause_epoch: &Arc::new(AtomicU64::new(0)),
                    turn_delivered: &turn_delivered,
                    last_heartbeat_ts_ms: &Arc::new(AtomicI64::new(0)),
                    jsonl_notify: &Arc::new(tokio::sync::Notify::new()),
                    dead_marker_notify: &Arc::new(tokio::sync::Notify::new()),
                },
                &mut RelayOffsetState {
                    current_offset: &mut offset,
                    terminal_delivery_observed: &mut terminal_delivery_observed,
                    last_relayed_offset: &mut local_end,
                    last_observed_generation_mtime_ns: &mut local_generation,
                    rotation_tick: &mut 0,
                    watcher_turn_identity: &mut None,
                    watcher_turn_nonce: &mut None,
                },
                &mut LoopPollState {
                    retained_source: &mut None,
                    prompt_too_long_killed: false,
                    all_data: &all_data,
                    utf8_decoder: &mut Utf8ChunkDecoder::default(),
                    completion_footer_idle: &mut WatcherCompletionFooterIdleState::default(),
                    last_activity_heartbeat_at: &mut None,
                    tmux_death: &mut None,
                },
                &mut PostTerminalState {
                    turn_result_relayed: false,
                    post_terminal_continuation_logged: &mut false,
                    last_post_terminal_suppressed_range: &mut None,
                    active_stream_inflight_reacquire_logged: &mut false,
                    restored_turn: &None,
                    restored_injected_prompt_message_id: None,
                },
            ),
        )
        .await
        .unwrap();

        let PollOutcome::OutputReady {
            data_start_offset, ..
        } = result
        else {
            panic!("{case}: the resumed backlog was not offered: {result:?}");
        };
        assert_eq!(
            data_start_offset, 0,
            "{case}: the batch must start at the RESUME point, not the old read position"
        );
        assert_eq!(offset, end, "{case}: the read position advances from there");
        assert_eq!(
            terminal_delivery_observed, expect_latched,
            "{case}: a backward resume carries an EARLIER turn's marker and must \
             not latch it; a resume at the read position is a forward handback \
             and must"
        );
        assert!(
            !turn_delivered.load(Ordering::Acquire),
            "{case}: the watcher must clear the marker once it has consumed the \
             resume point — `relay_auto_heal`'s #5943 comment depends on this \
             line to justify dropping the producer's own clear"
        );
        assert_eq!(
            local_end,
            Some(0),
            "{case}: a delivered marker pins the floor AT the resume point"
        );
    }
}
