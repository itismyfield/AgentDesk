use super::SharedData;
use super::outbound::delivery_record::DeliveryRecordLock;
pub(crate) use super::outbound::restart_report_types::{
    RestartAttempt, RestartCompletionReport, RestartFailure, RestartReportContext,
    RestartReportState,
};
use super::runtime_store::{atomic_write, discord_restart_reports_root, fsync_parent_dir};
use crate::cli::restart_terminal_proof::{RestartTerminalProof, terminal_proof};
use crate::services::provider::ProviderKind;
use chrono::NaiveDateTime;
use poise::serenity_prelude as serenity;
use serde::Deserialize;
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
mod request;
use crate::services::provider::restart_report_env::{
    RESTART_REPORT_CHANNEL_ENV, RESTART_REPORT_PROVIDER_ENV,
};
pub(super) use request::prepare_handoff;
pub(crate) use request::requesting_turn_nonce;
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
#[cfg(test)]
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
        let report = RestartCompletionReport { version: RESTART_REPORT_VERSION, provider: old.provider, channel_id: old.channel_id, attempt: RestartAttempt::new(), predecessor: None, state, created_at: old.completed_at, current_msg_id: old.current_msg_id, channel_name: old.channel_name, user_msg_id: old.user_msg_id, turn_id: None, generation: old.generation, doctor_summary: old.doctor_summary };
        save_report(path, &report)?; return Ok(Some(report));
    }
    let quarantine = path.with_extension("json.invalid"); let _ = fs::remove_file(&quarantine);
    if fs::rename(path, &quarantine).is_ok() { tracing::warn!("quarantined corrupt or unsupported restart report {}", path.display()); }
    Ok(None)
}
#[cfg(test)]
pub(crate) fn announce_restart(
    context: &RestartReportContext,
) -> Result<RestartAttempt, RestartReportError> {
    announce_restart_in_root(
        &restart_reports_root().ok_or_else(|| "restart report unavailable".to_string())?,
        context,
    )
}
#[cfg(test)]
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
        None,
    )
}
#[cfg(test)]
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
    write_restart_report(&path, context, prior.as_ref(), &attempt, None, None)
}
fn write_restart_report(
    path: &Path,
    context: &RestartReportContext,
    prior: Option<&RestartCompletionReport>,
    attempt: &RestartAttempt,
    predecessor: Option<RestartAttempt>,
    turn: Option<&super::inflight::InflightTurnState>,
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
            .or_else(|| turn.map(|row| row.current_msg_id).filter(|id| *id != 0))
            .or_else(|| prior.and_then(|report| report.current_msg_id)),
        channel_name: context
            .channel_name
            .clone()
            .or_else(|| turn.and_then(|row| row.channel_name.clone()))
            .or_else(|| prior.and_then(|report| report.channel_name.clone())),
        user_msg_id: prior.and_then(|report| report.user_msg_id),
        turn_id: turn.map(super::inflight::InflightTurnState::effective_finalizer_turn_id),
        generation: super::runtime_store::process_generation(),
        doctor_summary: Some(crate::cli::doctor::startup::latest_startup_doctor_health_json(true)),
    };
    save_report(path, &report)?;
    Ok(attempt.clone())
}
#[cfg(test)]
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
fn bound_path(provider: &ProviderKind, channel: u64, attempt: &str) -> Option<PathBuf> {
    let dir = restart_provider_dir(&restart_reports_root()?, provider);
    crate::cli::restart_terminal_proof::request_artifact_path(&dir, &channel.to_string(), attempt)
        .map(|path| path.with_added_extension("json"))
}

pub(super) fn load_for_restore(
    provider: &ProviderKind,
    row: &super::inflight::InflightTurnState,
) -> super::shared_state::RestartRestore {
    super::shared_state::RestartRestore {
        committed: request::committed(provider, row).is_some(),
        report: report_for_row(provider, row),
    }
}

