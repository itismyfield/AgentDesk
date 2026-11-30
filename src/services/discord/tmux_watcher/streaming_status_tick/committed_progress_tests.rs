//! #5191: a terminal-committed row rejects late streaming republication from its
//! own pinned owner, and the tick then stops before any trailing preview write
//! while every pre-existing cleanup path keeps its effects.

pub(in crate::services::discord) use super::committed_progress_test_support::*;
use super::*;
use crate::services::discord::inflight::{
    InflightTurnIdentity, WatcherProgressOutcome, load_inflight_state, save_inflight_state,
};
use std::sync::Mutex;
use std::time::Duration;

#[path = "footer_retirement_raw_tests.rs"]
mod footer_retirement_raw_tests;

const PANEL_CHILD_ENV: &str = "AGENTDESK_5191_PANEL_FIXTURE_CHILD";
const PANEL_MSG: u64 = 5_191_700;
const CONTINUE: StreamingStatusTickOutcome = StreamingStatusTickOutcome::ContinueStreamingLoop;
const FALLTHROUGH: StreamingStatusTickOutcome = StreamingStatusTickOutcome::Fallthrough;

#[rustfmt::skip]
fn msg(id: u64) -> Option<serenity::MessageId> { Some(serenity::MessageId::new(id)) }

#[rustfmt::skip]
fn expect(fx: &Fixture, identity: Option<&InflightTurnIdentity>, want: WatcherProgressOutcome) {
    assert_eq!(wrapper_patch(fx, identity, None, TRAILING_BODY), want);
}

/// The real `tmux.rs` wrapper with a post-send-shaped patch: anchor id, nonzero
/// sent offset and frozen rollover ids.
#[rustfmt::skip]
fn wrapper_patch(fx: &Fixture, identity: Option<&InflightTurnIdentity>,
    anchor: Option<serenity::MessageId>, body: &str) -> WatcherProgressOutcome {
    persist_watcher_stream_progress(
        &fx.provider, fx.channel, &fx.tmux, identity, anchor, body, body.len(),
        None, None, None, false, false, &[serenity::MessageId::new(5_191_004)],
    )
}

/// Local axum recorder: every Discord method/URI is captured, and no external
/// network, tmux or database call happens.
#[rustfmt::skip]
async fn recorder(channel: ChannelId, delete_ok: bool) -> Recorder {
    recorder_for_cycle(channel, delete_ok, false).await
}

#[rustfmt::skip]
struct TickLocals {
    last: tokio::time::Instant, spin: usize,
    placeholder: Option<serenity::MessageId>, restored: bool,
    edit: String, sent: usize, frozen: Vec<serenity::MessageId>,
    panel_id: Option<serenity::MessageId>, panel_text: String,
    external: bool, pin: Option<InflightTurnIdentity>,
    recent_stop: bool, missing: bool, reacquire: bool, generation: u64,
}

#[rustfmt::skip]
fn tick_locals(fx: &Fixture, placeholder: Option<u64>) -> TickLocals {
    TickLocals {
        last: tokio::time::Instant::now(), spin: 0,
        placeholder: placeholder.map(serenity::MessageId::new), restored: false,
        edit: String::new(), sent: 0, frozen: Vec::new(),
        panel_id: None, panel_text: String::new(),
        external: false, pin: Some(fx.identity.clone()),
        recent_stop: false, missing: false, reacquire: false, generation: 0,
    }
}

/// One EXPIRED throttle tick through the real `update_streaming_status_tick`.
#[rustfmt::skip]
async fn run_tick(
    locals: &mut TickLocals,
    rec: &Recorder,
    shared: &Arc<SharedData>,
    fx: &Fixture,
    delivered: bool,
) -> StreamingStatusTickOutcome {
    run_tick_body(locals, rec, shared, fx, delivered, TRAILING_BODY, WatcherToolState::new()).await
}

