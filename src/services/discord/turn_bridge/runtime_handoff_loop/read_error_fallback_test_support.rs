use super::handoff_fixture_test_support::dispatch_process_handoff;
use super::*;
use crate::services::discord::inflight::GuardedSaveOutcome;
use crate::services::provider::FollowupResult;
use crate::services::session_backend::ReadOutputFailure;
use std::sync::atomic::{AtomicBool, Ordering};

pub async fn stamp_failed_followup_read_for_test(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    state: &mut InflightTurnState,
    (tmux_session_name, output_path, input_fifo_path): (&str, &str, &str),
    (start_offset, failed_at): (u64, u64),
    incumbent_cancel: &Arc<AtomicBool>,
) {
    let channel = ChannelId::new(state.channel_id);
    let incumbent = shared
        .tmux_watchers
        .get(&channel)
        .expect("attached T0 watcher");
    assert!(Arc::ptr_eq(&incumbent.cancel, incumbent_cancel));
    assert!(
        incumbent.paused.load(Ordering::Acquire),
        "turn start paused it"
    );
    drop(incumbent);
    let failure = ReadOutputFailure::new("Failed to read output file", failed_at, false);
    let mut handed = None;
    let recovered = failure.recover_followup(|failure| {
        assert!(crate::services::tmux_diagnostics::tmux_session_has_live_pane(tmux_session_name));
        assert!(std::fs::metadata(input_fifo_path).is_ok());
        let end = std::fs::metadata(output_path).unwrap().len();
        let last_offset = failure.last_offset.min(end);
        assert!(start_offset <= last_offset);
        handed = Some(last_offset);
        Ok(FollowupResult::Delivered)
    });
    assert_eq!(recovered, Ok(FollowupResult::Delivered));
    let last_offset = handed.expect("the fallback chose a resume offset");
    assert_eq!(last_offset, failed_at, "resumed where the read failed");
    let message = RuntimeHandoffLoopMessage::RuntimeReady {
        handoff: RuntimeHandoff::ClaudeTui {
            transcript_path: output_path.to_string(),
            turn_read: None,
            tmux_session_name: tmux_session_name.to_string(),
            last_offset,
        },
    };
    let mut dirty = false;
    let observed =
        dispatch_process_handoff(shared, provider, state, message, &mut dirty, false).await;
    assert_eq!(observed.outcome, Some(GuardedSaveOutcome::Saved));
    let current = shared
        .tmux_watchers
        .get(&channel)
        .expect("T0 watcher remains registered");
    assert!(Arc::ptr_eq(&current.cancel, incumbent_cancel));
    assert!(!current.cancel.load(Ordering::Acquire));
    assert!(current.paused.load(Ordering::Acquire));
}
