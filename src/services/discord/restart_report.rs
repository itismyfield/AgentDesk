use super::gateway::ClassifiedOutboundPostError;
use super::outbound::delivery_record::DeliveryRecordLock;
use super::runtime_store::{atomic_write, discord_restart_reports_root, fsync_parent_dir};
use super::settings::{BotChannelRoutingGuardFailure, validate_bot_channel_routing};
use super::{SharedData, mailbox_snapshot};
use crate::cli::restart_terminal_proof::{RestartTerminalProof, terminal_proof};
use crate::services::provider::ProviderKind;
use chrono::NaiveDateTime;
use poise::serenity_prelude as serenity;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
#[cfg(test)]
#[path = "restart_report/capacity_tests.rs"]
mod capacity;
#[cfg(test)]
#[path = "restart_report/model_tests.rs"]
mod model;
const RESTART_REPORT_VERSION: u32 = 2;
const AWAITING_REPORT_MAX_AGE: chrono::Duration = chrono::Duration::minutes(5);
const DELIVERY_RETRY_WINDOW: chrono::Duration = chrono::Duration::minutes(30);
const MAX_DELIVERY_BACKOFF_SECS: i64 = 60;
use crate::services::provider::restart_report_env::{
    RESTART_REPORT_CHANNEL_ENV, RESTART_REPORT_PROVIDER_ENV,
};
#[derive(Debug, Clone)]
pub(crate) struct RestartReportContext {
    pub provider: ProviderKind,
    pub channel_id: u64,
    pub current_msg_id: Option<u64>,
    pub channel_name: Option<String>,
}
impl RestartReportContext {
    pub(crate) fn from_bridge(
        provider: ProviderKind,
        channel_id: u64,
        current_msg_id: Option<u64>,
        channel_name: Option<String>,
    ) -> Self {
        Self {
            provider,
            channel_id,
            current_msg_id,
            channel_name,
        }
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub(crate) struct RestartAttempt(String);
impl RestartAttempt {
    pub(crate) fn new() -> Self {
        Self(uuid::Uuid::new_v4().to_string())
    }
    pub(crate) fn as_str(&self) -> &str {
        &self.0
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum RestartFailure {
    Cancelled,
    RolledBack,
    Unverified,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", content = "reason", rename_all = "snake_case")]
pub(crate) enum RestartReportState {
    Awaiting,
    Succeeded,
    Failed(RestartFailure),
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct RestartCompletionReport {
    pub version: u32,
    pub provider: String,
    pub channel_id: u64,
    pub attempt: RestartAttempt,
    #[serde(default)]
    pub predecessor: Option<RestartAttempt>,
    pub state: RestartReportState,
    pub created_at: String,
    #[serde(default)]
    pub current_msg_id: Option<u64>,
    #[serde(default)]
    pub channel_name: Option<String>,
    #[serde(default)]
    pub user_msg_id: Option<u64>,
    #[serde(default)]
    pub generation: u64,
    #[serde(default)]
    pub doctor_summary: Option<serde_json::Value>,
    #[serde(default)]
    delivery_failure_count: u32,
    #[serde(default)]
    first_delivery_failure_at: Option<NaiveDateTime>,
    #[serde(default)]
    next_delivery_at: Option<NaiveDateTime>,
}
impl RestartCompletionReport {
    fn provider_kind(&self) -> Option<ProviderKind> {
        ProviderKind::from_str(&self.provider)
    }
}
pub(crate) type RestartReportError = String;
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SettleOutcome {
    Settled,
    Absent,
    Stale,
    AlreadyTerminal,
}
pub(crate) fn restart_report_context_from_env() -> Option<RestartReportContext> {
    let provider = ProviderKind::from_str(&std::env::var(RESTART_REPORT_PROVIDER_ENV).ok()?)?;
    let channel_id = std::env::var(RESTART_REPORT_CHANNEL_ENV)
        .ok()?
        .parse()
        .ok()?;
    Some(RestartReportContext {
        provider,
        channel_id,
        current_msg_id: None,
        channel_name: None,
    })
}
fn restart_reports_root() -> Option<PathBuf> {
    discord_restart_reports_root()
}
fn restart_provider_dir(root: &Path, provider: &ProviderKind) -> PathBuf {
    root.join(provider.as_str())
}
pub(super) fn restart_report_path(
    root: &Path,
    provider: &ProviderKind,
    channel_id: u64,
) -> PathBuf {
    restart_provider_dir(root, provider).join(format!("{channel_id}.json"))
}
pub(super) fn restart_attempt_report_path(
    root: &Path,
    context: &RestartReportContext,
    attempt: &RestartAttempt,
) -> PathBuf {
    restart_provider_dir(root, &context.provider).join(format!(
        "{}.{}.json",
        context.channel_id,
        attempt.as_str()
    ))
}
fn lock_restart_report_path(path: &Path) -> Result<DeliveryRecordLock, String> {
    super::outbound::delivery_record::lock_record_path(path)
}
fn save_report(path: &Path, report: &RestartCompletionReport) -> Result<(), String> {
    let json = serde_json::to_string_pretty(report).map_err(|error| error.to_string())?;
    atomic_write(path, &json)?;
    fsync_parent_dir(path).map_err(|error| error.to_string())
}
#[derive(Deserialize)]
#[rustfmt::skip]
struct LegacyRestartReport {
    version: u32, provider: String, channel_id: u64, status: String, completed_at: String,
    #[serde(default)] current_msg_id: Option<u64>, #[serde(default)] channel_name: Option<String>, #[serde(default)] user_msg_id: Option<u64>, #[serde(default)] generation: u64, #[serde(default)] doctor_summary: Option<serde_json::Value>,
}
#[rustfmt::skip]
fn load_report(path: &Path) -> Result<Option<RestartCompletionReport>, String> {
    let raw = match fs::read_to_string(path) { Ok(raw) => raw, Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None), Err(error) => return Err(error.to_string()) };
    if let Ok(report) = serde_json::from_str::<RestartCompletionReport>(&raw) && report.version == RESTART_REPORT_VERSION { return Ok(Some(report)); }
    if let Ok(old) = serde_json::from_str::<LegacyRestartReport>(&raw) && old.version == 1 {
        if old.status == "skipped" { fs::remove_file(path).map_err(|e| e.to_string())?; return Ok(None); }
        let state = match old.status.as_str() { "ok" => RestartReportState::Succeeded, "pending" | "sigterm" => RestartReportState::Awaiting, "rolled_back" => RestartReportState::Failed(RestartFailure::RolledBack), _ => RestartReportState::Failed(RestartFailure::Unverified) };
        let report = RestartCompletionReport { version: RESTART_REPORT_VERSION, provider: old.provider, channel_id: old.channel_id, attempt: RestartAttempt::new(), predecessor: None, state, created_at: old.completed_at, current_msg_id: old.current_msg_id, channel_name: old.channel_name, user_msg_id: old.user_msg_id, generation: old.generation, doctor_summary: old.doctor_summary, delivery_failure_count: 0, first_delivery_failure_at: None, next_delivery_at: None };
        save_report(path, &report)?; return Ok(Some(report));
    }
    let quarantine = path.with_extension("json.invalid"); let _ = fs::remove_file(&quarantine);
    if fs::rename(path, &quarantine).is_ok() { tracing::warn!("quarantined corrupt or unsupported restart report {}", path.display()); }
    Ok(None)
}
pub(crate) fn announce_restart(
    context: &RestartReportContext,
) -> Result<RestartAttempt, RestartReportError> {
    announce_restart_in_root(
        &restart_reports_root().ok_or_else(|| "restart report unavailable".to_string())?,
        context,
    )
}
pub(crate) fn prepare_restart_handoff(
    context: &RestartReportContext,
    claim: Option<&RestartAttempt>,
) -> Result<RestartAttempt, RestartReportError> {
    let (Some(reports), Some(runtime)) = (
        restart_reports_root(),
        super::runtime_store::agentdesk_root(),
    ) else {
        return Err("restart report unavailable".to_string());
    };
    prepare_restart_handoff_in_root(&reports, &runtime, context, claim)
}
pub(super) fn prepare_restart_handoff_in_root(
    reports: &Path,
    runtime: &Path,
    context: &RestartReportContext,
    claim: Option<&RestartAttempt>,
) -> Result<RestartAttempt, RestartReportError> {
    let attempt = RestartAttempt::new();
    let canonical = restart_report_path(reports, &context.provider, context.channel_id);
    let _lock = lock_restart_report_path(&canonical)?;
    let prior = load_report(&canonical).ok().flatten();
    let adopted = claim.and_then(|claim| {
        prior.as_ref().filter(|report| {
            report.attempt == *claim
                && matches!(report.state, RestartReportState::Awaiting)
                && report.generation == super::runtime_store::process_generation()
                && restart_terminal_state(runtime, claim).is_none()
        })
    });
    write_restart_report(
        &restart_attempt_report_path(reports, context, &attempt),
        context,
        adopted,
        &attempt,
        adopted.map(|report| report.attempt.clone()),
    )
}
pub(crate) fn clear_restart_handoff(context: &RestartReportContext, attempt: &RestartAttempt) {
    let Some(root) = restart_reports_root() else {
        return;
    };
    let _ = compare_delete(
        &restart_attempt_report_path(&root, context, attempt),
        attempt,
    );
}
pub(super) fn announce_restart_in_root(
    root: &Path,
    context: &RestartReportContext,
) -> Result<RestartAttempt, RestartReportError> {
    let attempt = RestartAttempt::new();
    let path = restart_report_path(root, &context.provider, context.channel_id);
    let _lock = lock_restart_report_path(&path)?;
    let prior = load_report(&path)?;
    if let Some(report) = prior
        .as_ref()
        .filter(|report| !matches!(report.state, RestartReportState::Awaiting))
    {
        let archived = restart_attempt_report_path(root, context, &report.attempt);
        if !archived.exists() {
            save_report(&archived, report)?;
        }
    }
    write_restart_report(&path, context, prior.as_ref(), &attempt, None)
}
fn write_restart_report(
    path: &Path,
    context: &RestartReportContext,
    prior: Option<&RestartCompletionReport>,
    attempt: &RestartAttempt,
    predecessor: Option<RestartAttempt>,
) -> Result<RestartAttempt, RestartReportError> {
    let report = RestartCompletionReport {
        version: RESTART_REPORT_VERSION,
        provider: context.provider.as_str().to_string(),
        channel_id: context.channel_id,
        attempt: attempt.clone(),
        predecessor,
        state: RestartReportState::Awaiting,
        created_at: chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string(),
        current_msg_id: context
            .current_msg_id
            .or_else(|| prior.and_then(|report| report.current_msg_id)),
        channel_name: context
            .channel_name
            .clone()
            .or_else(|| prior.and_then(|report| report.channel_name.clone())),
        user_msg_id: prior.and_then(|report| report.user_msg_id),
        generation: super::runtime_store::process_generation(),
        doctor_summary: Some(crate::cli::doctor::startup::latest_startup_doctor_health_json(true)),
        delivery_failure_count: 0,
        first_delivery_failure_at: None,
        next_delivery_at: None,
    };
    save_report(path, &report)?;
    Ok(attempt.clone())
}
pub(crate) fn restart_claim_for_context(context: &RestartReportContext) -> Option<RestartAttempt> {
    restart_reports_root().and_then(|reports| {
        super::runtime_store::agentdesk_root()
            .and_then(|runtime| restart_claim_for_context_in_root(&reports, &runtime, context))
    })
}
pub(super) fn restart_claim_for_context_in_root(
    root: &Path,
    runtime_root: &Path,
    context: &RestartReportContext,
) -> Option<RestartAttempt> {
    let path = restart_report_path(root, &context.provider, context.channel_id);
    let _lock = lock_restart_report_path(&path).ok()?;
    let report = load_report(&path).ok().flatten()?;
    if matches!(report.state, RestartReportState::Awaiting)
        && report.generation == super::runtime_store::process_generation()
        && restart_terminal_state(runtime_root, &report.attempt).is_none()
    {
        return Some(report.attempt);
    }
    if matches!(report.state, RestartReportState::Awaiting) {
        let _ = fs::remove_file(path);
    }
    None
}
pub(crate) fn settle_restart_handoff(
    context: &RestartReportContext,
    attempt: &RestartAttempt,
    state: RestartReportState,
) -> Result<SettleOutcome, RestartReportError> {
    let root = restart_reports_root().ok_or_else(|| "restart report unavailable".to_string())?;
    settle_restart_path(
        &restart_attempt_report_path(&root, context, attempt),
        attempt,
        state,
    )
}
#[cfg(test)]
pub(super) fn settle_restart_in_root(
    root: &Path,
    context: &RestartReportContext,
    attempt: &RestartAttempt,
    state: RestartReportState,
) -> Result<SettleOutcome, RestartReportError> {
    debug_assert!(!matches!(state, RestartReportState::Awaiting));
    settle_restart_path(
        &restart_report_path(root, &context.provider, context.channel_id),
        attempt,
        state,
    )
}
fn settle_restart_path(
    path: &Path,
    attempt: &RestartAttempt,
    state: RestartReportState,
) -> Result<SettleOutcome, RestartReportError> {
    let _lock = lock_restart_report_path(path)?;
    let Some(mut report) = load_report(path)? else {
        return Ok(SettleOutcome::Absent);
    };
    if report.attempt != *attempt {
        return Ok(SettleOutcome::Stale);
    }
    if !matches!(report.state, RestartReportState::Awaiting) {
        return Ok(SettleOutcome::AlreadyTerminal);
    }
    report.state = state;
    save_report(path, &report)?;
    Ok(SettleOutcome::Settled)
}
pub(crate) fn load_restart_report(
    provider: &ProviderKind,
    channel_id: u64,
) -> Option<RestartCompletionReport> {
    let root = restart_reports_root()?;
    let path = restart_report_path(&root, provider, channel_id);
    let _lock = lock_restart_report_path(&path).ok()?;
    load_report(&path)
        .ok()
        .flatten()
        .filter(|report| report.provider_kind().as_ref() == Some(provider))
}
pub(crate) fn clear_restart_report(
    provider: &ProviderKind,
    channel_id: u64,
    attempt: &RestartAttempt,
) {
    let Some(root) = restart_reports_root() else {
        return;
    };
    let path = restart_report_path(&root, provider, channel_id);
    let _ = compare_delete(&path, attempt);
}
pub(crate) fn clear_loaded_restart_report(report: Option<&RestartCompletionReport>) {
    let Some(report) = report else {
        return;
    };
    let Some(provider) = report.provider_kind() else {
        return;
    };
    clear_restart_report(&provider, report.channel_id, &report.attempt);
}
pub(super) fn compare_delete(
    path: &Path,
    attempt: &RestartAttempt,
) -> Result<SettleOutcome, RestartReportError> {
    let _lock = lock_restart_report_path(path)?;
    let Some(report) = load_report(path)? else {
        return Ok(SettleOutcome::Absent);
    };
    if report.attempt != *attempt {
        return Ok(SettleOutcome::Stale);
    }
    remove_report_file(path)?;
    Ok(SettleOutcome::Settled)
}

fn remove_report_file(path: &Path) -> Result<(), RestartReportError> {
    fs::remove_file(path).map_err(|error| error.to_string())
}

pub(super) fn load_restart_reports_in_root(
    root: &Path,
    provider: &ProviderKind,
) -> Vec<(PathBuf, RestartCompletionReport)> {
    let Ok(entries) = fs::read_dir(restart_provider_dir(root, provider)) else {
        return Vec::new();
    };
    entries
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let path = entry.path();
            if path.extension().and_then(|extension| extension.to_str()) != Some("json") {
                return None;
            }
            let _lock = lock_restart_report_path(&path).ok()?;
            load_report(&path)
                .ok()
                .flatten()
                .map(|report| (path, report))
        })
        .filter(|(_, report)| report.provider_kind().as_ref() == Some(provider))
        .collect()
}
fn load_restart_reports(provider: &ProviderKind) -> Vec<(PathBuf, RestartCompletionReport)> {
    restart_reports_root()
        .map(|root| load_restart_reports_in_root(&root, provider))
        .unwrap_or_default()
}
pub(super) fn restart_terminal_state(
    runtime_root: &Path,
    attempt: &RestartAttempt,
) -> Option<RestartReportState> {
    match terminal_proof(runtime_root, attempt.as_str()) {
        RestartTerminalProof::Persisted => Some(RestartReportState::Succeeded),
        RestartTerminalProof::Cancelled => {
            Some(RestartReportState::Failed(RestartFailure::Cancelled))
        }
        RestartTerminalProof::Pending => None,
    }
}
#[rustfmt::skip]
fn awaiting_report_expired_at(report: &RestartCompletionReport, now: chrono::NaiveDateTime) -> bool {
    chrono::NaiveDateTime::parse_from_str(&report.created_at, "%Y-%m-%d %H:%M:%S").map(|created_at| now.signed_duration_since(created_at) >= AWAITING_REPORT_MAX_AGE).unwrap_or(true)
}
#[rustfmt::skip]
fn settle_awaiting_for_flush(path: &Path, report: &mut RestartCompletionReport, runtime_root: Option<&Path>, now: chrono::NaiveDateTime) -> bool {
    if !matches!(report.state, RestartReportState::Awaiting) { return true; }
    let terminal = runtime_root.and_then(|root| restart_terminal_state(root, &report.attempt)).or_else(|| awaiting_report_expired_at(report, now).then_some(RestartReportState::Failed(RestartFailure::Unverified)));
    let Some(terminal) = terminal else { return false; };
    if !matches!(settle_restart_path(path, &report.attempt, terminal.clone()), Ok(SettleOutcome::Settled)) { return false; }
    report.state = terminal; true
}
#[rustfmt::skip]
fn restart_delivery_nonce(attempt: &RestartAttempt) -> String {
    format!("adkrr{}", super::outbound::outbound_fingerprint(&["restart-report-delivery-v1", attempt.as_str()]))
}
fn lock_current_report(
    path: &Path,
    expected: &RestartCompletionReport,
) -> Result<Option<(DeliveryRecordLock, RestartCompletionReport)>, RestartReportError> {
    let lock = lock_restart_report_path(path)?;
    Ok(load_report(path)?
        .filter(|report| report.attempt == expected.attempt && report.state == expected.state)
        .map(|report| (lock, report)))
}

#[cfg(test)]
fn current_report_delivery_nonce(
    path: &Path,
    expected: &RestartCompletionReport,
) -> Option<String> {
    let (_, report) = lock_current_report(path, expected).ok().flatten()?;
    Some(restart_delivery_nonce(&report.attempt))
}

fn delivery_retry_expired_at(report: &RestartCompletionReport, now: NaiveDateTime) -> bool {
    report
        .first_delivery_failure_at
        .is_some_and(|first| now.signed_duration_since(first) >= DELIVERY_RETRY_WINDOW)
}

fn expire_report_delivery(path: &Path, report: &RestartCompletionReport) -> Result<(), String> {
    remove_report_file(path)?;
    tracing::warn!(
        provider = %report.provider,
        channel_id = report.channel_id,
        attempt = %report.attempt.as_str(),
        failures = report.delivery_failure_count,
        "restart report delivery retry window expired"
    );
    Ok(())
}

fn settle_transient_send<C>(
    path: &Path,
    expected: &RestartCompletionReport,
    now: &C,
) -> Result<(), RestartReportError>
where
    C: Fn() -> NaiveDateTime + Send + Sync,
{
    let Some((_lock, mut report)) = lock_current_report(path, expected)? else {
        return Ok(());
    };
    let settled_at = now();
    if delivery_retry_expired_at(&report, settled_at) {
        return expire_report_delivery(path, &report);
    }
    report.first_delivery_failure_at.get_or_insert(settled_at);
    report.delivery_failure_count = report.delivery_failure_count.saturating_add(1);
    let backoff_secs =
        (1_i64 << report.delivery_failure_count.min(6)).min(MAX_DELIVERY_BACKOFF_SECS);
    report.next_delivery_at =
        settled_at.checked_add_signed(chrono::Duration::seconds(backoff_secs));
    save_report(path, &report)
}

async fn send_report<C>(
    http: &Arc<serenity::Http>,
    shared: &Arc<SharedData>,
    path: &Path,
    channel_id: serenity::ChannelId,
    text: &str,
    report: &RestartCompletionReport,
    now: &C,
) -> Option<Result<(), ClassifiedOutboundPostError>>
where
    C: Fn() -> NaiveDateTime + Send + Sync,
{
    let nonce = {
        let (_lock, current) = lock_current_report(path, report).ok().flatten()?;
        if delivery_retry_expired_at(&current, now()) {
            let _ = expire_report_delivery(path, &current);
            return None;
        }
        restart_delivery_nonce(&current.attempt)
    };
    // The lock is released before HTTP. The nonce fences duplicates for this attempt.
    Some(
        super::gateway::send_outbound_message_with_nonce_classified(
            Arc::clone(http),
            Arc::clone(shared),
            channel_id,
            text,
            &nonce,
        )
        .await
        .map(|_| ()),
    )
}

fn consume_after_send_acceptance(path: &Path, attempt: &RestartAttempt, accepted: bool) {
    if accepted {
        let _ = compare_delete(path, attempt);
    }
}
fn consume_report_for_routing_failure(
    path: &Path,
    report: &RestartCompletionReport,
    reason: BotChannelRoutingGuardFailure,
) {
    if !reason.is_expected_cross_bot_skip()
        && matches!(
            compare_delete(path, &report.attempt),
            Ok(SettleOutcome::Settled)
        )
    {
        tracing::warn!(
            provider = %report.provider,
            channel_id = report.channel_id,
            attempt = %report.attempt.as_str(),
            "restart report provider mismatch"
        );
    }
}
pub(super) async fn flush_restart_reports(
    http: &Arc<serenity::Http>,
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
) {
    flush_restart_reports_with_clock(http, shared, provider, || {
        chrono::Local::now().naive_local()
    })
    .await;
}

async fn flush_restart_reports_with_clock<C>(
    http: &Arc<serenity::Http>,
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    now: C,
) where
    C: Fn() -> NaiveDateTime + Send + Sync,
{
    let runtime_root = super::runtime_store::agentdesk_root();
    let mut reports = load_restart_reports(provider);
    let predecessors: HashSet<_> = reports
        .iter()
        .filter_map(|(_, report)| report.predecessor.clone())
        .collect();
    reports.retain(|(path, report)| {
        if predecessors.contains(&report.attempt) {
            let _ = compare_delete(path, &report.attempt);
            false
        } else {
            true
        }
    });
    for (path, mut report) in reports {
        if !settle_awaiting_for_flush(&path, &mut report, runtime_root.as_deref(), now()) {
            continue;
        }
        if let Some(predecessor) = report.predecessor.as_ref() {
            let canonical = restart_report_path(
                path.parent().and_then(Path::parent).unwrap_or(&path),
                provider,
                report.channel_id,
            );
            let _ = compare_delete(&canonical, predecessor);
        }
        if matches!(
            report.state,
            RestartReportState::Failed(RestartFailure::Cancelled)
        ) {
            let _ = compare_delete(&path, &report.attempt);
            continue;
        }
        let gate_at = now();
        if report.next_delivery_at.is_some_and(|next| gate_at < next)
            && !delivery_retry_expired_at(&report, gate_at)
        {
            continue;
        }
        let channel_id = serenity::ChannelId::new(report.channel_id);
        let settings_snapshot = shared.settings.read().await.clone();
        let is_dm = matches!(
            channel_id.to_channel(http.as_ref()).await,
            Ok(serenity::model::channel::Channel::Private(_))
        );
        if let Err(reason) = validate_bot_channel_routing(
            &settings_snapshot,
            provider,
            channel_id,
            report.channel_name.as_deref(),
            is_dm,
        ) {
            consume_report_for_routing_failure(&path, &report, reason);
            continue;
        }
        let text = match report.state {
            RestartReportState::Succeeded => {
                let queued = mailbox_snapshot(shared, channel_id)
                    .await
                    .intervention_queue
                    .len();
                if queued == 0 {
                    "✅ 재시작 완료. 이어서 진행합니다.".to_string()
                } else {
                    format!("✅ 재시작 완료. 대기 메시지 {queued}건이 있습니다.")
                }
            }
            RestartReportState::Failed(RestartFailure::RolledBack) => {
                "⚠️ 재시작 중 롤백이 발생했습니다.".to_string()
            }
            RestartReportState::Failed(RestartFailure::Unverified) => {
                "⚠️ 재시작 결과를 확인하지 못했습니다. 상태를 확인해 주세요.".to_string()
            }
            RestartReportState::Failed(RestartFailure::Cancelled) => continue,
            RestartReportState::Awaiting => continue,
        };
        match send_report(http, shared, &path, channel_id, &text, &report, &now).await {
            Some(Ok(())) => {
                if let Some(user_msg_id) = report.user_msg_id {
                    super::turn_view_reconciler::note_intake_turn_completed(
                        shared,
                        http,
                        channel_id,
                        serenity::MessageId::new(user_msg_id),
                        report.generation,
                        "restart_report_complete",
                    )
                    .await;
                }
                consume_after_send_acceptance(&path, &report.attempt, true);
            }
            Some(Err(ClassifiedOutboundPostError::Transient(_))) => {
                let _ = settle_transient_send(&path, &report, &now);
            }
            Some(Err(ClassifiedOutboundPostError::Permanent(_))) | None => {}
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::TestRuntimeRootGuard;
    use crate::services::discord::make_shared_data_for_tests;
    use crate::services::provider::ProviderKind;
    use axum::{
        Json, Router,
        extract::State,
        http::StatusCode,
        routing::{get, post},
    };
    use serde_json::{Value, json};
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering::Relaxed};
    use tempfile::tempdir;

    fn context() -> RestartReportContext {
        RestartReportContext {
            provider: ProviderKind::Claude,
            channel_id: 42,
            current_msg_id: Some(7),
            channel_name: None,
        }
    }
    #[rustfmt::skip]
    fn report(root: &Path, attempt: &RestartAttempt) -> RestartCompletionReport {
        load_restart_reports_in_root(root, &ProviderKind::Claude).into_iter().map(|(_, report)| report).find(|report| report.attempt == *attempt).unwrap()
    }
    fn proof(root: &Path, stem: &str, attempt: &RestartAttempt) {
        fs::write(
            root.join(format!("{stem}.{}", attempt.as_str())),
            format!("nonce={}\n", attempt.as_str()),
        )
        .unwrap();
    }

    #[rustfmt::skip]
    #[test]
    fn production_path_preserves_attempt_and_fresh_bridge_channel() {
        let root = tempdir().unwrap(); let ctx = context();
        let claim = announce_restart_in_root(root.path(), &ctx).unwrap();
        let execution = prepare_restart_handoff_in_root(root.path(), root.path(), &ctx, Some(&claim)).unwrap();
        let outcome = crate::cli::dcserver::run_quick_restart_with_production_effects_for_test(root.path(), "test", execution.as_str(), |nonce| {
            let attempt = RestartAttempt(nonce.into()); assert!(restart_attempt_report_path(root.path(), &ctx, &attempt).exists()); proof(root.path(), "restart_persisted", &attempt);
        });
        assert_ne!(claim, execution); assert!(outcome.is_persisted()); let successor = announce_restart_in_root(root.path(), &ctx).unwrap();
        assert_eq!(report(root.path(), &execution).predecessor, Some(claim)); assert_eq!(restart_terminal_state(root.path(), &execution), Some(RestartReportState::Succeeded)); assert_eq!(report(root.path(), &successor).attempt, successor);
        settle_restart_in_root(root.path(), &ctx, &successor, RestartReportState::Succeeded).unwrap();
        let old = RestartReportContext::from_bridge(ProviderKind::Claude, 42, Some(8), Some("adk-old".into())); let old_attempt = announce_restart_in_root(root.path(), &old).unwrap(); settle_restart_in_root(root.path(), &old, &old_attempt, RestartReportState::Succeeded).unwrap();
        let fresh = RestartReportContext::from_bridge(ProviderKind::Claude, 42, Some(9), Some("adk-fresh".into())); let fresh_attempt = announce_restart_in_root(root.path(), &fresh).unwrap(); assert_eq!(report(root.path(), &fresh_attempt).channel_name.as_deref(), Some("adk-fresh"));
    }

    #[rustfmt::skip]
    #[test]
    fn exact_fencing_nonce_and_acceptance_survive_a_b_c_overlap() {
        let root = tempdir().unwrap(); let ctx = context(); let path = restart_report_path(root.path(), &ctx.provider, ctx.channel_id);
        let initial = announce_restart_in_root(root.path(), &ctx).unwrap(); let mut wrong_generation = report(root.path(), &initial); wrong_generation.generation = wrong_generation.generation.wrapping_add(1); save_report(&path, &wrong_generation).unwrap();
        assert_eq!(restart_claim_for_context_in_root(root.path(), root.path(), &ctx), None); assert!(!path.exists());
        let proven = announce_restart_in_root(root.path(), &ctx).unwrap(); proof(root.path(), "restart_persisted", &proven); assert_eq!(restart_claim_for_context_in_root(root.path(), root.path(), &ctx), None); assert!(!path.exists());
        let attempt_a = announce_restart_in_root(root.path(), &ctx).unwrap(); let attempt_b = announce_restart_in_root(root.path(), &ctx).unwrap(); assert_eq!(compare_delete(&path, &attempt_a).unwrap(), SettleOutcome::Stale);
        let scanned_b = report(root.path(), &attempt_b); consume_after_send_acceptance(&path, &attempt_b, false); assert!(path.exists());
        let attempt_c = announce_restart_in_root(root.path(), &ctx).unwrap(); assert_eq!(current_report_delivery_nonce(&path, &scanned_b), None); consume_after_send_acceptance(&path, &attempt_b, true);
        let scanned_c = report(root.path(), &attempt_c); let nonce_c = current_report_delivery_nonce(&path, &scanned_c).unwrap(); assert_eq!(nonce_c, restart_delivery_nonce(&attempt_c)); assert_ne!(nonce_c, restart_delivery_nonce(&attempt_b)); assert!(nonce_c.is_ascii() && nonce_c.len() <= 25);
        let mut wrong_state = scanned_c.clone(); wrong_state.state = RestartReportState::Failed(RestartFailure::Unverified); assert_eq!(current_report_delivery_nonce(&path, &wrong_state), None);
        assert_eq!(restart_delivery_nonce(&RestartAttempt("00112233-4455-6677-8899-aabbccddeeff".into())), "adkrre7257951ac8d944a"); consume_after_send_acceptance(&path, &attempt_c, true); assert!(!path.exists());
        let cancelled = RestartAttempt::new(); proof(root.path(), "restart_cancelled", &cancelled); assert_eq!(restart_terminal_state(root.path(), &cancelled), Some(RestartReportState::Failed(RestartFailure::Cancelled)));
    }

    #[rustfmt::skip]
    #[test]
    fn pending_awaiting_and_corrupt_reports_are_conservative() {
        let root = tempdir().unwrap(); let ctx = context(); let path = restart_report_path(root.path(), &ctx.provider, ctx.channel_id); fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, r#"{"version":1,"provider":"claude","channel_id":42,"status":"pending","completed_at":"2026-08-01 00:00:00"}"#).unwrap(); let mut migrated = load_report(&path).unwrap().unwrap(); assert!(matches!(migrated.state, RestartReportState::Awaiting));
        let now = chrono::NaiveDateTime::parse_from_str("2026-08-01 00:06:00", "%Y-%m-%d %H:%M:%S").unwrap(); assert!(settle_awaiting_for_flush(&path, &mut migrated, Some(root.path()), now)); assert!(matches!(report(root.path(), &migrated.attempt).state, RestartReportState::Failed(RestartFailure::Unverified)));
        fs::write(&path, "{").unwrap(); assert!(load_restart_reports_in_root(root.path(), &ctx.provider).is_empty()); assert!(path.with_extension("json.invalid").exists());
        let fresh = announce_restart_in_root(root.path(), &ctx).unwrap(); consume_report_for_routing_failure(&path, &report(root.path(), &fresh), BotChannelRoutingGuardFailure::ChannelNotAllowed); assert_eq!(report(root.path(), &fresh).attempt, fresh); settle_restart_in_root(root.path(), &ctx, &fresh, RestartReportState::Succeeded).unwrap(); consume_report_for_routing_failure(&path, &report(root.path(), &fresh), BotChannelRoutingGuardFailure::ProviderMismatch); assert!(!path.exists());
    }

    #[derive(Default)]
    struct FlushMock {
        second: AtomicI64,
        post_finishes_at: AtomicI64,
        gets: AtomicUsize,
        posts: Mutex<Vec<Value>>,
    }

    async fn mock_discord(channel_name: &'static str) -> (Arc<serenity::Http>, Arc<FlushMock>) {
        let mock = Arc::<FlushMock>::default();
        let app = Router::new()
            .route(
                "/api/v10/channels/42",
                get(move |State(mock): State<Arc<FlushMock>>| async move {
                    mock.gets.fetch_add(1, Relaxed);
                    if mock.second.load(Relaxed) == 1802 {
                        mock.second.store(1804, Relaxed);
                    }
                    Json(json!({"id": "42", "type": 0, "guild_id": "1", "name": channel_name}))
                }),
            )
            .route(
                "/api/v10/channels/42/messages",
                post(
                    |State(mock): State<Arc<FlushMock>>, Json(body): Json<Value>| async move {
                        mock.posts.lock().unwrap().push(body);
                        mock.second
                            .store(mock.post_finishes_at.load(Relaxed), Relaxed);
                        (
                            StatusCode::SERVICE_UNAVAILABLE,
                            Json(json!({"code": 0, "message": "fixture unavailable"})),
                        )
                    },
                ),
            )
            .with_state(mock.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let http = serenity::HttpBuilder::new("restart-report-fixture")
            .proxy(format!("http://{}", listener.local_addr().unwrap()))
            .ratelimiter_disabled(true)
            .build();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (Arc::new(http), mock)
    }

    fn seed_terminal_report(root: &Path, channel_name: &str) -> (PathBuf, RestartAttempt) {
        let reports = root.join("runtime").join("discord_restart_reports");
        let path = restart_report_path(&reports, &ProviderKind::Claude, 42);
        let attempt = RestartAttempt::new();
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(
            &path,
            json!({
                "version": 2, "provider": "claude", "channel_id": 42, "attempt": attempt,
                "state": {"state": "succeeded"}, "created_at": "2026-08-01 00:00:00",
                "channel_name": channel_name,
            })
            .to_string(),
        )
        .unwrap();
        (path, attempt)
    }

    #[tokio::test]
    async fn flush_backs_off_transient_failures_from_failure_time_and_stops_at_cap() {
        let root = TestRuntimeRootGuard::with_isolated_config();
        let (path, attempt) = seed_terminal_report(root.path(), "adk-cc");
        let (http, mock) = mock_discord("adk-cc").await;
        let mut shared = make_shared_data_for_tests();
        let epoch = chrono::NaiveDateTime::parse_from_str("2026-08-01 00:00:00", "%F %T").unwrap();
        let nonce = restart_delivery_nonce(&attempt);

        for (tick, post_finishes_at, gets, posts) in [
            (0, 3, 1, 1),
            (4, 4, 1, 1),
            (5, 8, 2, 2),
            (10, 10, 2, 2),
            (12, 15, 3, 3),
            (1802, 1804, 4, 3),
        ] {
            if matches!(tick, 10 | 1802) {
                shared = make_shared_data_for_tests();
            }
            mock.second.store(tick, Relaxed);
            mock.post_finishes_at.store(post_finishes_at, Relaxed);
            flush_restart_reports_with_clock(&http, &shared, &ProviderKind::Claude, || {
                epoch + chrono::Duration::seconds(mock.second.load(Relaxed))
            })
            .await;
            let requests = mock.posts.lock().unwrap();
            assert_eq!(requests.len(), posts, "POST count at c={tick}");
            assert_eq!(mock.gets.load(Relaxed), gets, "GET count at c={tick}");
            assert_eq!(path.exists(), tick < 1802, "file at c={tick}");
            for request in requests.iter() {
                assert_eq!(request["nonce"], nonce);
                assert_eq!(request["enforce_nonce"], true);
            }
        }
    }

    #[test]
    fn flush_warns_once_when_provider_routing_drops_report() {
        let root = TestRuntimeRootGuard::with_isolated_config();
        let (path, _) = seed_terminal_report(root.path(), "adk-cdx");
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let logs = crate::logging::tests::capture_logs_with_default_filter(|| {
            runtime.block_on(async {
                let (http, mock) = mock_discord("adk-cdx").await;
                let shared = make_shared_data_for_tests();
                for _ in 0..2 {
                    flush_restart_reports(&http, &shared, &ProviderKind::Claude).await;
                    assert!(!path.exists());
                }
                assert_eq!(mock.gets.load(Relaxed), 1);
                assert!(mock.posts.lock().unwrap().is_empty());
            });
        });
        let warnings = logs
            .lines()
            .filter(|line| {
                line.contains("WARN") && line.contains("restart report provider mismatch")
            })
            .count();
        assert_eq!(warnings, 1, "{logs}");
    }
}