#[rustfmt::skip]
async fn run_tick_body(
    locals: &mut TickLocals,
    rec: &Recorder,
    shared: &Arc<SharedData>,
    fx: &Fixture,
    delivered: bool,
    body: &str,
    tools: WatcherToolState,
) -> StreamingStatusTickOutcome {
    locals.last = tokio::time::Instant::now()
        - crate::services::discord::status_update_interval()
        - Duration::from_millis(1);
    let delivered_flag = Arc::new(AtomicBool::new(delivered));
    let full = body.to_string();
    let ctx = StreamingStatusTickContext {
        http: &rec.http, shared, channel_id: fx.channel, watcher_provider: &fx.provider,
        tmux_session_name: &fx.tmux, output_path: &fx.output_path,
        source_authority: WatcherSourceAuthority {
            source_file: crate::services::cluster::stream_relay::SourceFileIdentity::from_open_file(&std::fs::File::open(&fx.output_path).unwrap()),
            generation_mtime_ns: 1, reset_incarnation: 0, source_stamp: None,
        },
        turn_identity: Some(&fx.identity),
        turn_nonce: fx.nonce.as_deref(),
        turn_delivered: &delivered_flag, host: &HostSnapshot::new(WatchHost::Legacy),
    };
    let turn = StreamingStatusTickTurn {
        data_start_offset: 0, current_offset: full.len() as u64, full_response: &full,
        tool_state: &tools, task_notification_kind: None,
        status_panel_started_at: 1_700_000_000, single_message_panel_footer_mode: false,
        restored_injected_prompt_message_id: None,
    };
    let mut render = StreamingRenderState {
        last_status_update: &mut locals.last, spin_idx: &mut locals.spin,
        placeholder_msg_id: &mut locals.placeholder,
        placeholder_from_restored_inflight: &mut locals.restored,
        last_edit_text: &mut locals.edit, response_sent_offset: &mut locals.sent,
        watcher_streaming_rollover_frozen_msg_ids: &mut locals.frozen,
    };
    let mut panel = StatusPanelState {
        status_panel_msg_id: &mut locals.panel_id,
        last_status_panel_text: &mut locals.panel_text,
    };
    let mut suppress = StreamingSuppressState {
        turn_is_external_input_for_session: &mut locals.external,
        turn_identity_for_panel: &mut locals.pin,
        streaming_suppressed_by_recent_stop: &mut locals.recent_stop,
        streaming_suppressed_by_missing_inflight: &mut locals.missing,
        active_stream_inflight_reacquire_logged: &mut locals.reacquire,
    };
    let mut generation = PanelGenerationState {
        this_turn_status_panel_generation: &mut locals.generation,
    };
    update_streaming_status_tick(&ctx, turn, &mut render, &mut panel, &mut suppress,
        &mut generation).await
}

/// Seed a REAL current-generation durable frontier enclosing the observed range
/// so the pre-existing bridge-delivered cleanup is reachable.
#[rustfmt::skip]
fn seed_bridge_frontier(shared: &Arc<SharedData>, fx: &Fixture, end: u64) {
    use crate::services::discord::outbound::{delivery_frontier_probe, delivery_record};
    let marker = crate::services::tmux_common::session_temp_path(&fx.tmux, "generation");
    std::fs::write(marker, b"1").expect("wrapper generation marker");
    let generation = delivery_record::current_generation_mtime_ns(&fx.tmux);
    assert_ne!(generation, 0, "fixture needs a readable generation");
    shared.tmux_relay_coord(fx.channel)
        .confirmed_end_generation_mtime_ns
        .store(generation, Ordering::Release);
    delivery_record::record_delivered_frontier_with_body(
        shared, &fx.provider, fx.channel, Some(&fx.tmux), (0, end),
        PANEL_MSG, fx.channel.get(), COMMITTED_BODY, Some(fx.identity.user_msg_id),
    );
    assert_eq!(
        delivery_frontier_probe::delivered_frontier_current_generation(
            &fx.provider, fx.channel, &fx.tmux, Some(end),
        ).map(|commit| commit.range),
        Some((0, end)),
        "cleanup fixture must see its durable frontier before the tick"
    );
}

#[test]
fn committed_progress_preserves_exact_row() {
    let (_lock, guard) = isolate_root();
    let fx = seed_row(guard.root.path(), 1, true, false);
    let before = fx.row_bytes();
    for anchor in [None, Some(serenity::MessageId::new(5_191_555))] {
        assert_eq!(
            wrapper_patch(&fx, Some(&fx.identity), anchor, "옛 본문"),
            WatcherProgressOutcome::TerminalAlreadyCommitted
        );
        assert_eq!(fx.row_bytes(), before, "committed row stays byte-identical");
    }
}

