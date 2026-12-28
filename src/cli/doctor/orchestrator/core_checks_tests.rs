use super::*;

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
        if cfg!(windows) {
            assert_eq!(check.status, CheckStatus::Pass, "{}", check.detail);
        } else {
            assert_eq!(check.status, CheckStatus::Fail);
            assert!(
                check.detail.contains("default_endpoint"),
                "{}",
                check.detail
            );
        }
        fixture.install("database: {enabled: false}", "database: {enabled: false}");
        std::fs::write(&fixture.path, "agents: [\n").unwrap();
        assert!(crate::config::snapshot().is_some());
        assert_eq!(check_config_file().status, CheckStatus::Fail);
    });
}