fn report_for_row(
    provider: &ProviderKind,
    row: &super::inflight::InflightTurnState,
) -> Option<RestartCompletionReport> {
    let Some(attempt) = row.restart_attempt.as_deref() else {
        return load_restart_report(provider, row.channel_id);
    };
    let path = bound_path(provider, row.channel_id, attempt)?;
    let _lock = lock_restart_report_path(&path).ok()?;
    load_report(&path).ok().flatten().filter(|report| {
        report.attempt.as_str() == attempt
            && report.channel_id == row.channel_id
            && report.provider_kind().as_ref() == Some(provider)
            && report.turn_id == Some(row.effective_finalizer_turn_id())
            && Some(report.generation) == row.restart_generation
    })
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
pub(crate) fn clear_loaded_restart_report(report: Option<&RestartCompletionReport>) {
    let Some(report) = report else { return };
    let Some(provider) = report.provider_kind() else {
        return;
    };
    let path = if report.turn_id.is_some() {
        bound_path(&provider, report.channel_id, report.attempt.as_str())
    } else {
        restart_reports_root().map(|root| restart_report_path(&root, &provider, report.channel_id))
    };
    if let Some(path) = path {
        let _ = compare_delete(&path, &report.attempt);
    }
}
pub(in crate::services::discord) fn clear_restart_report_for_orphan(
    provider: &ProviderKind,
    channel_id: u64,
) {
    let restart_report = load_restart_report(provider, channel_id);
    clear_loaded_restart_report(restart_report.as_ref());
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
fn awaiting_report_expired_at(report: &RestartCompletionReport, now: NaiveDateTime) -> bool {
    chrono::NaiveDateTime::parse_from_str(&report.created_at, "%Y-%m-%d %H:%M:%S").map(|created_at| now.signed_duration_since(created_at) >= AWAITING_REPORT_MAX_AGE).unwrap_or(true)
}
#[rustfmt::skip]
fn settle_awaiting_for_flush(path: &Path, report: &mut RestartCompletionReport, runtime_root: Option<&Path>, now: NaiveDateTime) -> bool {
    if !matches!(report.state, RestartReportState::Awaiting) { return true; }
    let terminal = runtime_root.and_then(|root| restart_terminal_state(root, &report.attempt)).or_else(|| awaiting_report_expired_at(report, now).then_some(RestartReportState::Failed(RestartFailure::Unverified)));
    let Some(terminal) = terminal else { return false; };
    if !matches!(settle_restart_path(path, &report.attempt, terminal.clone()), Ok(SettleOutcome::Settled)) { return false; }
    report.state = terminal; true
}
pub(super) async fn flush_restart_reports(
    http: &Arc<serenity::Http>,
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
) {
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
        if !settle_awaiting_for_flush(
            &path,
            &mut report,
            runtime_root.as_deref(),
            chrono::Local::now().naive_local(),
        ) {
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
        let intake = report
            .user_msg_id
            .filter(|id| *id != 0 && report.channel_id != 0)
            .filter(|_| {
                !matches!(
                    report.state,
                    RestartReportState::Failed(RestartFailure::Cancelled)
                )
            })
            .map(|id| {
                (
                    serenity::ChannelId::new(report.channel_id),
                    serenity::MessageId::new(id),
                )
            });
        let mut completion = None;
        if let Some((channel, message)) = intake {
            let is_dm = matches!(
                channel.to_channel(http.as_ref()).await,
                Ok(serenity::model::channel::Channel::Private(_))
            );
            let settings = shared.settings.read().await;
            match super::settings::validate_bot_channel_routing(
                &settings,
                provider,
                channel,
                report.channel_name.as_deref(),
                is_dm,
            ) {
                Ok(()) => completion = Some((channel, message)),
                Err(reason) if reason.is_expected_cross_bot_skip() => continue,
                Err(reason) => tracing::warn!(
                    provider = %provider.as_str(), channel_id = report.channel_id, %reason,
                    "restart report is not routed to this bot"
                ),
            }
        }
        match compare_delete(&path, &report.attempt) {
            Ok(SettleOutcome::Settled) => {}
            Ok(_) => continue,
            Err(error) => {
                tracing::warn!(provider = %provider.as_str(), channel_id = report.channel_id,
                    attempt = %report.attempt.as_str(), %error, "restart report cleanup failed");
                continue;
            }
        }
        tracing::info!(provider = %provider.as_str(), channel_id = report.channel_id,
            attempt = %report.attempt.as_str(), state = ?report.state, "restart report settled");
        if let Some((channel, message)) = completion {
            super::turn_view_reconciler::note_intake_turn_completed(
                shared,
                http,
                channel,
                message,
                report.generation,
                "restart_report_complete",
            )
            .await;
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::provider::ProviderKind;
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
        settle_restart_in_root(root.path(), &ctx, &attempt_b, RestartReportState::Succeeded).unwrap();
        let attempt_c = announce_restart_in_root(root.path(), &ctx).unwrap();
        assert_eq!(compare_delete(&path, &attempt_b).unwrap(), SettleOutcome::Stale);
        assert_eq!(report(root.path(), &attempt_c).state, RestartReportState::Awaiting);
        settle_restart_in_root(root.path(), &ctx, &attempt_c, RestartReportState::Succeeded).unwrap();
        assert_eq!(compare_delete(&path, &attempt_c).unwrap(), SettleOutcome::Settled); assert!(!path.exists());
        let cancelled = RestartAttempt::new(); proof(root.path(), "restart_cancelled", &cancelled); assert_eq!(restart_terminal_state(root.path(), &cancelled), Some(RestartReportState::Failed(RestartFailure::Cancelled)));
    }

    #[rustfmt::skip]
    #[test]
    fn pending_awaiting_and_corrupt_reports_are_conservative() {
        let root = tempdir().unwrap(); let ctx = context(); let path = restart_report_path(root.path(), &ctx.provider, ctx.channel_id); fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, r#"{"version":1,"provider":"claude","channel_id":42,"status":"pending","completed_at":"2026-08-01 00:00:00"}"#).unwrap(); let mut migrated = load_report(&path).unwrap().unwrap(); assert!(matches!(migrated.state, RestartReportState::Awaiting));
        let now = chrono::NaiveDateTime::parse_from_str("2026-08-01 00:06:00", "%Y-%m-%d %H:%M:%S").unwrap(); assert!(settle_awaiting_for_flush(&path, &mut migrated, Some(root.path()), now)); assert!(matches!(report(root.path(), &migrated.attempt).state, RestartReportState::Failed(RestartFailure::Unverified)));
        fs::write(&path, "{").unwrap(); assert!(load_restart_reports_in_root(root.path(), &ctx.provider).is_empty()); assert!(path.with_extension("json.invalid").exists());
    }
}
