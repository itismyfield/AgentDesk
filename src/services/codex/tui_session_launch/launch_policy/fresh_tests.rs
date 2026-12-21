use super::*;
use crate::services::session_host;

#[test]
fn herdr_fresh_argv_rejects_resume_without_rejecting_option_values() {
    let args = |parts: &[&str]| {
        parts
            .iter()
            .map(|part| (*part).to_owned())
            .collect::<Vec<_>>()
    };
    for (mode, resume, argv) in [
        ("resume", None, args(&[])),
        ("fresh", Some("saved-session"), args(&[])),
        ("fresh", None, args(&["resume", "saved-session"])),
        (
            "fresh",
            None,
            args(&["--no-daemon", "-m", "gpt", "resume", "saved-session"]),
        ),
    ] {
        assert!(
            validate_herdr_fresh_argv(mode, resume, &argv).is_err(),
            "fresh_argv_no_resume_contract: {mode:?} {resume:?} {argv:?}"
        );
    }
    for argv in [
        args(&[]),
        args(&[
            "--no-daemon",
            "-m",
            "resume",
            "-C",
            "resume",
            "--add-dir",
            "resume",
            "--enable",
            "resume",
        ]),
    ] {
        assert_eq!(
            validate_herdr_fresh_argv("fresh", None, &argv),
            Ok(()),
            "fresh_argv_values_not_commands_contract"
        );
    }
    assert!(
        validate_herdr_fresh_argv(
            "fresh",
            None,
            &args(&["--unknown", "value", "resume", "saved-session"])
        )
        .is_err(),
        "fresh_unknown_option_cannot_hide_resume_contract"
    );
    let options = CodexLaunchOptions {
        model: Some("resume".into()),
        cwd: Some("resume".into()),
        ..Default::default()
    };
    assert_eq!(
        validate_herdr_fresh_argv("fresh", None, &codex_tui_option_args(&options)),
        Ok(())
    );
}

#[test]
fn codex_herdr_prepare_rejects_resume_before_launch_effects() {
    let root = tempfile::tempdir().unwrap();
    let _root = crate::config::set_agentdesk_root_for_test(root.path());
    let mut prepared =
        PreparedIncarnation::prepare_at("codex", "fresh-argv", Some(1), None, false, None).unwrap();
    let launchable = CodexHerdrLaunchable {
        codex_bin: "/must-not-execute".into(),
        resolution: crate::services::platform::BinaryResolution {
            resolved_path: Some("/must-not-execute".into()),
            requested_binary: "codex".into(),
            canonical_path: None,
            source: None,
            attempts: vec![],
            failure_kind: None,
            exec_path: None,
        },
        policy: "verified",
    };
    let overlay = crate::services::provider_auth_profile::ProviderAuthOverlay::default_for(
        ProviderKind::Codex,
    );
    for (mode, resume) in [("resume", None), ("fresh", Some("saved-session"))] {
        prepared.context.launch_mode = mode.into();
        let options = CodexLaunchOptions {
            resume_session_id: resume.map(str::to_owned),
            ..Default::default()
        };
        let result =
            prepare_codex_herdr_launch(&prepared, &launchable, &options, &overlay, root.path());
        assert!(
            matches!(result, Err(error) if error.contains("fresh mode")),
            "actual_codex_prepare_refuses_resume_contract"
        );
        let script = session_host::session_temp_path("fresh-argv", "sh");
        assert!(
            !std::path::Path::new(&script).exists(),
            "resume refusal precedes script publication"
        );
    }
}

#[test]
fn native_herdr_launch_does_not_promote_the_retired_tmux_canary_or_reparse_its_snapshot() {
    use crate::config::TestEnvVarGuard as Guard;
    use crate::services::codex_tui::canary::{CANARY_CHANNEL, CANARY_TMUX};
    use crate::services::codex_tui::session::source_observation::{
        CodexSourceMode, SOURCE_MODE_TEST,
    };
    use crate::services::tui_prompt_dedupe::binding_context::{self, PreparedIncarnation};
    use std::os::unix::fs::PermissionsExt;

    struct Restore(Option<CodexSourceMode>);
    impl Drop for Restore {
        fn drop(&mut self) {
            SOURCE_MODE_TEST.set(self.0);
        }
    }

    let _mode = Restore(SOURCE_MODE_TEST.get());
    let _env_lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
    let (root, _env) = binding_context::tests::fixture_after_shared_test_env_lock();
    let _endpoint_lock = crate::services::claude_tui::hook_server::ENDPOINT_TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let _endpoint = crate::services::claude_tui::hook_server::publish_hook_endpoint(
        "http://127.0.0.1:9".into(),
    );
    let stub = root.path().join("test-provider");
    std::fs::write(&stub, "#!/bin/sh\ncase \"$1\" in\n--version) echo 'codex-cli 0.157.1';;\nresume) echo '--no-daemon --dangerously-bypass-hook-trust';;\n*) exit 88;;\nesac\n").unwrap();
    std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o700)).unwrap();
    let _binary = Guard::set_path_after_shared_test_env_lock("AGENTDESK_CODEX_PATH", &stub);
    let _hooks = Guard::set_value_after_shared_test_env_lock(
        "AGENTDESK_CODEX_DIRECT_TUI_HOOKS",
        std::ffi::OsStr::new("1"),
    );
    let overlay = crate::services::provider_auth_profile::ProviderAuthOverlay::default_for(
        ProviderKind::Codex,
    );
    let options = CodexLaunchOptions::new("").with_cwd(root.path().to_str());
    for (mode, expected) in [
        (CodexSourceMode::Verified, "legacy"),
        (CodexSourceMode::Shadow, "shadow"),
    ] {
        for (logical, channel) in [
            (CANARY_TMUX, CANARY_CHANNEL),
            ("ordinary-herdr-native", CANARY_CHANNEL + 1),
        ] {
            SOURCE_MODE_TEST.set(Some(mode));
            let admitted = codex_herdr_launch_admissible().unwrap();
            assert_eq!(admitted.policy, expected);
            let prepared = PreparedIncarnation::prepare_at(
                "codex",
                logical,
                Some(channel),
                None,
                false,
                Some(root.path().join("sessions")),
            )
            .unwrap();
            let before = std::fs::read(&prepared.path).unwrap();
            SOURCE_MODE_TEST.set(Some(CodexSourceMode::Invalid));
            assert!(matches!(
                codex_herdr_launch_admissible(),
                Err(CodexHerdrLaunchRefused::SourceModeInvalid(
                    "SourceModeInvalid"
                ))
            ));
            prepare_codex_herdr_launch(&prepared, &admitted, &options, &overlay, root.path())
                .unwrap();
            let script = std::fs::read_to_string(session_temp_path(logical, "sh")).unwrap();
            assert!(script.contains(&format!(
                "export AGENTDESK_CODEX_DIRECT_TUI_SOURCE_MODE={}\n",
                shell_escape(expected)
            )));
            assert_eq!(std::fs::read(&prepared.path).unwrap(), before);
            assert_eq!(
                binding_context::execution_context("codex", &prepared.context.execution_nonce)
                    .unwrap(),
                prepared.context,
            );
        }
    }
}