#[test]
fn legacy_tick_observes_actual_progress() {
    const CHILD: &str = "AGENTDESK_N4D1_TICK_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let name = format!(
            "{}::legacy_tick_observes_actual_progress",
            module_path!().split_once("::").unwrap().1
        );
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", &name, "--nocapture", "--test-threads=1"])
            .env(CHILD, "1")
            .env("AGENTDESK_SINGLE_MESSAGE_PANEL", "0")
            .output()
            .unwrap();
        assert!(output.status.success(), "tick child: {output:?}");
        assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed; 0 failed"));
        return;
    }
    let (_lock, guard) = isolate_root();
    let fx = seed_row(guard.root.path(), 6_325, false, true);
    let before = fx.row_bytes();
    capture_warns(async {
        let shared = crate::services::discord::make_shared_data_for_tests();
        let rec = recorder(fx.channel, false).await;
        let mut locals = tick_locals(&fx, None);
        let observation = crate::services::discord::inflight::o_seed_observation::Guard::new(
            &fx.provider,
            fx.channel.get(),
        );
        run_tick_body(
            &mut locals,
            &rec,
            &shared,
            &fx,
            false,
            TRAILING_BODY,
            WatcherToolState::new(),
        )
        .await;
        let seen = observation.raw_process_snapshot();
        assert!(
            seen.writable_inflight_load_calls > 0,
            "Legacy tick still loads and persists: {seen:?}"
        );
        assert!(
            seen.event_count("stream_progress_call") > 0,
            "Legacy tick submits actual progress persistence: {seen:?}"
        );
        assert_ne!(
            fx.row_bytes(),
            before,
            "Legacy active progress still persists"
        );
        println!("Legacy tick raw observations: {seen:?}");
    });
}

#[test]
fn legacy_tick_with_legacy_ownership_emits_long_body() {
    const CHILD: &str = "AGENTDESK_N4D1B_LEGACY_TICK_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let name = format!(
            "{}::legacy_tick_with_legacy_ownership_emits_long_body",
            module_path!().split_once("::").unwrap().1
        );
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", &name, "--nocapture", "--test-threads=1"])
            .env(CHILD, "1")
            .env("AGENTDESK_SINGLE_MESSAGE_PANEL", "0")
            .env(
                crate::services::tui_o::cutover::test_override::CHANNELS_ENV,
                "[]",
            )
            .output()
            .unwrap();
        assert!(output.status.success(), "legacy tick child: {output:?}");
        assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed; 0 failed"));
        return;
    }
    let (_lock, guard) = isolate_root();
    let fx = seed_row(guard.root.path(), 63_251, false, false);
    capture_warns(async {
        let mut shared = crate::services::discord::make_shared_data_for_tests();
        let ui = &mut Arc::get_mut(&mut shared).unwrap().ui;
        ui.two_message_panel_enabled = true;
        assert_eq!(
            crate::services::tui_o::cutover::peek_o_owns_tui_output_for_channel_tmux(
                fx.channel.get(),
                Some(&fx.tmux),
            ),
            Ok(false),
            "the real ownership decision permits Legacy"
        );
        let rec = recorder(fx.channel, true).await;
        let mut locals = tick_locals(&fx, Some(PLACEHOLDER_MSG));
        locals.panel_id = msg(PANEL_MSG);
        let body = "native observed body ".repeat(300);
        let observation = crate::services::discord::inflight::o_seed_observation::Guard::new(
            &fx.provider,
            fx.channel.get(),
        );
        run_tick_body(
            &mut locals,
            &rec,
            &shared,
            &fx,
            false,
            &body,
            WatcherToolState::new(),
        )
        .await;
        assert!(
            rec.total() > 0,
            "the same Legacy transport fixture emits real HTTP"
        );
        assert!(
            observation
                .raw_process_snapshot()
                .writable_inflight_load_calls
                > 0,
            "the Legacy control executes its actual loader"
        );
        rec.server.abort();
        while !rec.server.is_finished() {
            tokio::task::yield_now().await;
        }
    });
}

