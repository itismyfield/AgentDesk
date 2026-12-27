#[test]
fn old_format_and_existing_entry_are_unchanged() {
    use super::super::*;
    let root = tempfile::tempdir().unwrap();
    let ctx = RestartReportContext::from_bridge(ProviderKind::Claude, 42, None, None);
    let path = restart_report_path(root.path(), &ctx.provider, ctx.channel_id);
    let attempt = announce_restart_in_root(root.path(), &ctx).unwrap();
    let original = std::fs::read(&path).unwrap();
    prepare_restart_handoff_in_root(root.path(), root.path(), &ctx, Some(&attempt)).unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), original);
    let wire: serde_json::Value = serde_json::from_slice(&original).unwrap();
    assert_eq!(wire["version"], 2);
    assert!(wire.get("association").is_none());
    assert_eq!(wire["attempt"], attempt.as_str());
    let legacy = br#"{"version":1,"provider":"claude","channel_id":42,"status":"pending","completed_at":"2026-08-01 00:00:00"}"#;
    let _: LegacyRestartReport = serde_json::from_slice(legacy).unwrap();
}
