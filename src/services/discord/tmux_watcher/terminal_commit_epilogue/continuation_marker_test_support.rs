use super::super::pre_emit_guard::*;
use super::*;
use crate::services::discord::TmuxWatcherHandle;
use std::sync::{
    Mutex,
    atomic::{AtomicI64, AtomicU64},
};

pub fn handle(session: &str, output: &str) -> TmuxWatcherHandle {
    TmuxWatcherHandle {
        tmux_session_name: session.into(),
        output_path: output.into(),
        paused: Arc::new(AtomicBool::new(false)),
        resume_offset: Arc::new(Mutex::new(Some(73))),
        cancel: Arc::new(AtomicBool::new(false)),
        pause_epoch: Arc::new(AtomicU64::new(19)),
        turn_delivered: Arc::new(AtomicBool::new(false)),
        last_heartbeat_ts_ms: Arc::new(AtomicI64::new(0)),
    }
}

pub async fn guard_with_stale(
    shared: &Arc<SharedData>,
    channel_id: serenity::ChannelId,
    h: &TmuxWatcherHandle,
    buffer: &mut String,
    stale: bool,
) -> PreEmitGuardOutcome {
    run_pre_emit_guard(
        &PreEmitGuardContext {
            captured_turn: None,
            cancel: &h.cancel,
            http: &Arc::new(serenity::Http::new("fixture-no-network")),
            shared,
            channel_id,
            watcher_provider: &ProviderKind::Claude,
            tmux_session_name: &h.tmux_session_name,
            output_path: &h.output_path,
            paused: &h.paused,
            pause_epoch: &h.pause_epoch,
            turn_delivered: &h.turn_delivered,
        },
        PreEmitGuardLocals {
            epoch_snapshot: 19,
            monitor_auto_turn_deferred: false,
            placeholder_msg_id: None,
            turn_data_start_offset: 0,
            current_offset: 0,
            response_sent_offset: 0,
            data_start_offset: 0,
            stale_resume_detected: stale,
            last_edit_text: &String::new(),
        },
        &mut PreEmitGuardState {
            monitor_auto_turn_claimed: &mut false,
            monitor_auto_turn_finished: &mut false,
            monitor_auto_turn_synthetic_msg_id: &mut None,
            monitor_auto_turn_ledger_generation: &mut None,
            all_data: buffer,
            all_data_start_offset: &mut 0,
            all_data_fully_mirrored_to_session_relay: &mut false,
            all_data_session_bound_relay_ack: &mut None,
            all_data_first_forwarded_relay_sequence: &mut None,
            last_relayed_offset: &mut None,
            last_observed_generation_mtime_ns: &mut None,
            full_response: &mut String::new(),
        },
    )
    .await
}