#[test]
fn terminal_progress_no_false_authority() {
    let (_lock, guard) = isolate_root();
    let fx = seed_row(guard.root.path(), 2, true, false);
    let mut other = fx.identity.clone();
    other.user_msg_id += 1;
    expect(&fx, Some(&other), WatcherProgressOutcome::SuccessorOwned);
    // `None` identity keeps its historical behaviour: no late-birth denial.
    expect(&fx, None, WatcherProgressOutcome::Saved);
    let active = seed_row(guard.root.path(), 3, false, false);
    expect(
        &active,
        Some(&active.identity),
        WatcherProgressOutcome::Saved,
    );
    let mut row = load_inflight_state(&fx.provider, fx.channel.get()).expect("terminal row");
    row.rebind_origin = true;
    save_inflight_state(&row).expect("rebound row");
    expect(
        &fx,
        Some(&fx.identity),
        WatcherProgressOutcome::AuthorityPinned,
    );
    row.rebind_origin = false;
    row.set_restart_mode(crate::domain::lifecycle::InflightRestartMode::DrainRestart);
    save_inflight_state(&row).expect("restart row");
    expect(
        &fx,
        Some(&fx.identity),
        WatcherProgressOutcome::AuthorityPinned,
    );
    std::fs::remove_file(fx.path()).expect("drop row");
    expect(&fx, Some(&fx.identity), WatcherProgressOutcome::RowAbsent);
}

#[test]
#[rustfmt::skip]
fn progress_short_body_and_ioerror_stay_nonterminal() {
    let _lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
    let runtime = tempfile::tempdir().expect("runtime root");
    let _root_env = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
        "AGENTDESK_ROOT_DIR",
        runtime.path(),
    );
    let fx = seed_row(runtime.path(), 5, true, false);
    assert_eq!(
        persist_watcher_stream_progress(
            &fx.provider, fx.channel, &fx.tmux, Some(&fx.identity), None, "짧", 9_999,
            None, None, None, false, false, &[],
        ),
        WatcherProgressOutcome::CoordinateMismatch
    );
    let blocked = runtime.path().join("blocked-root");
    std::fs::write(&blocked, b"not-a-dir").expect("blocking file");
    let outcome = {
        let _blocked_env = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
            "AGENTDESK_ROOT_DIR",
            &blocked,
        );
        wrapper_patch(&fx, Some(&fx.identity), None, TRAILING_BODY)
    };
    assert_eq!(outcome, WatcherProgressOutcome::IoError);
}

#[test]
fn terminal_outcome_logged_at_wrapper() {
    let (_lock, guard) = isolate_root();
    let fx = seed_row(guard.root.path(), 6, true, false);
    let before = fx.row_bytes();
    let anchor = Some(serenity::MessageId::new(PLACEHOLDER_MSG));
    let warns = capture_warns(async {
        wrapper_patch(&fx, Some(&fx.identity), anchor, TRAILING_BODY);
        wrapper_patch(&fx, Some(&fx.identity), None, TRAILING_BODY);
    });
    assert_eq!(
        warns.len(),
        2,
        "one WARN per rejected wrapper call: {warns:?}"
    );
    assert!(warns[0].contains(&format!("channel_id={}", fx.channel.get())));
    assert!(warns[0].contains(&format!("tmux_session={}", fx.tmux)));
    assert!(warns[0].contains(&format!("user_msg_id=Some({})", fx.identity.user_msg_id)));
    assert!(warns[0].contains(&format!("discarded_current_msg_id=Some({PLACEHOLDER_MSG})")));
    assert!(warns[1].contains("discarded_current_msg_id=None"));
    assert_eq!(
        fx.row_bytes(),
        before,
        "post-send-shaped patch never writes"
    );
    let active = seed_row(guard.root.path(), 7, false, false);
    let saved = capture_warns(async {
        assert_eq!(
            wrapper_patch(&active, Some(&active.identity), anchor, TRAILING_BODY),
            WatcherProgressOutcome::Saved
        );
    });
    assert!(saved.is_empty(), "Saved emits no rejection WARN");
}

