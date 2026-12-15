//! Fresh admission is only for input; ordinary writer readiness retains its own meaning.

use super::{IntakeRoute, RemoteWriter, RuntimeHandoffKind, TransientIntake};
use crate::services::tui_o::writer::host;
use crate::services::tui_prompt_dedupe::clear_relaunch;

const FRESH_REFUSAL: &str = "O writer refused fresh input";

pub fn fresh_input_refused(detail: &str) -> bool {
    detail.starts_with(FRESH_REFUSAL)
}

pub async fn for_input_placement(provider: &str, channel: u64) -> IntakeRoute {
    classify_input_placement(provider, channel)
        .await
        .unwrap_or_else(|_| super::writer_unready(channel))
}

pub async fn text_for_input_placement(provider: &str, channel: &str) -> IntakeRoute {
    placement(provider, channel.parse().ok())
        .await
        .unwrap_or_else(RemoteWriter::hold)
}

pub async fn observe_input_placement(
    provider: &str,
    channel: u64,
) -> Result<IntakeRoute, RemoteWriter> {
    placement(provider, Some(channel)).await
}

pub async fn classify_input_placement(
    provider: &str,
    channel: u64,
) -> Result<IntakeRoute, TransientIntake> {
    classify(provider, Some(channel)).await
}

pub async fn classify_text_input_placement(
    provider: &str,
    channel: &str,
) -> Result<IntakeRoute, TransientIntake> {
    classify(provider, channel.parse().ok()).await
}

async fn classify(provider: &str, channel: Option<u64>) -> Result<IntakeRoute, TransientIntake> {
    let route = match placement(provider, channel).await {
        Ok(route) => route,
        Err(remote) => return Ok(remote.hold()),
    };
    match channel.and_then(|channel| transient_placement(provider, channel, &route)) {
        Some(reason) => Err(reason),
        None => Ok(route),
    }
}

pub fn transient_placement(
    provider: &str,
    channel: u64,
    route: &IntakeRoute,
) -> Option<TransientIntake> {
    let Some(kind) = super::super::owned_kind(channel) else {
        // As `writer_wait`: only a gateway owner whose writer has not failed keeps it local.
        use crate::services::tui_o::ownership::{GatewayOwnership::Owned, gate};
        let owned = matches!(gate(provider).current(), Owned { .. });
        let up = owned
            && crate::services::tui_o::writer::host::channel_startup_failure(channel).is_none();
        let held = super::prelaunch_reserved(channel) && *route == super::writer_unready(channel);
        return (provider == "claude" && up && held).then_some(TransientIntake::WriterStarting);
    };
    let mut reason = None;
    super::judge_with(provider, channel, kind, |channel| {
        reason = super::writer_wait(provider, channel);
        IntakeRoute::Gateway
    });
    match (reason, route) {
        (Some(TransientIntake::GatewayLease), IntakeRoute::Gateway) => reason,
        (Some(_), _) if *route == super::writer_unready(channel) => reason,
        (Some(TransientIntake::ExecutionRead), IntakeRoute::Hold(detail))
            if super::super::boot_snapshot()
                .and_then(|s| s.execution(channel))
                .is_some_and(|view| view.permit.as_ref().err() == Some(detail)) =>
        {
            reason
        }
        _ => None,
    }
}

async fn placement(provider: &str, channel: Option<u64>) -> Result<IntakeRoute, RemoteWriter> {
    if let Some(channel) = channel
        && let Err(detail) = super::super::resolve_reserved_child(provider, channel).await
    {
        return Ok(IntakeRoute::Hold(detail));
    }
    if !channel.is_some_and(|channel| selected_codex_input(provider, channel)) {
        let route = super::placed_with(provider, channel, super::judge)?;
        return Ok(match channel {
            Some(channel) => claude_missing_route(provider, channel, route).await,
            None => route,
        });
    }
    let provider = provider.to_owned();
    tokio::task::spawn_blocking(move || super::placed_with(&provider, channel, judge))
        .await
        .unwrap_or_else(|error| Ok(observation_failed(error)))
}

/// A claimed row keeps its adoption; only its current intake eligibility is checked again.
pub async fn for_claimed_input(
    provider: &str,
    channel: u64,
    row: i64,
    phase: &'static str,
) -> IntakeRoute {
    if let Err(detail) = super::super::claimed_child_input(channel) {
        return IntakeRoute::Hold(detail);
    }
    input_route(provider, channel, phase, Some(row)).await
}

pub async fn accepts_queued_input(provider: &str, channel: u64) -> bool {
    input_route(provider, channel, "discovery", None).await == IntakeRoute::Gateway
}

async fn input_route(
    provider: &str,
    channel: u64,
    phase: &'static str,
    row: Option<i64>,
) -> IntakeRoute {
    if !selected_codex_input(provider, channel) {
        return claude_missing_route(provider, channel, super::route(provider, channel)).await;
    }
    let provider = provider.to_owned();
    blocking_route(move || {
        super::route_parsed_with(
            &provider,
            || Some(channel),
            |provider, channel, kind| judge_at(provider, channel, kind, phase, row),
        )
    })
    .await
}

