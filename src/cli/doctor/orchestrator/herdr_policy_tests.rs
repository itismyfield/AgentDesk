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
    let report =
        report_assembly::build_report(&options, &build_core_checks(&cfg, &snapshot, None), &[]);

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

#[test]
fn doctor_config_file_reports_malformed_and_valid_candidates_without_server() {
    use crate::config::snapshot_reader_support::{Fixture, isolated};

    isolated(|| {
        let fixture = Fixture::new();
        std::fs::create_dir_all(fixture.path.parent().unwrap()).unwrap();
        for (contents, expected, channel_type) in [
            (
                "agents:\n  - id: fixture\n    name: Fixture\n    channels: 314159265\n",
                "agents[0].channels",
                Some("invalid type: integer"),
            ),
            ("agents: [\n", "Failed to parse config", None),
            (
                "agents:\n  - id: fixture\n    name: Fixture\n    channels: fixture-hidden-value\n",
                "agents[0].channels",
                Some("invalid type: string"),
            ),
        ] {
            std::fs::write(&fixture.path, contents).unwrap();
            let check = check_config_file();
            assert_eq!(check.status, CheckStatus::Fail);
            assert!(check.detail.contains(expected), "{}", check.detail);
            assert!(check.detail.contains("line"), "{}", check.detail);
            assert!(check.detail.contains("agentdesk.yaml"), "{}", check.detail);
            if let Some(actual) = channel_type {
                assert!(check.detail.contains(actual), "{}", check.detail);
                assert!(check.detail.contains("expected a map"), "{}", check.detail);
                assert!(
                    check.detail.contains("line 4 column 15"),
                    "{}",
                    check.detail
                );
            }
            assert!(doctor_profile_includes_check(DoctorProfile::Quick, &check));
            let options = DoctorOptions {
                fix: false,
                json: true,
                allow_restart: false,
                allow_remote: false,
                profile: Some(DoctorProfile::Quick),
                run_context: RunContext::ManualCli,
                artifact_path: None,
            };
            let other = Check::ok(
                "server",
                CheckGroup::Core,
                "Server",
                "independent diagnostic",
            );
            let report = report_assembly::build_report(&options, &[check, other], &[]);
            assert!(!report.ok);
            assert_eq!(report.summary.failed, 1);
            assert_eq!(report.summary.total, 2);
            let output = serde_json::to_string(&report).unwrap();
            assert!(!output.contains("314159265"));
            assert!(!output.contains("fixture-hidden-value"));
        }

        std::fs::remove_file(&fixture.path).unwrap();
        let missing = check_config_file();
        assert_eq!(missing.status, CheckStatus::Fail);
        assert!(missing.detail.contains("Failed to read config"));
        assert!(missing.detail.contains("agentdesk.yaml"));

        fixture.write("database: {enabled: false}");
        let check = check_config_file();
        assert_eq!(check.status, CheckStatus::Pass, "{}", check.detail);
        assert_eq!(check.evidence.as_ref().unwrap()["warnings_count"], 0);
        assert!(doctor_profile_includes_check(DoctorProfile::Quick, &check));

        fixture.write("database: {enabled: false}\nagents:\n  - id: fixture\n    name: Fixture\n    channels:\n      claude: {id: '42', runtime: tui}\n");
        let check = check_config_file();
        assert_eq!(check.status, CheckStatus::Fail);
        assert!(
            check.detail.contains("default_endpoint"),
            "{}",
            check.detail
        );
        fixture.install("database: {enabled: false}", "database: {enabled: false}");
        std::fs::write(&fixture.path, "agents: [\n").unwrap();
        assert!(crate::config::snapshot().is_some());
        assert_eq!(check_config_file().status, CheckStatus::Fail);
    });
}