/// Two expired ticks on a terminal-committed row: no republication at all.
#[rustfmt::skip]
async fn terminal_tick_is_inert(guard: &RootGuard, case: u64, placeholder: Option<u64>)
    -> (Vec<u8>, TickLocals) {
    let fx = seed_row(guard.root.path(), case, true, false);
    let before = fx.row_bytes();
    let shared = crate::services::discord::make_shared_data_for_tests();
    let rec = recorder(fx.channel, true).await;
    let mut locals = tick_locals(&fx, placeholder);
    for _ in 0..2 {
        let spin = locals.spin;
        assert_eq!(
            run_tick(&mut locals, &rec, &shared, &fx, false).await,
            CONTINUE
        );
        assert_eq!(locals.spin, spin + 1, "the real throttle path ran");
    }
    assert_eq!(fx.row_bytes(), before, "terminal row stays byte-identical");
    assert_eq!(locals.pin.as_ref(), Some(&fx.identity), "pin stays A");
    assert_eq!(rec.total(), 0, "zero POST/PATCH/DELETE");
    (before, locals)
}

#[test]
fn committed_progress_tick_emits_no_republication() {
    let (_lock, guard) = isolate_root();
    for (case, placeholder) in [(8_u64, None), (9, Some(PLACEHOLDER_MSG))] {
        let warns = capture_warns(async {
            let (_before, locals) = terminal_tick_is_inert(&guard, case, placeholder).await;
            assert_eq!(locals.sent, 0);
            assert_eq!(locals.placeholder, placeholder.and_then(|id| msg(id)));
        });
        assert_eq!(warns.len(), 2, "one central WARN per suppressed tick");
    }
}

#[test]
fn committed_progress_pinned_identity_suppresses_trailing_body() {
    let (_lock, guard) = isolate_root();
    for (case, placeholder) in [(10_u64, None), (11, Some(PLACEHOLDER_MSG))] {
        let warns = capture_warns(async {
            let (before, locals) = terminal_tick_is_inert(&guard, case, placeholder).await;
            let disk = String::from_utf8_lossy(&before).into_owned();
            assert!(disk.contains(COMMITTED_BODY), "disk keeps committed X");
            assert!(!disk.contains(TRAILING_BODY), "trailing Y never lands");
            assert!(locals.frozen.is_empty() && locals.edit.is_empty());
        });
        assert_eq!(warns.len(), 2);
        for warn in &warns {
            assert!(warn.contains(&format!("discarded_current_msg_id={placeholder:?}")));
        }
    }
}

#[test]
fn active_progress_tick_emits_once() {
    let _boot = crate::services::tui_o::cutover::test_override::force_channels(&[]);
    let (_lock, guard) = isolate_root();
    capture_warns(async {
        let fx = seed_row(guard.root.path(), 12, false, false);
        let shared = crate::services::discord::make_shared_data_for_tests();
        let rec = recorder(fx.channel, true).await;
        let mut locals = tick_locals(&fx, None);
        assert_eq!(
            run_tick(&mut locals, &rec, &shared, &fx, false).await,
            FALLTHROUGH
        );
        assert_eq!(rec.seen("POST").len(), 1, "active turn publishes once");
        assert_eq!(locals.placeholder, msg(SERVER_MSG), "local anchor adopted");
        let disk = load_inflight_state(&fx.provider, fx.channel.get()).expect("row");
        assert_eq!(disk.current_msg_id, SERVER_MSG, "durable anchor agrees");
        assert!(
            disk.full_response.contains(TRAILING_BODY),
            "body is durable"
        );
        assert!(!locals.edit.is_empty(), "the rendered frame is retained");
        // A spinner-only PATCH is allowed here; a second POST would be a duplicate.
        run_tick(&mut locals, &rec, &shared, &fx, false).await;
        assert_eq!(rec.seen("POST").len(), 1, "no duplicate on the next tick");
        assert_eq!(locals.placeholder, msg(SERVER_MSG), "anchor retained");
    });
}

