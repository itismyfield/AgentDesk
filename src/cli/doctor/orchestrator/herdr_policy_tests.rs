use super::*;

#[test]
fn doctor_core_report_includes_service_manager_check() {
    let data_dir = tempfile::tempdir().unwrap();
    let mut cfg = config::Config::default();
    cfg.data.dir = data_dir.path().into();
    cfg.database.enabled = false;
    let snapshot = HealthSnapshot {
        base: "http://fixture.invalid".into(),
        body: Some(json!({})),
        error: None,
    };
    let options = DoctorOptions {
        fix: false,
        json: true,
        allow_restart: false,
        allow_remote: false,
        profile: None,
        run_context: RunContext::ManualCli,
        artifact_path: None,
    };
    let report = report_assembly::build_report(&options, &build_core_checks(&cfg, &snapshot), &[]);

    let ids = &report.sections["core"].check_ids;
    assert!(ids.contains(&"service_manager"));
    assert!(ids.contains(&"postgres_connection"));
    assert!(!ids.contains(&"tmux"));
    for retired in ["db_integrity", "stale_db_files", "github_repo_registry"] {
        assert!(!ids.contains(&retired), "{retired}");
    }
}

#[test]
fn doctor_separates_fresh_ready_from_startup_restart_and_does_not_fix_servers() {
    let mut cfg = config::Config::default();
    let snapshot = |body| HealthSnapshot {
        base: "http://fixture.invalid".into(),
        body: Some(body),
        error: None,
    };
    assert!(
        user_default_check(&cfg, &snapshot(json!({}))).is_none(),
        "legacy_doctor_has_no_user_server_check_contract"
    );
    cfg.session_hosts.herdr.endpoints.insert(
        "user".into(),
        crate::config::session_hosts::EndpointConfig {
            mode: crate::config::session_hosts::EndpointMode::UserDefault,
            execution_node: "worker".into(),
            socket_path: "/no-server/herdr.sock".into(),
            herdr_home: Default::default(),
            herdr_session: "default".into(),
        },
    );
    let check = user_default_check(
        &cfg,
        &snapshot(json!({"herdr": {"endpoints": {"user": {"policy": {
            "next_restart_ready": true, "startup_proof": "awaiting_server_restart"
        }}}}})),
    )
    .unwrap();
    assert_eq!(
        check.status,
        CheckStatus::Pass,
        "doctor_fresh_ready_does_not_require_historical_startup_contract"
    );
    assert_eq!(check.fix_safety, FixSafety::NotFixable);
    let refused = user_default_check(
        &cfg,
        &snapshot(json!({"herdr": {"migration_refused": true}})),
    )
    .unwrap();
    assert_eq!(
        refused.status,
        CheckStatus::Warn,
        "doctor_refusal_never_promoted_ready_contract"
    );
    assert!(refused.guidance.unwrap().contains("execution node"));
}

#[test]
fn doctor_keeps_checker_raw_only_in_evidence_and_health_excerpt_only_in_detail() {
    let mut cfg = config::Config::default();
    cfg.session_hosts.herdr.endpoints.insert(
        "user".into(),
        crate::config::session_hosts::EndpointConfig {
            mode: crate::config::session_hosts::EndpointMode::UserDefault,
            execution_node: "fixture".into(),
            socket_path: "/no-server/doctor-raw.sock".into(),
            herdr_home: Default::default(),
            herdr_session: "default".into(),
        },
    );
    let raw = "private raw stream".repeat(200);
    let check = user_default_check(
        &cfg,
        &HealthSnapshot {
            base: "http://fixture.invalid".into(),
            error: None,
            body: Some(json!({"herdr": {"endpoints": {"user": {"policy": {
            "next_restart_ready": false, "checker": "last error: bounded"
        }}}}, "herdr_checker": {"user": {"stderr": raw}}})),
        },
    )
    .unwrap();
    assert!(
        !check.detail.contains("private raw stream"),
        "doctor_detail_never_contains_raw_checker_evidence_contract"
    );
    assert!(check.detail.contains("last error: bounded"));
    assert_eq!(
        check.evidence.unwrap()["checker_evidence"]["user"]["stderr"],
        raw,
        "doctor_evidence_preserves_raw_checker_stream_contract"
    );
}
