use super::*;

#[test]
fn startup_health_strips_raw_checker_evidence_without_changing_the_doctor_artifact() {
    let raw = "private checker output".repeat(200);
    let report = json!({"checks": [{
        "id": "hosted_user_default", "status": "warn", "detail": "bounded health excerpt",
        "evidence": {"endpoints": {"user": {"policy": {"checker": "bounded health excerpt"}}},
            "checker_evidence": {"user": {"stderr": raw}}}
    }, {"id": "other_check", "status": "fail", "evidence": {"raw": "unrelated"}}]});
    let before = report.clone();
    let (health, _) = startup_doctor_summary_json(
        &std::path::PathBuf::from("/fixture/doctor.json"),
        &report,
        true,
        None,
    );
    assert!(
        !health["warned_checks"][0]["evidence"]
            .as_object()
            .unwrap()
            .contains_key("checker_evidence"),
        "startup_health_never_reexports_raw_checker_evidence_contract"
    );
    assert!(!health.to_string().contains("private checker output"));
    assert_eq!(
        health["warned_checks"][0]["detail"],
        "bounded health excerpt"
    );
    assert_eq!(health["failed_checks"][0]["evidence"]["raw"], "unrelated");
    assert_eq!(
        report, before,
        "doctor_artifact_keeps_raw_checker_evidence_contract"
    );
}
