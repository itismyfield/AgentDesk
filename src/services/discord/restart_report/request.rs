use super::*;
use crate::domain::lifecycle::InflightRestartMode;
use crate::services::discord::inflight::load_inflight_state_read_only;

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
    let reports = restart_reports_root().ok_or("restart report unavailable")?;
    let attempt = RestartAttempt(nonce.to_owned());
    let path = restart_attempt_report_path(&reports, &context, &attempt);
    let _lock = lock_restart_report_path(&path)?;
    if load_report(&path)?.is_none() {
        let turn = field("report_turn")
            .filter(|turn| !turn.is_empty())
            .and_then(|turn| {
                load_inflight_state_read_only(&context.provider, context.channel_id).filter(|row| {
                    row.restart_mode == Some(InflightRestartMode::DrainRestart)
                        && row.restart_generation == Some(generation)
                        && row.turn_nonce.as_deref() == Some(turn)
                })
            });
        write_restart_report(&path, &context, None, &attempt, None, turn.as_ref())?;
    }
    Ok(())
}
