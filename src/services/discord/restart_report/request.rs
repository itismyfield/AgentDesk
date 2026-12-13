use super::*;
use crate::domain::lifecycle::InflightRestartMode;
use crate::services::discord::inflight::{self, load_inflight_state_read_only};

pub(crate) fn requesting_turn_nonce(context: &RestartReportContext) -> Option<String> {
    load_inflight_state_read_only(&context.provider, context.channel_id)
        .filter(|row| {
            context
                .current_msg_id
                .is_none_or(|id| row.current_msg_id == id)
        })
        .and_then(|row| row.turn_nonce)
        .filter(|nonce| {
            nonce
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
}

pub(in crate::services::discord) fn record_committed_handoff(
    request: &str,
    nonce: &str,
) -> Result<(), RestartReportError> {
    let field = |key| {
        request
            .lines()
            .filter_map(|line| line.split_once('='))
            .find_map(|(name, value)| (name == key).then_some(value))
    };
    let generation = super::super::runtime_store::process_generation();
    if field("report_generation").and_then(|value| value.parse().ok()) != Some(generation) {
        return Ok(());
    }
    let (Some(provider), Some(channel_id)) = (
        field("report_provider").and_then(ProviderKind::from_str),
        field("report_channel")
            .and_then(|value| value.parse::<u64>().ok())
            .filter(|id| *id != 0),
    ) else {
        return Ok(());
    };
    let context = RestartReportContext {
        provider,
        channel_id,
        current_msg_id: field("report_message")
            .and_then(|value| value.parse::<u64>().ok())
            .filter(|id| *id != 0),
        channel_name: None,
    };
    let attempt = RestartAttempt(nonce.to_owned());
    let path =
        bound_path(&context.provider, channel_id, nonce).ok_or("restart report unavailable")?;
    let _lock = lock_restart_report_path(&path)?;
    let mut guard = field("report_turn")
        .filter(|turn| !turn.is_empty())
        .and_then(|turn| {
            let row = load_inflight_state_read_only(&context.provider, channel_id)?;
            (row.turn_nonce.as_deref() == Some(turn))
                .then(|| inflight::InflightEpisodePin::from_state(&row))
        })
        .map(|pin| {
            inflight::lock_inflight_episode(&context.provider, channel_id, &pin)
                .map_err(|_| "restart episode changed")
        })
        .transpose()?
        .filter(|guard| {
            guard.state().restart_mode == Some(InflightRestartMode::DrainRestart)
                && guard.state().restart_generation == Some(generation)
        });
    let row = guard.as_ref().map(inflight::LockedInflightEpisode::state);
    if let Some(report) = load_report(&path)? {
        if report.attempt != attempt
            || report.generation != generation
            || report.turn_id != row.map(inflight::InflightTurnState::effective_finalizer_turn_id)
        {
            return Err("restart handoff changed".into());
        }
    } else {
        write_restart_report(&path, &context, None, &attempt, None, row)?;
    }
    if let Some(guard) = guard.as_mut()
        && guard.state().restart_attempt.as_deref() != Some(nonce)
    {
        let mut updated = guard.state().clone();
        updated.restart_attempt = Some(attempt.0);
        if guard.persist_verified_under_guard(&updated, "record_committed_handoff")
            != inflight::GuardedSaveOutcome::Saved
        {
            return Err("restart attempt not persisted".into());
        }
    }
    Ok(())
}
