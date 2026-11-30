use super::legacy_state::DLQ_TASKS;
use super::*;
use crate::services::cluster::stream_relay::RelayProducer;
use crate::services::discord::inflight::{load_inflight_state, save_inflight_state};
use crate::services::discord::outbound::o_delivery_evidence::tests::{Fixture, bounded};
use std::sync::atomic::Ordering;

#[cfg(all(not(test), unix))]
#[path = "streaming_harness_tests.rs"]
pub mod streaming_harness_tests;
#[cfg(all(test, unix))]
pub use super::tests::streaming_harness_tests;

pub async fn flush_dlq_tasks() {
    let tasks = DLQ_TASKS.with(|tasks| std::mem::take(&mut *tasks.borrow_mut()));
    for task in tasks {
        tokio::time::timeout(std::time::Duration::from_secs(2), task)
            .await
            .unwrap()
            .unwrap();
    }
}

pub struct EvidenceFrame {
    pub(super) turn_start: u64,
    pub(super) batch_start: u64,
    pub(super) tail: String,
    pub(super) seed: RestoredResponseSeed,
    pub(super) body: Option<String>,
    pub(super) fresh: bool,
    /// The live (dev, ino) the watcher stats; the fixture's stored source when unset.
    pub(super) file: Option<(u64, u64)>,
    /// Inflight rows stored at each outer poll before this frame; `None` keeps the fixture's nonce.
    pub(super) polls: Option<Vec<Option<InflightTurnState>>>,
}

impl From<(u64, u64)> for EvidenceFrame {
    fn from((turn_start, batch_start): (u64, u64)) -> Self {
        Self {
            turn_start,
            batch_start,
            tail: String::new(),
            seed: RestoredResponseSeed::default(),
            body: None,
            fresh: true,
            file: None,
            polls: None,
        }
    }
}

pub(super) fn store_inflight(
    provider: &ProviderKind,
    channel: u64,
    state: Option<&InflightTurnState>,
) {
    match state {
        Some(state) => save_inflight_state(state).unwrap(),
        None => {
            crate::services::discord::inflight::clear_inflight_state(provider, channel);
        }
    }
}

/// The watcher's turn binding as production derives it: bound to the handed-off row at spawn,
/// then refreshed by each outer poll against the inflight row stored at that poll.
fn production_watcher_nonce(
    f: &Fixture,
    polls: &[Option<InflightTurnState>],
    consumed: u64,
) -> Option<String> {
    let provider = f.row.provider_kind().unwrap();
    let session = f.row.tmux_session_name.clone().unwrap();
    let stored = load_inflight_state(&provider, f.row.channel_id);
    let (mut identity, mut nonce) = (None, f.row.turn_nonce.clone());
    for poll in polls {
        store_inflight(&provider, f.row.channel_id, poll.as_ref());
        refresh_watcher_turn_identity(
            &mut identity,
            &mut nonce,
            &provider,
            ChannelId::new(f.row.channel_id),
            &session,
            consumed,
        );
    }
    store_inflight(&provider, f.row.channel_id, stored.as_ref());
    nonce
}

pub async fn plan(
    f: &Fixture,
    shared: &Arc<SharedData>,
    http: &Arc<serenity::Http>,
    before: Option<InflightTurnState>,
    producer: Option<RelayProducer>,
    target: &mut Option<SessionBoundRelayAckTarget>,
    mirrored: bool,
    frame: impl Into<EvidenceFrame>,
) {
    let EvidenceFrame {
        turn_start,
        batch_start,
        tail,
        seed,
        body,
        fresh,
        file,
        polls,
    } = frame.into();
    let watcher_nonce = match polls {
        Some(polls) => production_watcher_nonce(f, &polls, batch_start),
        None => f.row.turn_nonce.clone(),
    };
    let authorized = before.as_ref().is_some_and(|row| {
        row.turn_nonce == f.row.turn_nonce
            && row.effective_relay_owner_kind()
                != crate::services::discord::inflight::RelayOwnerKind::None
            && batch_start == row.turn_start_offset.unwrap_or(0)
    });
    let provider = f.row.provider_kind().unwrap();
    let session = f.row.tmux_session_name.clone().unwrap();
    let output = f.source.path.display().to_string();
    let binding = crate::services::tui_o::cutover::test_override::bind_tui_session(
        &session,
        f.row.runtime_kind.unwrap(),
        &output,
    );
    let context = TerminalRelayPlanContext {
        evidence_source: Some(file.unwrap_or((f.source.dev, f.source.ino))),
        http,
        shared,
        channel_id: ChannelId::new(f.row.channel_id),
        watcher_provider: &provider,
        tmux_session_name: &session,
        output_path: &output,
        inflight_before_relay: &before,
        cached_relay_producer: &producer,
        prompt_anchor_present_before_relay: false,
        external_input_lease_before_relay: false,
        session_bound_relay_turn_fully_mirrored: mirrored,
        session_bound_relay_turn_first_forwarded_sequence: target.as_ref().map(|t| t.sequence),
        split_trailing_turn_follows: false,
        startup_soft_terminal_authority: watcher_soft_terminal_has_turn_authority(
            Some(&f.row),
            &session,
            batch_start,
            watcher_nonce.as_deref(),
        ),
    };
    let mut claimed = false;
    let mut finished = false;
    let mut synthetic = None;
    let mut generation = None;
    let mut state = TerminalRelayPlanState {
        all_data_session_bound_relay_ack: target,
        monitor_auto_turn_claimed: &mut claimed,
        monitor_auto_turn_finished: &mut finished,
        monitor_auto_turn_synthetic_msg_id: &mut synthetic,
        monitor_auto_turn_ledger_generation: &mut generation,
    };
    let tools = WatcherToolState::new();
    let locals = TerminalRelayPlanLocals {
        current_offset: f.row.last_offset + tail.len() as u64,
        data_start_offset: batch_start,
        turn_data_start_offset: turn_start,
        all_data: &tail,
        full_response: body.as_ref().unwrap_or(&f.body),
        restored_response_seed: &seed,
        response_sent_offset: 0,
        has_assistant_response: true,
        terminal_kind: Some(WatcherTerminalKind::SoftStopHookSummary),
        task_notification_kind: None,
        assistant_text_seen: true,
        fresh_assistant_text_seen: fresh,
        tool_state: &tools,
        placeholder_msg_id: None,
        status_panel_msg_id: None,
    };
    let sends = f.sends.load(Ordering::SeqCst);
    let TerminalRelayPlanOutcome::Proceed(result) = bounded(
        "run_terminal_relay_plan",
        run_terminal_relay_plan(&context, locals, &mut state),
    )
    .await
    else {
        panic!("orphan seam bypassed")
    };
    drop(binding);
    flush_dlq_tasks().await;
    assert_eq!(result.watcher_direct_fallback_authorized, authorized);
    assert_eq!(
        result.watcher_direct_fallback_after_session_bound_ack,
        authorized
    );
    assert_eq!(
        f.sends.load(Ordering::SeqCst),
        sends,
        "terminal evidence cannot send a legacy body"
    );
}
