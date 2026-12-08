//! #5191: a terminal-committed row rejects late streaming republication from its
//! own pinned owner, and the tick then stops before any trailing preview write
//! while every pre-existing cleanup path keeps its effects.

pub(in crate::services::discord) use super::committed_progress_test_support::*;
use super::*;
use crate::services::discord::inflight::{
    InflightTurnIdentity, load_inflight_state, save_inflight_state,
};
use std::time::Duration;

#[path = "footer_retirement_raw_tests.rs"]
mod footer_retirement_raw_tests;

const PANEL_MSG: u64 = 5_191_700;
const CONTINUE: StreamingStatusTickOutcome = StreamingStatusTickOutcome::ContinueStreamingLoop;
const FALLTHROUGH: StreamingStatusTickOutcome = StreamingStatusTickOutcome::Fallthrough;
#[rustfmt::skip]
fn msg(id: u64) -> Option<serenity::MessageId> { Some(serenity::MessageId::new(id)) }

/// Local axum recorder: every Discord method/URI is captured, and no external
/// network, tmux or database call happens.
#[rustfmt::skip]
async fn recorder(channel: ChannelId, delete_ok: bool) -> Recorder {
    recorder_for_cycle(channel, delete_ok, false).await
}

#[rustfmt::skip]
struct TickLocals {
    last: tokio::time::Instant, spin: usize,
    host: WatchHost,
    placeholder: Option<serenity::MessageId>, restored: bool,
    edit: String, sent: usize, frozen: Vec<serenity::MessageId>,
    panel_id: Option<serenity::MessageId>, panel_text: String,
    external: bool, pin: Option<InflightTurnIdentity>,
    recent_stop: bool, missing: bool, reacquire: bool,
}

#[rustfmt::skip]
fn tick_locals(fx: &Fixture, placeholder: Option<u64>) -> TickLocals {
    TickLocals {
        last: tokio::time::Instant::now(), spin: 0,
        host: WatchHost::Legacy,
        placeholder: placeholder.map(serenity::MessageId::new), restored: false,
        edit: String::new(), sent: 0, frozen: Vec::new(),
        panel_id: None, panel_text: String::new(),
        external: false, pin: Some(fx.identity.clone()),
        recent_stop: false, missing: false, reacquire: false,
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
            generation_mtime_ns: 1, reset_incarnation: 0, source_stamp: None, claude_read: None,
        },
        streaming_source_matches: true,
        turn_identity: Some(&fx.identity),
        turn_nonce: fx.nonce.as_deref(),
        turn_delivered: &delivered_flag, host: &HostSnapshot::new(locals.host),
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
    update_streaming_status_tick(&ctx, turn, &mut render, &mut panel, &mut suppress).await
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

/// A long TUI frame leaves the parsed progress durable without publishing a preview.
#[test]
fn o_delegated_rollover_tick_writes_no_body() {
    use crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui;
    use crate::services::tui_o::cutover::test_override::bind_claude_tui_session;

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
        for (case, bound, delegated, host, placeholder) in [
            (14, false, false, WatchHost::Legacy, Some(PLACEHOLDER_MSG)),
            (15, true, true, WatchHost::Legacy, Some(PLACEHOLDER_MSG)),
            (16, true, false, WatchHost::Legacy, Some(PLACEHOLDER_MSG)),
            (17, true, false, WatchHost::Herdr, None),
        ] {
            let fx = seed_row(guard.root.path(), case, false, false);
            let shared = crate::services::discord::make_shared_data_for_tests();
            let rec = recorder(fx.channel, true).await;
            let mut locals = tick_locals(&fx, placeholder);
            locals.host = host;
            let _bound = bound.then(|| bind_claude_tui_session(&fx.tmux, &fx.output_path));
            let _forced = delegated.then(|| {
                crate::services::tui_o::cutover::test_override::force_channels(&[(
                    fx.channel.get(),
                    ClaudeTui,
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
            if bound {
                assert_eq!(
                    body_writes,
                    0,
                    "{host:?}, O selected={delegated}: no rollover edit or tail send \
                     (POST={}, PATCH={})",
                    rec.seen("POST").len(),
                    rec.seen("PATCH").len(),
                );
                assert_eq!(locals.placeholder, placeholder.and_then(msg));
                assert_eq!(locals.sent, 0);
                assert!(locals.frozen.is_empty());
                let row = load_inflight_state(&fx.provider, fx.channel.get()).unwrap();
                assert_eq!(row.full_response, body);
                assert_eq!(row.response_sent_offset, 0);
            } else {
                assert!(
                    body_writes >= 2,
                    "Legacy control must reach the rollover writes"
                );
            }
        }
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

#[path = "first_admission_tests.rs"]
mod first_admission_tests;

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