/// Advisory discovery only; both claimed-row boundaries observe eligibility again.
pub async fn held_input_channels(provider: &str) -> Result<Vec<String>, String> {
    if provider.trim().eq_ignore_ascii_case("claude") {
        let mut held = Vec::new();
        for raw in super::held_channels(provider) {
            if let Ok(channel) = raw.parse::<u64>()
                && admits_claude_missing(provider, channel, &super::route(provider, channel)).await
            {
                continue;
            }
            held.push(raw);
        }
        return Ok(held);
    }
    if !provider.trim().eq_ignore_ascii_case("codex")
        || !super::super::owned_channels()
            .iter()
            .any(|(channel, _)| selected_codex_input(provider, *channel))
    {
        return Ok(super::held_channels(provider));
    }
    let provider = provider.to_owned();
    tokio::task::spawn_blocking(move || super::held_with(&provider, judge_discovery))
        .await
        .map_err(|error| format!("O input discovery failed: {error}"))
}

async fn admits_claude_missing(provider: &str, channel: u64, route: &IntakeRoute) -> bool {
    #[cfg(unix)]
    {
        super::can_check_claude_missing(provider, channel, route)
            && host::claude_missing_can_start(channel).await
    }
    #[cfg(not(unix))]
    {
        let _ = (provider, channel, route);
        false
    }
}

pub(super) async fn claude_missing_route(
    provider: &str,
    channel: u64,
    route: IntakeRoute,
) -> IntakeRoute {
    if admits_claude_missing(provider, channel, &route).await {
        IntakeRoute::Gateway
    } else {
        route
    }
}

pub fn selected_codex_input(provider: &str, channel: u64) -> bool {
    provider.trim().eq_ignore_ascii_case("codex")
        && channel == crate::services::codex_tui::canary::CANARY_CHANNEL
        && super::super::owned_kind(channel) == Some(RuntimeHandoffKind::CodexTui)
}

async fn blocking_route(work: impl FnOnce() -> IntakeRoute + Send + 'static) -> IntakeRoute {
    tokio::task::spawn_blocking(work)
        .await
        .unwrap_or_else(observation_failed)
}

fn observation_failed(error: tokio::task::JoinError) -> IntakeRoute {
    IntakeRoute::Hold(format!("O input observation failed: {error}"))
}

fn judge(provider: &str, channel: u64, kind: RuntimeHandoffKind) -> IntakeRoute {
    judge_at(provider, channel, kind, "placement", None)
}

fn judge_discovery(provider: &str, channel: u64, kind: RuntimeHandoffKind) -> IntakeRoute {
    judge_at(provider, channel, kind, "discovery", None)
}

fn judge_at(
    provider: &str,
    channel: u64,
    kind: RuntimeHandoffKind,
    phase: &'static str,
    row: Option<i64>,
) -> IntakeRoute {
    let mut reason = "provider_or_turn_guard";
    let route = super::judge_with(provider, channel, kind, |channel| {
        if kind != RuntimeHandoffKind::CodexTui {
            return super::writer_route(channel);
        }
        if clear_relaunch::successor_unproved_for_channel(channel) {
            reason = "successor_unproved";
            return IntakeRoute::Hold(format!("O channel {channel} successor_unproved"));
        }
        if super::accepts(channel) {
            return IntakeRoute::Gateway;
        }
        if let Some(refusal) = host::initial_fresh_refusal(channel) {
            reason = refusal;
            return IntakeRoute::Hold(format!("{FRESH_REFUSAL} on channel {channel}: {refusal}"));
        }
        // The turn host judges the retired row; placement only sees the pin and the vacant pane.
        let herdr = clear_relaunch::herdr_bootstrap::local_eligible(channel).is_ok();
        if !herdr && clear_relaunch::input_reason_for_channel(channel).is_none() {
            reason = clear_relaunch::input_hold_reason_for_channel(channel);
            return IntakeRoute::Hold(format!("{FRESH_REFUSAL} on channel {channel}: {reason}"));
        }
        if let Some(refusal) = host::initial_fresh_refusal(channel) {
            reason = refusal;
            return IntakeRoute::Hold(format!("{FRESH_REFUSAL} on channel {channel}: {refusal}"));
        }
        if herdr && phase == "placement" {
            tracing::info!(
                channel,
                provider,
                reason = "herdr_retired_bootstrap",
                "[tui_o] input admission passed"
            );
        }
        IntakeRoute::Gateway
    });
    note(channel, provider, phase, row, reason, &route);
    route
}

fn note(
    channel: u64,
    provider: &str,
    phase: &'static str,
    row: Option<i64>,
    reason: &'static str,
    route: &IntakeRoute,
) {
    type Seen =
        std::collections::BTreeMap<(u64, &'static str), (Option<u64>, Option<i64>, &'static str)>;
    static LAST: std::sync::LazyLock<std::sync::Mutex<Seen>> =
        std::sync::LazyLock::new(Default::default);
    let key = (channel, phase);
    let generation = host::process_readiness().hosted_by(channel);
    let mut last = LAST.lock().unwrap_or_else(|error| error.into_inner());
    if !matches!(route, IntakeRoute::Hold(_)) {
        last.remove(&key);
    } else if last.insert(key, (generation, row, reason)) != Some((generation, row, reason)) {
        tracing::info!(
            channel,
            provider,
            phase,
            reason,
            "[tui_o] input admission held"
        );
    }
}
