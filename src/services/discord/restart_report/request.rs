use super::*;
use crate::domain::lifecycle::InflightRestartMode;
use crate::services::discord::inflight::{self, load_inflight_state_read_only};

fn valid_turn(turn: &str) -> bool {
    !turn.is_empty() && turn.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

pub(crate) fn requesting_turn_nonce(context: &RestartReportContext) -> Option<String> {
    load_inflight_state_read_only(&context.provider, context.channel_id)
        .filter(|row| {
            context
                .current_msg_id
                .is_none_or(|id| row.current_msg_id == id)
        })
        .and_then(|row| row.turn_nonce)
        .filter(|nonce| valid_turn(nonce))
}

fn field<'a>(text: &'a str, key: &str) -> Option<&'a str> {
    let mut values = text
        .lines()
        .filter_map(|line| line.split_once('='))
        .filter_map(|(name, value)| (name == key).then_some(value));
    let first = values.next()?;
    values.next().is_none().then_some(first)
}

pub(super) fn committed(provider: &ProviderKind, row: &inflight::InflightTurnState) -> Option<()> {
    use crate::cli::restart_terminal_proof::request_artifact_path;
    let attempt = row.restart_attempt.as_deref()?;
    let root = super::super::runtime_store::agentdesk_root()?;
    let path = request_artifact_path(&root, "restart_persisted", attempt)?;
    let body = fs::read_to_string(path).ok()?;
    let cancelled = request_artifact_path(&root, "restart_cancelled", attempt)?;
    (!cancelled.try_exists().ok()?
        && field(&body, "nonce")? == attempt
        && field(&body, "report_provider")? == provider.as_str()
        && field(&body, "report_channel")?.parse::<u64>().ok()? == row.channel_id
        && field(&body, "report_turn")? == row.turn_nonce.as_deref()?
        && field(&body, "report_generation")?.parse::<u64>().ok()? == row.restart_generation?)
        .then_some(())
}

pub(in crate::services::discord) fn prepare_handoff(
    request: &str,
    nonce: &str,
) -> Result<String, RestartReportError> {
    let field = |key| field(request, key);
    let generation = super::super::runtime_store::process_generation();
    if field("report_generation").and_then(|value| value.parse().ok()) != Some(generation) {
        return Ok(String::new());
    }
    let (Some(provider), Some(channel_id)) = (
        field("report_provider").and_then(ProviderKind::from_str),
        field("report_channel")
            .and_then(|value| value.parse::<u64>().ok())
            .filter(|id| *id != 0),
    ) else {
        return Ok(String::new());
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
        .filter(|turn| valid_turn(turn))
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
                && guard
                    .state()
                    .restart_attempt
                    .as_deref()
                    .is_none_or(|old| old == nonce)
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
    let Some(guard) = guard.as_mut() else {
        return Ok(String::new());
    };
    if guard.state().restart_attempt.is_none() {
        let mut updated = guard.state().clone();
        updated.restart_attempt = Some(attempt.0);
        if guard.persist_verified_under_guard(&updated, "prepare_handoff")
            != inflight::GuardedSaveOutcome::Saved
        {
            return Err("restart attempt not persisted".into());
        }
    }
    let turn = guard
        .state()
        .turn_nonce
        .as_deref()
        .ok_or("missing request turn")?;
    Ok(format!(
        "report_provider={}\nreport_channel={channel_id}\nreport_generation={generation}\nreport_turn={turn}\n",
        context.provider.as_str()
    ))
}
