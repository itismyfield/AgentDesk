use super::*;
use crate::services::provider::ProviderKind;
use std::{fs, path::Path};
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