/// A delegated TUI session with a live placeholder and a body long enough to roll over
/// writes none of that body to Discord, while the Legacy owner of the same tick does.
#[test]
fn o_delegated_rollover_tick_writes_no_body() {
    let _boot = crate::services::tui_o::cutover::test_override::force_channels(&[]);
    if !crate::services::tui_o::cutover::test_override::isolated_binding_case(concat!(
        module_path!(),
        "::o_delegated_rollover_tick_writes_no_body"
    )) {
        return;
    }

    let (_lock, guard) = isolate_root();
    capture_warns(async {
        let body: String = (0..300)
            .map(|line| format!("ADK-W02 rollover line {line}\n"))
            .collect();
        for (case, delegated) in [(14, false), (15, true)] {
            let fx = seed_row(guard.root.path(), case, false, false);
            let shared = crate::services::discord::make_shared_data_for_tests();
            let rec = recorder(fx.channel, true).await;
            let mut locals = tick_locals(&fx, Some(PLACEHOLDER_MSG));
            let _bound = delegated.then(|| {
                crate::services::tui_o::cutover::test_override::bind_claude_tui_session(
                    &fx.tmux,
                    &fx.output_path,
                )
            });
            let _forced = delegated.then(|| {
                crate::services::tui_o::cutover::test_override::force_channels(&[(
                    fx.channel.get(),
                    crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui,
                )])
            });
            run_tick_body(
                &mut locals,
                &rec,
                &shared,
                &fx,
                false,
                &body,
                WatcherToolState::new(),
            )
            .await;
            let body_writes = rec
                .bodies
                .lock()
                .unwrap()
                .iter()
                .filter(|content| content.contains("ADK-W02 rollover line"))
                .count();
            if delegated {
                assert_eq!(
                    body_writes, 0,
                    "O owns the body: no rollover edit or tail send"
                );
                assert_eq!(
                    locals.placeholder,
                    msg(PLACEHOLDER_MSG),
                    "placeholder untouched"
                );
            } else {
                assert!(
                    body_writes >= 2,
                    "Legacy control must reach the rollover writes"
                );
            }
        }
    });
}

/// A tick that writes no body (whitespace only, a frame the provider guard holds, or a display
/// already shown) leaves a pending adoption; the tick that writes the body ends it first.
#[test]
fn only_a_status_tick_that_writes_a_body_ends_a_pending_adoption() {
    use crate::services::tui_o::channel_policy::{Adoption, BodyCheck};
    use crate::services::tui_o::cutover::test_override;
    let _boot = test_override::force_channels(&[]);
    if !test_override::isolated_binding_case(concat!(
        module_path!(),
        "::only_a_status_tick_that_writes_a_body_ends_a_pending_adoption"
    )) {
        return;
    }
    const BODY: &str = "ADK-C1A watcher tick body";
    let (_lock, guard) = isolate_root();
    capture_warns(async {
        for (case, body, expected) in [
            (16, " \n", Adoption::Pending),
            (18, "safe prefix [SYSTEM NOTIF", Adoption::Pending),
            (17, "ADK-C1A watcher tick body\n", Adoption::Released),
        ] {
            let fx = seed_row(guard.root.path(), case, false, false);
            let shared = crate::services::discord::make_shared_data_for_tests();
            let _bound = test_override::bind_claude_tui_session(&fx.tmux, &fx.output_path);
            let _pending = test_override::force_candidates(&[(
                fx.channel.get(),
                crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui,
            )]);
            let check = BodyCheck::watch(fx.channel.get(), BODY);
            let rec = recorder(fx.channel, true).await;
            rec.check.set(check.clone()).unwrap();
            let mut locals = tick_locals(&fx, Some(PLACEHOLDER_MSG));
            run_tick_body(
                &mut locals,
                &rec,
                &shared,
                &fx,
                false,
                body,
                WatcherToolState::new(),
            )
            .await;
            check.assert_settled();
            assert_eq!(check.adoption(), expected, "{body:?}");
            let shown = rec.bodies.lock().unwrap().clone();
            let writes = shown.iter().filter(|c| c.contains(BODY)).count();
            assert_eq!(writes > 0, expected == Adoption::Released, "{shown:?}");
        }

        let fx = seed_row(guard.root.path(), 19, false, false);
        let shared = crate::services::discord::make_shared_data_for_tests();
        let _bound = test_override::bind_claude_tui_session(&fx.tmux, &fx.output_path);
        let rec = recorder(fx.channel, true).await;
        let mut locals = tick_locals(&fx, Some(PLACEHOLDER_MSG));
        run_tick_body(
            &mut locals,
            &rec,
            &shared,
            &fx,
            false,
            BODY,
            WatcherToolState::new(),
        )
        .await;
        let shown_before = rec.bodies.lock().unwrap().len();
        assert!(shown_before > 0, "the first tick shows the body with O off");
        let _pending = test_override::force_candidates(&[(
            fx.channel.get(),
            crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui,
        )]);
        let check = BodyCheck::watch(fx.channel.get(), BODY);
        locals.spin = 0;
        run_tick_body(
            &mut locals,
            &rec,
            &shared,
            &fx,
            false,
            BODY,
            WatcherToolState::new(),
        )
        .await;
        assert_eq!(
            rec.bodies.lock().unwrap().len(),
            shown_before,
            "the same display is not rewritten"
        );
        check.assert_settled();
        assert_eq!(check.adoption(), Adoption::Pending);
    });
}

