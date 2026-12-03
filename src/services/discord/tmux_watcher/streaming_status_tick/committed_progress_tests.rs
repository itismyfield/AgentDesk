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

#[path = "first_admission_tests.rs"]
mod first_admission_tests;
