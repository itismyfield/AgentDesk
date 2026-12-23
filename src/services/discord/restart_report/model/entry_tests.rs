use super::*;
use crate::services::provider::ProviderKind;

#[test]
fn old_format_and_existing_entry_are_unchanged() {
    use super::super::*;
    let root = tempfile::tempdir().unwrap();
    let decisions_before = decision_count();
    let ctx = RestartReportContext::from_bridge(ProviderKind::Claude, 42, None, None);
    let path = restart_report_path(root.path(), &ctx.provider, ctx.channel_id);
    let attempt = announce_restart_in_root(root.path(), &ctx).unwrap();
    let report = load_report(&path).unwrap().unwrap();
    let handoff =
        prepare_restart_handoff_in_root(root.path(), root.path(), &ctx, Some(&attempt)).unwrap();
    let handoff_path = restart_attempt_report_path(root.path(), &ctx, &handoff);
    let handoff_before = std::fs::read(&handoff_path).unwrap();
    assert_eq!(decision_count(), decisions_before);
    let original = std::fs::read(&path).unwrap();
    let pin: ReportPin<[u64; 8]> = ReportPin {
        provider: report.provider,
        channel_id: report.channel_id,
        attempt: report.attempt,
        association: Association::LegacyUnassociated,
        state: report.state,
    };
    assert_eq!(decide(&pin, &pin, Evidence::Unverified), Decision::Preserve);
    assert_eq!(decision_count(), decisions_before + 1);
    assert_eq!(std::fs::read(&path).unwrap(), original);
    assert_eq!(std::fs::read(&handoff_path).unwrap(), handoff_before);
    let wire: serde_json::Value = serde_json::from_slice(&original).unwrap();
    assert_eq!(wire["version"], 2);
    assert!(wire.get("association").is_none());
    assert_eq!(wire["attempt"], attempt.as_str());
    let legacy = br#"{"version":1,"provider":"claude","channel_id":42,"status":"pending","completed_at":"2026-08-01 00:00:00"}"#;
    let legacy_path = root.path().join("old.json");
    std::fs::write(&legacy_path, legacy).unwrap();
    let _: LegacyRestartReport = serde_json::from_slice(legacy).unwrap();
    assert_eq!(std::fs::read(legacy_path).unwrap(), legacy);
}