/// #5833: isolate the visible HTTP boundary from collector admission. A recovered
/// SBR row alone must not be mistaken for proof that the streaming tick ran.
#[test]
fn recovered_session_bound_codex_stream_tick_reaches_http() {
    let _boot = crate::services::tui_o::cutover::test_override::force_channels(&[]);
    let (_lock, guard) = isolate_root();
    capture_warns(async {
        let (fx, _) = seed_recovered_row(guard.root.path(), 5833);
        let before = fx.row_bytes();
        let shared = crate::services::discord::make_shared_data_for_tests();
        let rec = recorder(fx.channel, true).await;
        let mut locals = tick_locals(&fx, None);
        assert_eq!(
            run_tick(&mut locals, &rec, &shared, &fx, false).await,
            FALLTHROUGH
        );
        assert_eq!(
            rec.seen("POST").len(),
            1,
            "a reached native streaming tick must publish its first frame"
        );
        assert_eq!(locals.placeholder, msg(SERVER_MSG));
        assert_eq!(
            fx.row_bytes(),
            before,
            "planned-restart row still rejects the ordinary progress writer"
        );
    });
}

#[test]
fn active_silent_progress_is_durable() {
    let (_lock, guard) = isolate_root();
    capture_warns(async {
        let fx = seed_row(guard.root.path(), 13, false, true);
        let shared = crate::services::discord::make_shared_data_for_tests();
        let rec = recorder(fx.channel, true).await;
        let mut locals = tick_locals(&fx, None);
        assert_eq!(
            run_tick(&mut locals, &rec, &shared, &fx, false).await,
            CONTINUE
        );
        assert_eq!(rec.total(), 0, "silent turns render nothing");
        assert!(
            String::from_utf8_lossy(&fx.row_bytes()).contains(TRAILING_BODY),
            "silent turns still persist parsed progress"
        );
    });
}

/// A tick that holds on a running tool and skips the Discord edit still leaves the
/// tool evidence on disk, so recovery after a restart sees the tool hold.
#[test]
fn tool_hold_tick_without_discord_edit_persists_tool_evidence() {
    const TOOL_LINE: &str = "⚙ Bash: `ls`";
    let (_lock, guard) = isolate_root();
    capture_warns(async {
        let fx = seed_row(guard.root.path(), 14, false, true);
        let shared = crate::services::discord::make_shared_data_for_tests();
        let rec = recorder(fx.channel, true).await;
        let mut locals = tick_locals(&fx, None);
        let mut tools = WatcherToolState::new();
        tools.current_tool_line = Some(TOOL_LINE.to_string());
        tools.any_tool_used = true;
        assert_eq!(
            run_tick_body(&mut locals, &rec, &shared, &fx, false, TRAILING_BODY, tools).await,
            CONTINUE
        );
        assert_eq!(
            rec.total(),
            0,
            "the tool-hold tick edits nothing on Discord"
        );
        let row = crate::services::discord::inflight::load_inflight_state_read_only(
            &fx.provider,
            fx.channel.get(),
        )
        .expect("row on disk");
        assert_eq!(row.current_tool_line.as_deref(), Some(TOOL_LINE));
        assert!(row.any_tool_used, "the durable row records the tool hold");
        assert_eq!(row.full_response, TRAILING_BODY);
    });
}

async fn bridge_cleanup_variant(guard: &RootGuard, case: u64, delete_ok: bool, restored: bool) {
    let fx = seed_row(guard.root.path(), case, true, false);
    let shared = crate::services::discord::make_shared_data_for_tests();
    seed_bridge_frontier(&shared, &fx, TRAILING_BODY.len() as u64);
    let before = fx.row_bytes();
    let rec = recorder(fx.channel, delete_ok).await;
    let mut locals = tick_locals(&fx, Some(PLACEHOLDER_MSG));
    locals.restored = restored;
    locals.edit = "이전 편집".to_string();
    assert_eq!(
        run_tick(&mut locals, &rec, &shared, &fx, true).await,
        CONTINUE
    );
    assert!(rec.seen("POST").is_empty() && rec.seen("PATCH").is_empty());
    assert_eq!(fx.row_bytes(), before, "terminal row bytes unchanged");
    assert!(locals.recent_stop, "bridge suppression flag committed");
    assert!(!locals.restored);
    if restored {
        assert!(
            rec.seen("DELETE").is_empty(),
            "restored anchor is never deleted"
        );
        assert_eq!(locals.placeholder, None, "local ownership still dropped");
        return;
    }
    assert_eq!(rec.seen("DELETE"), vec![fx.uri(PLACEHOLDER_MSG)]);
    if delete_ok {
        assert_eq!(locals.placeholder, None);
        assert!(locals.edit.is_empty());
        run_tick(&mut locals, &rec, &shared, &fx, true).await;
        assert_eq!(
            rec.seen("DELETE").len(),
            1,
            "committed cleanup never repeats"
        );
    } else {
        assert_eq!(
            locals.placeholder,
            msg(PLACEHOLDER_MSG),
            "DELETE failure keeps it"
        );
        assert_eq!(locals.edit, "이전 편집");
        run_tick(&mut locals, &rec, &shared, &fx, true).await;
        assert_eq!(rec.seen("DELETE").len(), 2, "failed cleanup retries");
    }
}

async fn panel_parity_variant(guard: &RootGuard, case: u64, terminal: bool) {
    let footer_off = !crate::services::discord::single_message_panel_enabled();
    assert!(
        footer_off,
        "separate-panel mode must be pinned by the parent"
    );
    let fx = seed_row(guard.root.path(), case, terminal, false);
    let shared = crate::services::discord::make_shared_data_for_tests();
    let before = fx.row_bytes();
    let rec = recorder(fx.channel, true).await;
    let mut locals = tick_locals(&fx, None);
    locals.panel_id = msg(PANEL_MSG);
    locals.panel_text = "낡은 패널".to_string();
    let outcome = run_tick(&mut locals, &rec, &shared, &fx, false).await;
    if terminal {
        assert_eq!(outcome, CONTINUE);
        assert_eq!(rec.total(), 0, "terminal tick reaches the final gate");
        assert_eq!(locals.panel_text, "낡은 패널");
        assert_eq!(fx.row_bytes(), before);
    } else {
        assert_eq!(outcome, FALLTHROUGH);
        assert!(
            rec.seen("PATCH").contains(&fx.uri(PANEL_MSG)),
            "active ticks still run the extracted existing-panel refresh: {:?}",
            rec.seen("PATCH")
        );
        assert_ne!(locals.panel_text, "낡은 패널", "panel cache text updated");
    }
}

#[test]
fn committed_progress_tick_preserves_cleanup_and_panel_parity() {
    if std::env::var_os(PANEL_CHILD_ENV).is_some() {
        let (_lock, guard) = isolate_root();
        capture_warns(async {
            panel_parity_variant(&guard, 20, true).await;
            panel_parity_variant(&guard, 21, false).await;
        });
        return;
    }
    let name = {
        let (_lock, guard) = isolate_root();
        capture_warns(async {
            bridge_cleanup_variant(&guard, 14, true, false).await;
            bridge_cleanup_variant(&guard, 15, false, false).await;
            bridge_cleanup_variant(&guard, 16, true, true).await;
        });
        format!(
            "{}::committed_progress_tick_preserves_cleanup_and_panel_parity",
            module_path!().split_once("::").unwrap().1
        )
    };
    // The separate-status-panel branch sits behind a process-cached, default-ON
    // footer flag, so panel parity runs in a child that pins it OFF.
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", &name, "--nocapture"])
        .env(PANEL_CHILD_ENV, "1")
        .env("AGENTDESK_SINGLE_MESSAGE_PANEL", "0")
        .output()
        .expect("run panel-parity child");
    assert!(
        output.status.success(),
        "panel parity child failed: {output:?}"
    );
    assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed; 0 failed"));
}

#[path = "first_admission_tests.rs"]
mod first_admission_tests;
