use crate::config::test_instance::login_test_support::{
    bind_claude_login, claude_login_fixture, claude_profile, review_fixture,
};
use crate::config::test_instance::*;
use crate::config::test_instance::{
    MARKER_FOR_TEST as MARKER, load_instance_declaration_for_test as load_instance_declaration,
    read_json_for_test as read_json,
};
use std::path::{Path, PathBuf};
use std::process::Command;

#[test]
fn instance_startup_rejects_home_api_label_memento_and_old_declarations() {
    if std::env::var_os("I2B_STARTUP_CHILD").is_some() {
        initialize().unwrap();
        return;
    }
    let (_temp, root) = tests::fixture();
    let name = "krx_config_unix_tests::environment_tests::instance_startup_rejects_home_api_label_memento_and_old_declarations";
    let run = |changes: &[(&str, &str)]| {
        let mut child = tests::command(&root);
        child
            .args(["--exact", name, "--nocapture"])
            .env("I2B_STARTUP_CHILD", "1");
        for (key, value) in changes {
            child.env(key, value);
        }
        child.output().unwrap()
    };
    assert!(run(&[]).status.success());
    for (key, value) in [
        ("HOME", "/synthetic/foreign-home"),
        ("TMPDIR", "/synthetic/foreign-tmp"),
        ("XDG_CONFIG_HOME", "/synthetic/foreign-xdg"),
        ("CLAUDE_CONFIG_DIR", "/synthetic/foreign-claude"),
        ("CODEX_HOME", "/synthetic/foreign-codex"),
        ("AGENTDESK_API_URL", "http://127.0.0.1:8791"),
        ("ADK_API_URL", "http://127.0.0.1:18792"),
        ("AGENTDESK_DCSERVER_LABEL", "com.agentdesk.release"),
        ("AGENTDESK_RELEASE_TMUX_SESSION", "AgentDesk-release"),
        ("MEMENTO_ACCESS_KEY", "synthetic-key-never-print"),
    ] {
        assert!(!run(&[(key, value)]).status.success(), "accepted {key}");
        let mut missing = tests::command(&root);
        let result = missing
            .args(["--exact", name])
            .env("I2B_STARTUP_CHILD", "1")
            .env_remove(key)
            .output()
            .unwrap();
        if key != "MEMENTO_ACCESS_KEY" {
            assert!(!result.status.success(), "missing {key}");
        }
    }
    for relative in ["manifest.json", "config/agentdesk.yaml", "config/org.yaml"] {
        let path = root.join(relative);
        let bytes = std::fs::read(&path).unwrap();
        let mut child = tests::command(&root);
        let mut value = read_json(&path).unwrap();
        match relative {
            "manifest.json" => value["api"]["port"] = serde_json::json!(8791),
            "config/agentdesk.yaml" => {
                value["mcp_servers"]["memento"] =
                    serde_json::json!({"url":"http://127.0.0.1:57332/mcp"})
            }
            _ => value["provider_auth_primary_profiles"]["codex"] = serde_json::json!("default"),
        }
        std::fs::write(&path, serde_json::to_vec(&value).unwrap()).unwrap();
        let result = child
            .args(["--exact", name])
            .env("I2B_STARTUP_CHILD", "1")
            .output()
            .unwrap();
        assert!(!result.status.success(), "accepted {relative}");
        std::fs::write(&path, bytes).unwrap();
    }
}

#[test]
fn instance_backend_refuses_foreign_files_before_create_or_spawn() {
    if tests::instance_child(
        concat!(
            module_path!(),
            "::instance_backend_refuses_foreign_files_before_create_or_spawn"
        ),
        "I2B_BACKEND_CHILD",
    ) {
        let _env = crate::config::test_env_lock::acquire_shared_test_env_lock();
        initialize().unwrap();
        assert!(crate::run_with_args(|| ["agentdesk".into()].into_iter()).is_err());
        let _home = crate::config::TestEnvVarGuard::set_value_after_shared_test_env_lock(
            "HOME",
            std::ffi::OsStr::new("/synthetic/foreign-home"),
        );
        assert!(configure_tmux_command_for_test(&mut Command::new("/bin/false")).is_err());
    }
}

#[test]
fn instance_reentry_accepts_yaml_org_with_same_scope() {
    const CHILD: &str = "I3_ORG_YAML_CHILD";
    if std::env::var_os(CHILD).is_some() {
        initialize().unwrap();
        assert!(current().unwrap().is_some());
        return;
    }
    let (_temp, root) = tests::fixture();
    let path = root.join("config/org.yaml");
    let mut org = read_json(&path).unwrap();
    for provider in ["claude", "codex"] {
        org["agents"][provider]
            .as_object_mut()
            .unwrap()
            .remove("auth_profile");
    }
    org["channels"]["by_id"] = serde_json::json!({
        "21": {"agent":"claude","provider":"claude"},
        "22": {"agent":"codex","provider":"codex"}
    });
    let mut child = tests::command(&root);
    std::fs::write(&path, serde_yaml::to_string(&org).unwrap()).unwrap();
    let result = child
        .args(["--exact", "krx_config_unix_tests::environment_tests::instance_reentry_accepts_yaml_org_with_same_scope", "--nocapture"])
        .env(CHILD, "1")
        .output()
        .unwrap();
    tests::assert_single_test_passed(
        &result,
        "krx_config_unix_tests::environment_tests::instance_reentry_accepts_yaml_org_with_same_scope",
    );
    let mut changed = org.clone();
    changed["channels"]["by_id"]["21"]["auth_profile"] = "test-codex".into();
    std::fs::write(&path, serde_yaml::to_string(&changed).unwrap()).unwrap();
    assert!(
        load_instance_declaration(
            &root.join("manifest.json"),
            &root,
            &root.join("config/agentdesk.yaml")
        )
        .is_err()
    );
    let mut changed = org;
    changed["provider_auth_profiles"]["test-codex"]["home"] =
        serde_json::json!("/synthetic/foreign");
    std::fs::write(&path, serde_yaml::to_string(&changed).unwrap()).unwrap();
    assert!(
        load_instance_declaration(
            &root.join("manifest.json"),
            &root,
            &root.join("config/agentdesk.yaml")
        )
        .is_err()
    );
}

#[test]
fn unscoped_initialization_does_not_read_org() {
    const CHILD: &str = "I3_UNSCOPED_ORG_CHILD";
    if std::env::var_os(CHILD).is_some() {
        assert!(!requested());
        initialize().unwrap();
        assert!(current().unwrap().is_none());
        return;
    }
    let (_temp, root) = tests::fixture();
    let mut child = tests::command(&root);
    let path = root.join("config/org.yaml");
    std::fs::write(&path, "invalid: [").unwrap();
    let result = child
        .args([
            "--exact",
            "krx_config_unix_tests::environment_tests::unscoped_initialization_does_not_read_org",
            "--nocapture",
        ])
        .env(CHILD, "1")
        .env_remove(MARKER)
        .output()
        .unwrap();
    tests::assert_single_test_passed(
        &result,
        "krx_config_unix_tests::environment_tests::unscoped_initialization_does_not_read_org",
    );
    assert_eq!(std::fs::read_to_string(path).unwrap(), "invalid: [");
}

#[test]
fn claude_login_contract_and_operating_golden() {
    const MODE: &str = "ADK_LOGIN_CONTRACT_CHILD";
    if let Ok(mode) = std::env::var(MODE) {
        let _guard = crate::config::test_env_lock::acquire_shared_test_env_lock();
        if mode != "operating" {
            initialize().unwrap();
        }
        let root = PathBuf::from(std::env::var("ADK_LOGIN_FIXTURE_ROOT").unwrap());
        let home = PathBuf::from(std::env::var("ADK_LOGIN_FIXTURE_HOME").unwrap());
        let enabled = mode == "opt-in";
        if enabled {
            environment::set_metadata_program_for_tests(home.join("metadata-probe"));
        }
        assert_eq!(environment::claude_login_enabled(), enabled);
        let (binary, resolution) =
            crate::services::claude_command::ClaudeBinary::resolve().unwrap();
        let launch = crate::services::claude_tui::session::ClaudeTuiLaunchConfig {
            tmux_session_name: "fixture".into(),
            working_dir: root.clone(),
            claude_bin: binary,
            agentdesk_exe: PathBuf::from("/fixture/agentdesk"),
            hook_endpoint: "http://127.0.0.1:18791".into(),
            session_id: "fixture-session".into(),
            system_prompt: None,
            model: None,
            resume: false,
        };
        let args = crate::services::claude_tui::session::build_claude_tui_args(
            &launch,
            Path::new("/fixture/hooks.json"),
        );
        let original = [
            "--dangerously-skip-permissions",
            "--session-id",
            "fixture-session",
            "--settings",
            "/fixture/hooks.json",
        ];
        assert_eq!(&args[..5], original);
        if enabled {
            assert_eq!(resolution.source.as_deref(), Some("env_override"));
            let expected_path = format!(
                "{}/fixture-worktree/target/debug:/usr/bin:/bin",
                root.display()
            );
            #[cfg(target_os = "macos")]
            let expected_path = format!(
                "{expected_path}:{}",
                ["/opt/homebrew/opt/tmux/bin", "/usr/local/opt/tmux/bin"]
                    .into_iter()
                    .map(Path::new)
                    .find(|p| p.exists())
                    .unwrap()
                    .canonicalize()
                    .unwrap()
                    .display()
            );
            assert_eq!(std::env::var("PATH").unwrap(), expected_path);
            assert_eq!(
                std::env::var("AGENTDESK_CLAUDE_PATH").unwrap(),
                home.join(".local/bin/claude").to_string_lossy()
            );
            assert_eq!(
                crate::services::claude_tui::hook_output_guard::configured_claude_projects_root(),
                Some(claude_profile(&home, 3).join("projects"))
            );
            assert!(args.iter().any(|s| s == "--strict-mcp-config"));
            assert!(
                args.windows(2)
                    .any(|p| p == ["--mcp-config", r#"{"mcpServers":{}}"#])
            );
            assert!(args.windows(2).any(|p| p == ["--setting-sources", ""]));
            let catalog = crate::services::provider_auth_profile::queries::provider_auth_catalog();
            assert_eq!(
                catalog.get("test-claude").and_then(|p| p.home.as_deref()),
                claude_profile(&home, 3).to_str()
            );
            let mut other = catalog["test-claude"].clone();
            other.home = Some(home.join(".claude").to_string_lossy().into_owned());
            assert!(
                crate::services::provider_auth_profile::validate_profile_def(
                    "another-profile",
                    &other
                )
                .is_err()
            );
            use crate::domain::provider::ProviderKind;
            let overlay = crate::services::provider_auth_profile::resolve(
                ProviderKind::Claude,
                Some("test-claude"),
                None,
                &std::collections::HashMap::new(),
            )
            .unwrap();
            assert_eq!(overlay.home, Some(claude_profile(&home, 3)));
            assert_eq!(overlay.env["HOME"], home.to_string_lossy());
            let profile = claude_profile(&home, 3);
            let admit = |path: &Path| {
                crate::services::provider_auth_profile::validate_managed_profile_home(
                    &ProviderKind::Claude,
                    "test-claude",
                    path,
                    crate::services::provider_auth_profile::ManagedHomeValidationMode::Existing,
                )
            };
            assert_eq!(admit(&profile).unwrap(), profile);
            for other in [
                home.join(".claude"),
                claude_profile(&home, 2),
                root.join("home/.adk/profiles/claude/test-claude"),
            ] {
                assert!(admit(&other).is_err(), "{other:?}");
            }
            let moved = profile.with_extension("moved");
            std::fs::rename(&profile, &moved).unwrap();
            std::os::unix::fs::symlink(&moved, &profile).unwrap();
            assert!(admit(&profile).is_err());
            std::fs::remove_file(&profile).unwrap();
            std::fs::rename(&moved, &profile).unwrap();
            let shell =
                crate::services::provider_auth_profile::overlay_shell_env_lines(&overlay).unwrap();
            let out = Command::new("sh")
                .args(["-c", &format!("{shell}\nprintf '%s' \"$HOME\"")])
                .output()
                .unwrap();
            assert_eq!(
                String::from_utf8(out.stdout).unwrap(),
                home.to_string_lossy()
            );
            let mut bad = Command::new("/usr/bin/true");
            bad.env("AGENTDESK_API_URL", "http://127.0.0.1:8791");
            assert!(environment::configure_child_command(&mut bad).is_err());
            assert!(
                environment::validate_path(&home.join(".claude/projects/operating/session.jsonl"))
                    .is_err()
            );
            let own = crate::services::claude_tui::transcript_tail::encode_project_path(
                &root.join("workspaces/claude"),
            );
            assert!(
                environment::validate_path(
                    &home
                        .join(".claude/projects")
                        .join(own)
                        .join("00000000-0000-4000-8000-000000000001.jsonl")
                )
                .is_err()
            );
        } else {
            assert_eq!(args, original);
        }
        use crate::services::claude_tui::hook_bundle::{
            HookBundleConfig, render_claude_hook_settings,
        };
        if enabled {
            crate::utils::secret_file::write_secret_file(
                &claude_profile(&home, 3).join("settings.json"),
                br#"{"skipDangerousModePermissionPrompt":true,"hooks":{"forbidden-user-hook":[]}}"#,
            )
            .unwrap();
        }
        let mut config = HookBundleConfig {
            endpoint: if enabled {
                "http://127.0.0.1:18791"
            } else {
                "http://127.0.0.1:8791"
            }
            .into(),
            provider: "claude".into(),
            session_id: "fixture-session".into(),
            agentdesk_exe: "/fixture/agentdesk".into(),
        };
        let settings = render_claude_hook_settings(&config);
        assert_eq!(settings["hooks"]["PermissionDenied"][0]["matcher"], "*");
        if enabled {
            assert_eq!(settings["skipDangerousModePermissionPrompt"], true);
            assert!(!settings.to_string().contains("forbidden-user-hook"));
            let path = claude_profile(&home, 3).join("settings.json");
            let original = std::fs::read(&path).unwrap();
            for value in [
                serde_json::json!(false),
                serde_json::json!("true"),
                serde_json::Value::Null,
            ] {
                crate::utils::secret_file::write_secret_file(
                    &path,
                    serde_json::json!({"skipDangerousModePermissionPrompt": value}).to_string(),
                )
                .unwrap();
                assert!(
                    render_claude_hook_settings(&config)
                        .get("skipDangerousModePermissionPrompt")
                        .is_none()
                );
            }
            std::fs::remove_file(&path).unwrap();
            let outside = home.join("outside-consent.json");
            crate::utils::secret_file::write_secret_file(&outside, &original).unwrap();
            std::os::unix::fs::symlink(&outside, &path).unwrap();
            assert!(
                render_claude_hook_settings(&config)
                    .get("skipDangerousModePermissionPrompt")
                    .is_none()
            );
            std::fs::remove_file(&path).unwrap();
            std::fs::hard_link(&outside, &path).unwrap();
            assert!(
                render_claude_hook_settings(&config)
                    .get("skipDangerousModePermissionPrompt")
                    .is_none()
            );
            std::fs::remove_file(&path).unwrap();
            crate::utils::secret_file::write_secret_file(&path, original).unwrap();
        } else {
            assert!(settings.get("skipDangerousModePermissionPrompt").is_none());
        }
        let relay = settings["hooks"]["Stop"][0]["hooks"][0]["command"]
            .as_str()
            .unwrap();
        if enabled {
            assert!(relay.starts_with("/usr/bin/env "));
            assert!(relay.contains("AGENTDESK_API_URL=http://127.0.0.1:18791"));
            assert!(!relay.contains(":8791"));
            let fake = root.join("runtime/fake-relay");
            std::fs::write(
                &fake,
                "#!/bin/sh\nprintf '%s\\n' \"$HOME\" \"$AGENTDESK_API_URL\"\n",
            )
            .unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o700)).unwrap();
            }
            let mut own = config.clone();
            own.agentdesk_exe = fake.to_string_lossy().into_owned();
            let callback = render_claude_hook_settings(&own);
            let output = Command::new("sh")
                .args([
                    "-c",
                    callback["hooks"]["Stop"][0]["hooks"][0]["command"]
                        .as_str()
                        .unwrap(),
                ])
                .env("HOME", &home)
                .env("AGENTDESK_API_URL", "http://127.0.0.1:8791")
                .output()
                .unwrap();
            assert!(output.status.success());
            assert_eq!(
                String::from_utf8(output.stdout).unwrap(),
                format!("{}\nhttp://127.0.0.1:18791\n", root.join("home").display())
            );
            config.endpoint = "http://127.0.0.1:8791".into();
            let refused = render_claude_hook_settings(&config);
            assert!(refused.get("skipDangerousModePermissionPrompt").is_none());
            assert_eq!(
                refused["hooks"]["Stop"][0]["hooks"][0]["command"],
                "/usr/bin/false"
            );
            assert!(settings["hooks"]["SessionStart"].is_array());
        } else {
            assert_eq!(
                relay,
                "/fixture/agentdesk claude-hook-relay --endpoint http://127.0.0.1:8791 --provider claude --event Stop --session-id fixture-session"
            );
        }
        let sentinel = root.join("global-statusline-was-run");
        std::fs::write(home.join(".claude/settings.json"),serde_json::json!({"statusLine":{"type":"command","command":format!("touch {}",crate::services::process::shell_escape(&sentinel.to_string_lossy()))}}).to_string()).unwrap();
        use std::io::Write;
        use std::process::Stdio;
        let mut child = Command::new("sh")
            .args(["-c", settings["statusLine"]["command"].as_str().unwrap()])
            .env("HOME", &home)
            .env("CLAUDE_CONFIG_DIR", home.join(".claude"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(b"{\"session_id\":\"fixture-session\"}")
            .unwrap();
        assert!(child.wait_with_output().unwrap().status.success());
        assert_eq!(sentinel.exists(), !enabled);
        use crate::services::claude_tui::hook_bundle::statusline::{record_dir, record_path};
        let record = read_json(&record_path(&record_dir(), "fixture-session")).unwrap();
        assert_eq!(record["session_id"], "fixture-session");
        return;
    }
    let selector = concat!(
        module_path!(),
        "::claude_login_contract_and_operating_golden"
    );
    let selector = selector.strip_prefix("agentdesk::").unwrap_or(selector);
    for mode in ["legacy", "opt-in", "operating"] {
        let (_temp, root, home) = claude_login_fixture(mode == "opt-in");
        if mode == "opt-in" {
            bind_claude_login(&root, &home);
        }
        let mut child = if mode == "operating" {
            let mut c = Command::new(std::env::current_exe().unwrap());
            c.env_clear()
                .env("HOME", &home)
                .env(
                    "PATH",
                    format!("{}:/usr/bin:/bin", home.join(".local/bin").display()),
                )
                .env("TMPDIR", root.join("tmp"));
            c
        } else {
            tests::command(&root)
        };
        let out = child
            .args(["--exact", selector, "--nocapture"])
            .env(MODE, mode)
            .env("ADK_LOGIN_FIXTURE_ROOT", &root)
            .env("ADK_LOGIN_FIXTURE_HOME", &home)
            .output()
            .unwrap();
        tests::assert_single_test_passed(&out, selector);
    }
}

#[test]
fn claude_login_rejects_slot_one_unknown_keys_and_receipt_drift() {
    let selector = concat!(
        module_path!(),
        "::claude_login_rejects_slot_one_unknown_keys_and_receipt_drift"
    );
    let selector = selector.strip_prefix("agentdesk::").unwrap_or(selector);
    if std::env::var_os("ADK_LOGIN_REJECT_CHILD").is_some() {
        initialize().unwrap();
        return;
    }
    for mutation in ["unknown", "slot", "receipt"] {
        let (_temp, root, home) = claude_login_fixture(false);
        bind_claude_login(&root, &home);
        if mutation == "slot" {
            let path = root.join("manifest.json");
            let mut m = read_json(&path).unwrap();
            m["claude_login"]["account_slot"] = serde_json::json!(1);
            let config = read_json(&root.join("config/agentdesk.yaml")).unwrap();
            assert!(environment::load_for_test(&root, &m, &config).is_err());
            continue;
        }
        let mut child = tests::command(&root);
        let path = root.join(if mutation == "receipt" {
            "receipt.json"
        } else {
            "manifest.json"
        });
        let mut value = read_json(&path).unwrap();
        if mutation == "unknown" {
            value["unapproved_login"] = serde_json::json!(true);
        } else {
            value["claude_login"]["account_slot"] = serde_json::json!(2);
        }
        std::fs::write(path, value.to_string()).unwrap();
        let out = child
            .args(["--exact", selector])
            .env("ADK_LOGIN_REJECT_CHILD", "1")
            .output()
            .unwrap();
        assert!(!out.status.success(), "accepted {mutation}");
    }
}

#[test]
fn review_codex_override_is_never_executed_in_opt_in() {
    let selector = "krx_config_unix_tests::environment_tests::review_codex_override_is_never_executed_in_opt_in";
    if std::env::var_os("ADK_TEST_COMBINED_SLOT_CHILD").is_some() {
        check_combined_codex_slot(selector);
        return;
    }
    const CASE: &str = "ADK_REVIEW_CODEX_CHILD";
    if std::env::var_os(CASE).is_some() {
        initialize().unwrap();
        let root = current().unwrap().unwrap().root.clone();
        environment::set_metadata_program_for_tests(
            root.ancestors().nth(4).unwrap().join("metadata-probe"),
        );
        let fake = std::env::var("AGENTDESK_CODEX_PATH").unwrap();
        let probe = crate::services::platform::binary_resolver::with_provider_execution_context(
            crate::services::provider_cli::ProviderExecutionContext {
                provider: "codex".into(),
                ..Default::default()
            },
            || crate::services::platform::probe_provider_binary_version("codex"),
        );
        assert!(probe.resolution.resolved_path.is_none());
        let injected = crate::services::platform::BinaryResolution {
            requested_binary: "codex".into(),
            resolved_path: Some(fake.clone()),
            canonical_path: Some(fake.clone()),
            source: Some("env_override".into()),
            attempts: vec![],
            failure_kind: None,
            exec_path: None,
        };
        assert_eq!(
            crate::services::platform::binary_resolver::probe_resolved_binary_version(
                &fake, &injected
            )
            .1
            .as_deref(),
            Some("test_instance_provider_disabled")
        );
        assert!(
            crate::services::codex::execute_command_simple_cancellable("fixture", None).is_err()
        );
        let evidence = crate::services::cluster::readiness::collect_for_login_test();
        assert!(!evidence.providers["codex"].cli_installed);
        assert!(!evidence.providers["codex"].cli_usable);
        assert!(evidence.providers["claude"].cli_usable);
        assert_eq!(
            evidence.providers["claude"].credential_profiles["test-claude"],
            true
        );
        assert!(!root.join("runtime/codex-executed").exists());
        return;
    }
    let (_temp, root, home) = review_fixture();
    let fake = home.join(".local/bin/codex");
    std::fs::write(
        &fake,
        format!(
            "#!/bin/sh\ntouch {}\nprintf '1.2.3\\n'\n",
            crate::services::process::shell_escape(
                &root.join("runtime/codex-executed").to_string_lossy()
            )
        ),
    )
    .unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o700)).unwrap();
    let out = tests::command(&root)
        .args(["--exact", selector, "--nocapture"])
        .env(CASE, "1")
        .env("AGENTDESK_CODEX_PATH", fake)
        .output()
        .unwrap();
    tests::assert_single_test_passed(&out, selector);
    check_combined_codex_slot(selector);
}

#[test]
fn review_builder_purposes_and_metadata_admission() {
    const CHILD: &str = "ADK_REVIEW_BUILDER_CHILD";
    if let Ok(mode) = std::env::var(CHILD) {
        let root = PathBuf::from(std::env::var("ADK_LOGIN_FIXTURE_ROOT").unwrap());
        if mode != "operating" {
            initialize().unwrap();
        }
        let home = root.ancestors().nth(4).unwrap();
        environment::set_metadata_program_for_tests(home.join("metadata-probe"));
        use crate::services::claude_command::{ClaudeBinary, ClaudeCommandBuilder as B};
        let (binary, resolution) = ClaudeBinary::resolve().unwrap();
        let constructors = [
            B::for_simple_for_test(&binary, &resolution),
            B::for_agents(&binary, &resolution),
            B::for_resolved_version_probe_for_test(&binary, &resolution),
        ];
        for (i, mut builder) in constructors.into_iter().enumerate() {
            builder
                .command_mut()
                .args(["--fixture", "unchanged"])
                .env("FIXTURE", "same");
            let mut baseline = Command::new(resolution.resolved_path.as_deref().unwrap());
            crate::services::platform::apply_binary_resolution(&mut baseline, &resolution);
            baseline
                .args(["--fixture", "unchanged"])
                .env("FIXTURE", "same");
            let expected_program = baseline.get_program().to_owned();
            let expected_args = baseline
                .get_args()
                .map(std::ffi::OsStr::to_owned)
                .collect::<Vec<_>>();
            let expected_env = baseline
                .get_envs()
                .map(|(k, v)| (k.to_owned(), v.map(std::ffi::OsStr::to_owned)))
                .collect::<Vec<_>>();
            let result = builder.into_command();
            if mode.starts_with("opt-in") && i < 2 {
                assert!(result.is_err(), "purpose {i} must refuse before spawn");
            } else {
                let command = result.unwrap();
                assert_eq!(command.get_program(), expected_program);
                assert_eq!(
                    command.get_args().collect::<Vec<_>>(),
                    expected_args
                        .iter()
                        .map(|x| x.as_os_str())
                        .collect::<Vec<_>>()
                );
                assert_eq!(
                    command
                        .get_envs()
                        .map(|(k, v)| (k.to_owned(), v.map(std::ffi::OsStr::to_owned)))
                        .collect::<Vec<_>>(),
                    expected_env
                );
            }
        }
        if mode.starts_with("opt-in") {
            use std::os::unix::fs::PermissionsExt;
            let agents = |dir: &std::path::Path| {
                let mut builder = B::for_agents(&binary, &resolution);
                builder.command_mut().env("CLAUDE_CONFIG_DIR", dir);
                builder.into_command()
            };
            assert!(agents(&claude_profile(home, 3)).is_ok());
            assert!(agents(&home.join(".claude")).is_err());
            for (body, present) in [
                ("#!/bin/sh\nexit 0\n", true),
                ("#!/bin/sh\nexit 1\n", false),
                ("#!/usr/bin/python3\nimport time\ntime.sleep(5)\n", false),
            ] {
                std::fs::write(home.join("metadata-probe"), body).unwrap();
                std::fs::set_permissions(
                    home.join("metadata-probe"),
                    std::fs::Permissions::from_mode(0o700),
                )
                .unwrap();
                assert_eq!(environment::claude_login_presence(), Some(present));
                assert_eq!(environment::claude_launch_admission().is_ok(), present);
                let evidence = crate::services::cluster::readiness::collect_for_login_test();
                assert_eq!(
                    evidence.providers["claude"].credential_profiles["test-claude"],
                    present
                );
            }
            assert!(!root.join("runtime/provider-started").exists());
        }
        return;
    }
    for mode in ["operating", "legacy", "opt-in", "opt-in-cluster"] {
        let (_temp, root, home) = review_fixture();
        if !mode.starts_with("opt-in") {
            for name in ["manifest.json", "receipt.json"] {
                let path = root.join(name);
                let mut value = read_json(&path).unwrap();
                value.as_object_mut().unwrap().remove("claude_login");
                std::fs::write(path, value.to_string()).unwrap();
            }
            let path = root.join("config/org.yaml");
            let mut value = read_json(&path).unwrap();
            value["provider_auth_profiles"]["test-claude"]["home"] =
                serde_json::json!(root.join("home/.adk/profiles/claude/test-claude"));
            std::fs::write(path, value.to_string()).unwrap();
        }
        if mode == "opt-in-cluster" {
            let path = root.join("config/agentdesk.yaml");
            let mut value = read_json(&path).unwrap();
            value["cluster"]["enabled"] = serde_json::json!(true);
            std::fs::write(path, value.to_string()).unwrap();
        }
        let selector = "krx_config_unix_tests::environment_tests::review_builder_purposes_and_metadata_admission";
        let mut child = if mode == "operating" {
            let mut c = Command::new(std::env::current_exe().unwrap());
            c.env_clear()
                .env("HOME", &home)
                .env(
                    "PATH",
                    format!("{}:/usr/bin:/bin", home.join(".local/bin").display()),
                )
                .env("TMPDIR", root.join("tmp"));
            c
        } else {
            tests::command(&root)
        };
        let out = child
            .args(["--exact", selector, "--nocapture"])
            .env(CHILD, mode)
            .env("ADK_LOGIN_FIXTURE_ROOT", &root)
            .output()
            .unwrap();
        tests::assert_single_test_passed(&out, selector);
    }
}

#[cfg(target_os = "linux")]
#[test]
fn linux_claude_slot_admits_tui_transcript_only_under_declared_slot() {
    use crate::services::claude_tui::transcript_tail::claude_transcript_path;
    use std::os::unix::fs::{PermissionsExt, symlink};

    const CHILD: &str = "ADK_LINUX_CLAUDE_SLOT_CHILD";
    const SELECTOR: &str = "krx_config_unix_tests::environment_tests::linux_claude_slot_admits_tui_transcript_only_under_declared_slot";
    const REJECTED: &str = "test instance host declaration rejected";

    if std::env::var_os(CHILD).is_some() {
        let subscriber = tracing_subscriber::fmt()
            .without_time()
            .with_ansi(false)
            .with_writer(std::io::stderr)
            .finish();
        let _trace = tracing::subscriber::set_default(subscriber);
        initialize().unwrap();
        let instance = current().unwrap().unwrap();
        let root = &instance.root;
        let home = root.ancestors().nth(4).unwrap();
        let slot = home.join(".adk/dev/claude-login/slot-2");
        let data = claude_profile(home, 2);
        let overlay = environment::resolve_profile("claude", Some("test-claude"))
            .unwrap()
            .unwrap();
        assert_eq!(overlay.home, Some(data.clone()));
        assert_eq!(
            overlay.env["CLAUDE_SECURESTORAGE_CONFIG_DIR"],
            slot.to_string_lossy()
        );
        let session_id = "00000000-0000-4000-8000-000000000001";
        assert_eq!(
            claude_transcript_path(root, session_id, Some(&slot)).unwrap_err(),
            REJECTED
        );
        let transcript = claude_transcript_path(root, session_id, Some(&data))
            .expect("declared Linux slot must admit Claude TUI transcripts");
        assert!(transcript.starts_with(data.join("projects")));
        assert_eq!(
            claude_transcript_path(
                root,
                session_id,
                Some(&home.join(".adk/dev/claude-login/slot-3"))
            )
            .unwrap_err(),
            REJECTED
        );
        let cli = home.join(".local/bin/claude");
        std::fs::create_dir_all(transcript.parent().unwrap()).unwrap();
        assert!(environment::validate_path(&transcript).is_ok());
        for outside in [data.join("settings.json"), slot.join(".credentials.json")] {
            assert!(environment::validate_path(&outside).is_err());
        }
        symlink(&cli, &transcript).unwrap();
        assert_eq!(
            claude_transcript_path(root, session_id, Some(&data)).unwrap_err(),
            REJECTED
        );
        return;
    }

    let (_temp, root, home) = claude_login_fixture(false);
    let cli = home.join(".local/bin/claude");
    let version = home.join(".local/share/claude/versions/2.1.341");
    std::fs::create_dir_all(version.parent().unwrap()).unwrap();
    std::fs::rename(&cli, &version).unwrap();
    symlink(&version, &cli).unwrap();
    let slot = home.join(".adk/dev/claude-login/slot-2");
    std::fs::create_dir_all(&slot).unwrap();
    std::fs::set_permissions(&slot, std::fs::Permissions::from_mode(0o700)).unwrap();
    let credential = slot.join(".credentials.json");
    std::fs::write(&credential, "{}").unwrap();
    std::fs::set_permissions(credential, std::fs::Permissions::from_mode(0o600)).unwrap();
    let data = claude_profile(&home, 2);
    std::fs::create_dir(&data).unwrap();
    let path = root.join("config/org.yaml");
    let mut org = read_json(&path).unwrap();
    org["provider_auth_profiles"]["test-claude"]["home"] = serde_json::json!(data);
    std::fs::write(path, org.to_string()).unwrap();
    for name in ["manifest.json", "receipt.json"] {
        let path = root.join(name);
        let mut value = read_json(&path).unwrap();
        value["claude_login"] = serde_json::json!({
            "mode": "test_slot", "account_slot": 2, "login_home": home,
            "config_dir": data, "cli": version,
        });
        std::fs::write(path, value.to_string()).unwrap();
    }
    let output = tests::command(&root)
        .args(["--exact", SELECTOR, "--nocapture"])
        .env(CHILD, "1")
        .output()
        .unwrap();
    tests::assert_single_test_passed(&output, SELECTOR);
    let logs = String::from_utf8_lossy(&output.stderr);
    for check in ["validate_provider_home.path", "checked_path.symlink"] {
        assert!(logs.contains(&format!(r#"check="{check}""#)), "{logs}");
    }
}

mod login_admission_tests {
    use crate::config::test_instance::{environment, tests};
    use crate::db::dispatched_sessions::hosted_execution::{
        HostedExecution, HostedOwner, HostedRecord, HostedState,
    };
    use crate::db::dispatched_sessions::hosted_execution::{HostedLocation, SourceRef};
    use crate::services::claude::hosted_turn::*;
    use crate::services::claude_tui::hook_server::HookEvent;
    use crate::services::hosted_launch::HostedLaunchEndpoint;
    use crate::services::session_host::hosted_turn_launch;
    use crate::services::session_host::{HostKind, registry::session_core_rig_tests::FakeCore};
    const NODE: &str = "test-node";
    const KEY: &str = "core";
    const SESSION: &str = "agentdesk";
    use crate::services::tui_prompt_dedupe::binding_context::PreparedIncarnation;
    use std::sync::Arc;
    use tokio::sync::broadcast;

    #[test]
    fn slot_and_metadata_refuse_new_bound_pending_before_host_or_input() {
        const CASE: &str = "ADK_REVIEW_HOSTED_CHILD";
        let selector = "krx_config_unix_tests::environment_tests::login_admission_tests::slot_and_metadata_refuse_new_bound_pending_before_host_or_input";
        if std::env::var_os(CASE).is_none() {
            let (_temp, root, _) = environment::login_fixture_for_tests();
            let out = tests::command(&root)
                .args(["--exact", selector, "--nocapture"])
                .env(CASE, "1")
                .output()
                .unwrap();
            tests::assert_single_test_passed(&out, selector);
            return;
        }
        crate::config::test_instance::initialize().unwrap();
        let instance = crate::config::test_instance::current().unwrap().unwrap();
        let root = &instance.root;
        let home = root.ancestors().nth(4).unwrap();
        environment::set_metadata_program_for_tests(home.join("metadata-probe"));
        struct Ports(std::sync::atomic::AtomicUsize);
        impl HostedTurnPorts for Ports {
            fn child(
                &self,
                turn: &crate::services::claude::hosted_turn::HostedTurn<'_>,
                nonce: &str,
            ) -> Result<Option<Arc<dyn crate::services::claude::hosted_turn::ChildExecution>>, String>
            {
                crate::services::claude::hosted_turn::child::of(turn, nonce)
            }

            fn owner_port(&self) -> crate::services::hosted_launch::OwnerPort {
                crate::services::chat::SESSION_OWNER_PORT
            }
            fn hook_events(&self) -> broadcast::Receiver<HookEvent> {
                panic!("no launch host")
            }
            fn attach(&self, _: &AttachRequest<'_>) -> Result<bool, String> {
                Err("fixture attach".into())
            }
            fn confirm_bound(
                &self,
                _: &HostedOwner,
                _: &HostedExecution,
                _: crate::services::claude::hosted_turn::Confirmed<'_>,
            ) -> Result<(), String> {
                self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Err("fixture bound".into())
            }
        }
        let ports = Ports(std::sync::atomic::AtomicUsize::new(0));
        let rig = FakeCore::start_in(HostKind::HerdrCore, home);
        let nonce = "00112233445566778899aabbccddee01";
        let logical = format!("{}-login", instance.tmux.prefix);
        let owner = HostedOwner {
            provider: "claude".into(),
            discord_token_hash: "fixture".into(),
            channel_id: "1".into(),
            logical_key: logical.clone(),
            owner_node: NODE.into(),
            runtime_root: root.display().to_string(),
        };
        let record = HostedExecution {
            ownership: Default::default(),
            launch: None,
            direct: false,
            schema: 1,
            state: HostedState::Bound,
            execution_nonce: nonce.into(),
            owner: owner.clone(),
            location: Some(HostedLocation {
                host: "herdr_core".into(),
                execution_node: NODE.into(),
                endpoint_config_key: KEY.into(),
                socket_addr: rig.socket().display().to_string(),
                named_session: SESSION.into(),
                pane_id: logical.clone(),
            }),
            expected: Some(
                crate::db::dispatched_sessions::hosted_execution::test_support::expected(
                    nonce, 100,
                ),
            ),
            source_ref: SourceRef {
                runtime_root: root.display().to_string(),
                channel: "1".into(),
                provider: "claude".into(),
                logical_key: logical.clone(),
                execution_nonce: nonce.into(),
                initial_source: None,
                baseline_event_seq: None,
            },
        };
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let _entered = runtime.enter();
        let pool = sqlx::postgres::PgPoolOptions::new()
            .connect_lazy("postgres://unused@127.0.0.1:1/unused")
            .unwrap();
        runtime.block_on(pool.close());
        let endpoint = HostedLaunchEndpoint {
            execution_node: NODE.into(),
            config_key: KEY.into(),
            socket_addr: rig.socket().display().to_string(),
            session_name: SESSION.into(),
        };
        for slot in ["3", "2", "1", "unavailable"] {
            std::fs::write(home.join("active-slot"), slot).unwrap();
            for state in [None, Some(HostedState::Bound), Some(HostedState::Pending)] {
                let row = state.map(|state| {
                    HostedRecord::Known(Box::new(HostedExecution {
                        state,
                        ..record.clone()
                    }))
                });
                let turn = HostedTurn {
                    pool: &pool,
                    owner: owner.clone(),
                    channel_id: 1,
                    endpoint: endpoint.clone(),
                    row: row.as_ref(),
                    prompt: "fixture",
                    working_dir: root.to_str().unwrap(),
                    session_id: None,
                    force_fresh: false,
                    system_prompt: None,
                    model: None,
                    effort: None,
                    fast_mode: None,
                    hook_endpoint: Some("http://127.0.0.1:18791".into()),
                    cancel: None,
                };
                let before = ports.0.load(std::sync::atomic::Ordering::SeqCst);
                let (tx, _) = std::sync::mpsc::channel();
                let result =
                    hosted_turn_launch::claude(turn, HostKind::HerdrCore, None, &ports, tx);
                if slot != "3" {
                    assert_eq!(
                        result.unwrap_err(),
                        "test instance Claude login admission refused"
                    );
                    assert_eq!(ports.0.load(std::sync::atomic::Ordering::SeqCst), before);
                    assert!(rig.world().calls.is_empty());
                } else {
                    assert_ne!(
                        result.err().as_deref(),
                        Some("test instance Claude login admission refused")
                    );
                }
            }
        }
        std::fs::write(home.join("active-slot"), "3").unwrap();
        std::fs::write(home.join("metadata-probe"), "#!/bin/sh\nexit 1\n").unwrap();
        let turn = HostedTurn {
            pool: &pool,
            owner,
            channel_id: 1,
            endpoint,
            row: None,
            prompt: "fixture",
            working_dir: root.to_str().unwrap(),
            session_id: None,
            force_fresh: true,
            system_prompt: None,
            model: None,
            effort: None,
            fast_mode: None,
            hook_endpoint: None,
            cancel: None,
        };
        let (tx, _) = std::sync::mpsc::channel();
        assert_eq!(
            hosted_turn_launch::claude(turn, HostKind::HerdrCore, None, &ports, tx).unwrap_err(),
            "test instance Claude login admission refused"
        );
        assert!(rig.world().calls.is_empty());
    }
    #[test]
    fn first_input_requires_the_declared_slot_to_still_be_active() {
        const CASE: &str = "ADK_REVIEW_INPUT_CHILD";
        let selector = "krx_config_unix_tests::environment_tests::login_admission_tests::first_input_requires_the_declared_slot_to_still_be_active";
        if std::env::var_os(CASE).is_none() {
            let (_temp, root, _) = environment::login_fixture_for_tests();
            let out = tests::command(&root)
                .args(["--exact", selector, "--nocapture"])
                .env(CASE, "1")
                .output()
                .unwrap();
            tests::assert_single_test_passed(&out, selector);
            return;
        }
        crate::config::test_instance::initialize().unwrap();
        let instance = crate::config::test_instance::current().unwrap().unwrap();
        let root = &instance.root;
        let home = root.ancestors().nth(4).unwrap();
        environment::set_metadata_program_for_tests(home.join("metadata-probe"));
        for slot in ["3", "2", "1", "unavailable"] {
            std::fs::write(home.join("active-slot"), slot).unwrap();
            let first_input = std::cell::Cell::new(0);
            let result = with_input_admission_for_test(|| {
                first_input.set(first_input.get() + 1);
                Ok(())
            });
            assert_eq!(first_input.get(), usize::from(slot == "3"), "{slot}");
            assert_eq!(result.is_ok(), slot == "3");
        }
    }

    #[test]
    fn new_hosted_script_admits_only_the_still_active_declared_slot() {
        const CASE: &str = "ADK_REVIEW_HOSTED_SCRIPT_CHILD";
        let selector = "krx_config_unix_tests::environment_tests::login_admission_tests::new_hosted_script_admits_only_the_still_active_declared_slot";
        if std::env::var_os(CASE).is_none() {
            let (_temp, root, _) = environment::login_fixture_for_tests();
            let out = tests::command(&root)
                .args(["--exact", selector, "--nocapture"])
                .env(CASE, "1")
                .output()
                .unwrap();
            tests::assert_single_test_passed(&out, selector);
            return;
        }
        crate::config::test_instance::initialize().unwrap();
        let instance = crate::config::test_instance::current().unwrap().unwrap();
        let root = &instance.root;
        let home = root.ancestors().nth(4).unwrap();
        environment::set_metadata_program_for_tests(home.join("metadata-probe"));
        let prepared = PreparedIncarnation::prepare_at(
            "claude",
            &format!("{}-new-hosted", instance.tmux.prefix),
            Some(1),
            None,
            false,
            None,
        )
        .unwrap();
        let overlay = environment::resolve_profile("claude", Some("test-claude"))
            .unwrap()
            .unwrap();
        let auth = environment::provider_shell_environment(&overlay).unwrap();
        let command = prepare_hosted_for_login_test(
            &prepared,
            root,
            "00000000-0000-4000-8000-000000000001",
            None,
            None,
            "http://127.0.0.1:18791".into(),
            &auth,
        )
        .unwrap();
        for slot in ["3", "2", "1", "unavailable"] {
            std::fs::write(home.join("active-slot"), slot).unwrap();
            let marker = root.join("runtime/provider-started");
            if marker.exists() {
                std::fs::remove_file(&marker).unwrap();
            }
            let out = std::process::Command::new("/bin/bash")
                .args(["-c", &command.command])
                .output()
                .unwrap();
            assert_eq!(marker.exists(), slot == "3", "slot {slot}: {}", out.status);
        }
    }
}

fn keychain_case(selector: &str, check: impl FnOnce(&Path, &Path)) {
    const CASE: &str = "ADK_KEYCHAIN_CONTEXT_CHILD";
    if std::env::var_os(CASE).is_some() {
        initialize().unwrap();
        let root = current().unwrap().unwrap().root.clone();
        let home = root.ancestors().nth(4).unwrap();
        let probe = home.join("metadata-probe");
        std::fs::write(
            &probe,
            format!(
                "#!/bin/sh\n[ \"$HOME\" = {} ]\n",
                crate::services::process::shell_escape(&home.to_string_lossy())
            ),
        )
        .unwrap();
        environment::set_metadata_program_for_tests(probe);
        check(&root, home);
        return;
    }
    let (_temp, root, _) = review_fixture();
    let out = tests::command(&root)
        .args(["--exact", selector, "--nocapture"])
        .env(CASE, "1")
        .output()
        .unwrap();
    tests::assert_single_test_passed(&out, selector);
}

#[test]
fn keychain_tui_pre_exec_separates_login_home_and_data() {
    let name = "krx_config_unix_tests::environment_tests::keychain_tui_pre_exec_separates_login_home_and_data";
    keychain_case(name, |root, home| {
        let output = root.join("runtime/provider-context");
        let cli = home.join(".local/bin/claude");
        std::fs::write(&cli, format!("#!/bin/sh\nprintf '%s\\n%s\\n' \"$HOME\" \"$CLAUDE_CONFIG_DIR\" > {}\nmkdir -p \"$CLAUDE_CONFIG_DIR/projects/fixture\"\nprintf '{{}}\\n' > \"$CLAUDE_CONFIG_DIR/projects/fixture/fixture.jsonl\"\n", crate::services::process::shell_escape(&output.to_string_lossy()))).unwrap();
        let (binary, _) = crate::services::claude_command::ClaudeBinary::resolve().unwrap();
        let config = crate::services::claude_tui::session::ClaudeTuiLaunchConfig {
            tmux_session_name: "keychain-context".into(),
            working_dir: root.into(),
            claude_bin: binary,
            agentdesk_exe: PathBuf::from("/fixture/agentdesk"),
            hook_endpoint: "http://127.0.0.1:18791".into(),
            session_id: "00000000-0000-4000-8000-000000000001".into(),
            system_prompt: None,
            model: None,
            resume: false,
        };
        let files =
            crate::services::claude_tui::session::prepare_claude_tui_launch_with_continuation_owner(&config, Default::default(), false).unwrap();
        let out = Command::new("/bin/bash")
            .arg(&files.launch_script_path)
            .output()
            .unwrap();
        assert!(out.status.success());
        let data = claude_profile(home, 3);
        assert_eq!(
            std::fs::read_to_string(output).unwrap(),
            format!("{}\n{}\n", home.display(), data.display())
        );
        assert!(data.join("projects/fixture/fixture.jsonl").is_file());
        assert!(!home.join(".claude/projects").exists());
        assert!(
            environment::validate_path(&home.join(".claude/projects/fixture/fixture.jsonl"))
                .is_err()
        );
    });
}

#[test]
fn keychain_hosted_overlay_is_scoped_and_global_data_is_refused() {
    const BAD: &str = "ADK_KEYCHAIN_GLOBAL_DATA_CHILD";
    let name = "krx_config_unix_tests::environment_tests::keychain_hosted_overlay_is_scoped_and_global_data_is_refused";
    if std::env::var_os(BAD).is_some() {
        assert!(initialize().is_err());
        return;
    }
    keychain_case(name, |root, home| {
        let data = claude_profile(home, 3);
        let overlay = environment::resolve_profile("claude", Some("test-claude"))
            .unwrap()
            .unwrap();
        assert_eq!(overlay.home, Some(data.clone()));
        let shell =
            crate::services::provider_auth_profile::overlay_shell_env_lines(&overlay).unwrap();
        let out = Command::new("/bin/bash")
            .args([
                "-c",
                &format!("{shell}\nprintf '%s\\n%s\\n' \"$HOME\" \"$CLAUDE_CONFIG_DIR\""),
            ])
            .output()
            .unwrap();
        assert!(out.status.success());
        assert_eq!(
            String::from_utf8(out.stdout).unwrap(),
            format!("{}\n{}\n", home.display(), data.display())
        );
        assert_eq!(overlay.env["CLAUDE_SECURESTORAGE_CONFIG_DIR"], "");
    });
    if std::env::var_os("ADK_KEYCHAIN_CONTEXT_CHILD").is_none() {
        let (_temp, root, home) = review_fixture();
        let mut child = tests::command(&root);
        for file in ["manifest.json", "receipt.json"] {
            let path = root.join(file);
            let mut value = read_json(&path).unwrap();
            value["claude_login"]["config_dir"] = serde_json::json!(home.join(".claude"));
            std::fs::write(path, value.to_string()).unwrap();
        }
        let path = root.join("config/org.yaml");
        let mut org = read_json(&path).unwrap();
        org["provider_auth_profiles"]["test-claude"]["home"] =
            serde_json::json!(home.join(".claude"));
        std::fs::write(path, org.to_string()).unwrap();
        let out = child
            .args(["--exact", name, "--nocapture"])
            .env(BAD, "1")
            .env("CLAUDE_CONFIG_DIR", home.join(".claude"))
            .output()
            .unwrap();
        tests::assert_single_test_passed(&out, name);
    }
}

#[test]
fn claude_login_requires_the_exact_declared_pool() {
    let (_temp, root, home) = claude_login_fixture(false);
    bind_claude_login(&root, &home);
    let manifest = read_json(&root.join("manifest.json")).unwrap();
    let config = read_json(&root.join("config/agentdesk.yaml")).unwrap();
    assert!(environment::load_for_test(&root, &manifest, &config).is_ok());
    let other = home
        .join("other/pool/instances")
        .join(root.file_name().unwrap());
    std::fs::create_dir_all(other.parent().unwrap()).unwrap();
    std::fs::rename(&root, &other).unwrap();
    for name in [
        "manifest.json",
        "receipt.json",
        "config/agentdesk.yaml",
        "config/org.yaml",
    ] {
        let path = other.join(name);
        let body = std::fs::read_to_string(&path)
            .unwrap()
            .replace(root.to_str().unwrap(), other.to_str().unwrap());
        std::fs::write(path, body).unwrap();
    }
    let manifest = read_json(&other.join("manifest.json")).unwrap();
    let config = read_json(&other.join("config/agentdesk.yaml")).unwrap();
    assert!(environment::load_for_test(&other, &manifest, &config).is_err());
}

#[test]
fn claude_login_username_comes_from_effective_user_only() {
    const CASE: &str = "ADK_LOGIN_USERNAME_CHILD";
    const NAME: &str = "krx_config_unix_tests::environment_tests::claude_login_username_comes_from_effective_user_only";
    if let Ok(mode) = std::env::var(CASE) {
        let _lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
        if mode != "operating" {
            initialize().unwrap();
        }
        let provider = if mode == "codex" { "codex" } else { "claude" };
        let profile = format!("test-{provider}");
        let overlay = environment::resolve_profile(provider, Some(&profile)).unwrap();
        let mut command = std::process::Command::new("/usr/bin/true");
        command.args(["unchanged", "arguments"]);
        if let Some(overlay) = overlay {
            command.envs(overlay.env);
        }
        environment::configure_child_command(&mut command).unwrap();
        let values = command
            .get_envs()
            .collect::<std::collections::BTreeMap<_, _>>();
        if mode == "claude" {
            let actual = std::process::Command::new("/usr/bin/id")
                .arg("-un")
                .env_clear()
                .output()
                .unwrap();
            assert!(actual.status.success());
            let actual = String::from_utf8(actual.stdout).unwrap();
            let user = std::ffi::OsStr::new(actual.trim());
            assert_eq!(values.get(std::ffi::OsStr::new("USER")), Some(&Some(user)));
            assert_eq!(
                values.get(std::ffi::OsStr::new("LOGNAME")),
                Some(&Some(user))
            );
            let exports = environment::claude_provider_exports().unwrap();
            let quoted = crate::services::process::shell_escape(actual.trim());
            assert!(exports.contains(&format!("export USER={quoted}\n")));
            assert!(exports.contains(&format!("export LOGNAME={quoted}\n")));
        } else {
            assert!(!values.contains_key(std::ffi::OsStr::new("USER")));
            assert!(!values.contains_key(std::ffi::OsStr::new("LOGNAME")));
            if mode == "operating" {
                assert!(values.is_empty(), "{values:?}");
            }
        }
        assert_eq!(command.get_program(), std::ffi::OsStr::new("/usr/bin/true"));
        assert_eq!(
            command.get_args().collect::<Vec<_>>(),
            ["unchanged", "arguments"]
        );
        return;
    }
    for mode in ["operating", "legacy", "codex", "claude"] {
        let (_temp, root, home) = claude_login_fixture(false);
        if matches!(mode, "codex" | "claude") {
            bind_claude_login(&root, &home);
        }
        let mut child = tests::command(&root);
        child
            .args(["--exact", NAME, "--nocapture"])
            .env(CASE, mode)
            .env("USER", "forged-parent-user")
            .env("LOGNAME", "forged-parent-logname");
        if mode == "operating" {
            child.env_remove("AGENTDESK_TEST_MANIFEST");
        }
        tests::assert_single_test_passed(&child.output().unwrap(), NAME);
    }
}

fn check_combined_codex_slot(name: &str) {
    use crate::domain::provider::ProviderKind;
    use crate::services::platform::binary_resolver::resolve_provider_binary;
    use crate::services::provider_auth_profile::ProviderAuthOverlay;

    const CHILD: &str = "ADK_TEST_COMBINED_SLOT_CHILD";
    if std::env::var_os(CHILD).is_some() {
        initialize().unwrap();
        let root = &current().unwrap().unwrap().root;
        environment::set_metadata_program_for_tests(
            root.ancestors().nth(4).unwrap().join("metadata-probe"),
        );
        let cli = std::env::var("AGENTDESK_CODEX_PATH").unwrap();
        assert_eq!(
            resolve_provider_binary("codex").resolved_path.as_deref(),
            Some(cli.as_str())
        );
        assert!(crate::services::claude_command::ClaudeBinary::resolve().is_ok());
        let codex_home = environment::provider_home("codex").unwrap().unwrap();
        let mut overlay = ProviderAuthOverlay {
            cswap_account: None,
            profile_id: "test-codex".into(),
            provider: ProviderKind::Codex,
            home: Some(codex_home.clone()),
            env: [(
                "CODEX_HOME".into(),
                codex_home.to_string_lossy().into_owned(),
            )]
            .into(),
            unset: Default::default(),
        };
        assert!(environment::provider_shell_environment(&overlay).is_ok());
        overlay
            .env
            .insert("CODEX_HOME".into(), "/synthetic/operating-home".into());
        assert!(environment::provider_shell_environment(&overlay).is_err());
        overlay.env.insert(
            "CODEX_HOME".into(),
            codex_home.to_string_lossy().into_owned(),
        );
        std::fs::remove_file(codex_home.join("auth.json")).unwrap();
        assert!(environment::provider_shell_environment(&overlay).is_err());
        assert!(resolve_provider_binary("codex").resolved_path.is_none());
        return;
    }
    let (_temp, root, host) = claude_login_fixture(false);
    bind_claude_login(&root, &host);
    bind_codex_slot(&root, &host);
    let out = tests::command(&root)
        .args(["--exact", name, "--nocapture"])
        .env(CHILD, "1")
        .output()
        .unwrap();
    tests::assert_single_test_passed(&out, name);
}

fn bind_codex_slot(root: &Path, host: &Path) {
    use std::os::unix::fs::PermissionsExt;

    let login_home = host.join(".adk/dev/codex-login/slot-1");
    let codex_home = root.join("home/.adk/profiles/codex/test-codex");
    for dir in [&login_home, &codex_home] {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        let file = dir.join("auth.json");
        std::fs::write(&file, "synthetic").unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    let cli = host.join(".local/bin/codex");
    std::fs::write(&cli, "synthetic executable").unwrap();
    std::fs::set_permissions(&cli, std::fs::Permissions::from_mode(0o700)).unwrap();
    for name in ["manifest.json", "receipt.json"] {
        let path = root.join(name);
        let mut doc = read_json(&path).unwrap();
        doc["codex_login"] = serde_json::json!({"mode":"test_slot","account_slot":1,
            "login_home":login_home,"codex_home":codex_home,"cli":cli});
        std::fs::write(path, doc.to_string()).unwrap();
    }
}

#[test]
fn codex_approval_is_scoped_to_the_test_channel_and_its_threads() {
    use crate::domain::provider::ProviderKind;
    use crate::services::claude_tui::hook_server::publish_hook_endpoint;
    use crate::services::codex::{
        CodexHostedLaunchable, CodexLaunchOptions, prepare_codex_hosted_launch_for_test,
    };
    use crate::services::provider_auth_profile::ProviderAuthOverlay;
    use crate::services::session_host::session_temp_path;
    use crate::services::session_host::surface_policy::{Relation, force_relation_for_test};
    use crate::services::tui_prompt_dedupe::binding_context::PreparedIncarnation;

    const NAME: &str = "krx_config_unix_tests::environment_tests::codex_approval_is_scoped_to_the_test_channel_and_its_threads";
    const MODE: &str = "ADK_TEST_CODEX_APPROVAL_CHILD";
    if let Ok(mode) = std::env::var(MODE) {
        initialize().unwrap();
        let _endpoint = publish_hook_endpoint("http://127.0.0.1:18791".into());
        let _thread = force_relation_for_test(33, Relation::Child { parent: 22 });
        let _other_thread = force_relation_for_test(44, Relation::Child { parent: 11 });
        let home = PathBuf::from(std::env::var_os("CODEX_HOME").unwrap());
        let overlay = ProviderAuthOverlay {
            profile_id: "test-codex".into(),
            home: Some(home.clone()),
            env: [("CODEX_HOME".into(), home.display().to_string())].into(),
            ..ProviderAuthOverlay::default_for(ProviderKind::Codex)
        };
        let launchable = CodexHostedLaunchable::for_tests("/must-not-execute");
        let options = CodexLaunchOptions::new("").with_cwd(home.to_str());
        let launch = |channel| {
            let prepared = PreparedIncarnation::prepare_at(
                "codex",
                "approval",
                Some(channel),
                None,
                false,
                None,
            )
            .unwrap();
            prepare_codex_hosted_launch_for_test(&prepared, &launchable, &options, &overlay, &home)
                .unwrap();
            let script = std::fs::read_to_string(session_temp_path("approval", "sh")).unwrap();
            script
                .lines()
                .find(|line| line.starts_with("exec "))
                .unwrap()
                .to_owned()
        };
        let baseline = launch(11);
        let bypass = "'--dangerously-bypass-approvals-and-sandbox'";
        assert!(baseline.contains(bypass));
        assert!(!baseline.contains("--ask-for-approval"));
        assert_eq!(launch(44), baseline);
        let expected = if mode == "enabled" {
            baseline.replace(
                bypass,
                "'--sandbox' 'read-only' '--ask-for-approval' 'on-request' \
                 '-c' 'features.code_mode.default_exec_yield_time_ms=86400000'",
            )
        } else {
            baseline
        };
        for channel in [22, 33] {
            assert_eq!(launch(channel), expected, "{mode} channel {channel}");
        }
        return;
    }
    for mode in ["operating", "default", "disabled", "enabled"] {
        let (_temp, root, host) = claude_login_fixture(false);
        bind_codex_slot(&root, &host);
        for file in ["manifest.json", "receipt.json"] {
            let path = root.join(file);
            let mut doc = read_json(&path).unwrap();
            let profile = if file == "manifest.json" {
                &mut doc["profile"]
            } else {
                &mut doc
            };
            profile["channels"] = serde_json::json!(["11", "22"]);
            if mode != "default" {
                profile["features"]["codex_agent"] =
                    serde_json::json!({"ask_permission": mode != "disabled"});
            }
            std::fs::write(path, doc.to_string()).unwrap();
        }
        let mut child = tests::command(&root);
        if mode == "operating" {
            child.env_remove(MARKER);
        }
        let out = child
            .args(["--exact", NAME, "--nocapture"])
            .env(MODE, mode)
            .output()
            .unwrap();
        tests::assert_single_test_passed(&out, NAME);
    }
}

#[test]
fn codex_hook_relay_restores_scoped_environment_after_provider_path_change() {
    use crate::services::claude_tui::hook_bundle::{
        HookBundleConfig, render_codex_hook_config_override,
    };
    use std::os::unix::fs::PermissionsExt;

    const MODE: &str = "ADK_RELAY_ENV_TEST_CHILD";
    const NAME: &str = "krx_config_unix_tests::environment_tests::codex_hook_relay_restores_scoped_environment_after_provider_path_change";
    let command = |cfg: &HookBundleConfig| {
        let doc: toml_edit::DocumentMut = render_codex_hook_config_override(cfg).parse().unwrap();
        doc["hooks"]["SessionStart"][0]["hooks"][0]["command"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    if let Ok(mode) = std::env::var(MODE) {
        let mut cfg = HookBundleConfig {
            endpoint: "http://127.0.0.1:18791".into(),
            provider: "codex".into(),
            session_id: "ephemeral-session".into(),
            agentdesk_exe: "/fixture/agent desk".into(),
        };
        if mode == "invalid" {
            assert!(initialize().is_err());
            assert_eq!(command(&cfg), "/usr/bin/false");
            return;
        }
        initialize().unwrap();
        if mode == "verify" {
            assert!(current().unwrap().is_some());
            assert_eq!(std::env::var("ADK_TURN_PRESENCE_TAIL").as_deref(), Ok("1"));
            assert_eq!(
                std::env::var("AGENTDESK_BINDING_CONTEXT").as_deref(),
                Ok("fixture binding")
            );
            return;
        }
        if mode != "enabled" {
            assert_eq!(
                command(&cfg),
                "'/fixture/agent desk' codex-hook-relay --endpoint http://127.0.0.1:18791 --provider codex --event SessionStart --session-id agentdesk-codex-hook-relay"
            );
            return;
        }
        let root = &current().unwrap().unwrap().root;
        let probe = root.join("runtime/relay probe");
        std::fs::write(
            &probe,
            format!("#!/bin/sh\nexec \"$ADK_RELAY_TEST_EXE\" --exact {NAME} --nocapture\n"),
        )
        .unwrap();
        std::fs::set_permissions(&probe, std::fs::Permissions::from_mode(0o700)).unwrap();
        cfg.agentdesk_exe = probe.to_str().unwrap().into();
        let path = format!(
            "{}/tmp/arg0-macos/codex-arg0fixture:{}",
            std::env::var("CODEX_HOME").unwrap(),
            std::env::var("PATH").unwrap()
        );
        let relay = command(&cfg);
        for change_other in [false, true] {
            let mut child = Command::new("/bin/sh");
            child
                .args(["-c", &relay])
                .env(MODE, "verify")
                .env("ADK_RELAY_TEST_EXE", std::env::current_exe().unwrap())
                .env("PATH", &path)
                .env("AGENTDESK_BINDING_CONTEXT", "fixture binding");
            if change_other {
                child
                    .env_remove("CODEX_HOME")
                    .env_remove("AGENTDESK_ROOT_DIR")
                    .env_remove("ADK_TURN_PRESENCE_TAIL");
            }
            tests::assert_single_test_passed(&child.output().unwrap(), NAME);
        }
        let mut other = cfg.clone();
        other.provider = "claude".into();
        assert_eq!(command(&other), "/usr/bin/false");
        cfg.endpoint = "http://127.0.0.1:8791".into();
        assert_eq!(command(&cfg), "/usr/bin/false");
        return;
    }
    let (_temp, root, host) = claude_login_fixture(true);
    for mode in ["operating", "disabled", "enabled", "invalid"] {
        if mode == "enabled" {
            bind_codex_slot(&root, &host);
            for name in ["manifest.json", "receipt.json"] {
                let path = root.join(name);
                let mut doc = read_json(&path).unwrap();
                doc["applied_env"]["ADK_TURN_PRESENCE_TAIL"] = serde_json::json!("1");
                std::fs::write(path, doc.to_string()).unwrap();
            }
        }
        let mut child = tests::command(&root);
        if mode == "operating" {
            child.env_remove(MARKER);
        } else if mode == "invalid" {
            child.env("PATH", "/foreign/path");
        }
        let out = child
            .args(["--exact", NAME, "--nocapture"])
            .env(MODE, mode)
            .output()
            .unwrap();
        tests::assert_single_test_passed(&out, NAME);
    }
}

#[test]
fn test_instance_cli_accepts_tool_shell() {
    if requested() {
        crate::run_with_args(|| ["agentdesk".into(), "build-info".into()].into_iter()).unwrap();
        let root = &current().unwrap().unwrap().root;
        assert_eq!(dirs::home_dir().unwrap(), root.join("home"));
        environment::validate_api_target("http://127.0.0.1:18791").unwrap();
        return;
    }
    let (_temp, root) = tests::fixture();
    let name = "krx_config_unix_tests::environment_tests::test_instance_cli_accepts_tool_shell";
    let bin = root.join("fixture-worktree/target/debug");
    let path = format!("/tools:{}:/usr/bin:/bin", bin.display());
    let child = || {
        let mut cmd = tests::command(&root);
        cmd.args(["--exact", name, "--nocapture"])
            .env("HOME", "/synthetic/host")
            .env("PATH", &path);
        cmd
    };
    tests::assert_single_test_passed(&child().output().unwrap(), name);
    for (key, value) in [
        ("AGENTDESK_ROOT_DIR", "/synthetic/production"),
        (
            "AGENTDESK_CONFIG",
            "/synthetic/production/config/agentdesk.yaml",
        ),
        ("AGENTDESK_API_URL", "http://127.0.0.1:8791"),
        ("ADK_API_URL", "http://127.0.0.1:8791"),
        ("PATH", &format!("{}:/bin:/usr/bin", bin.display())),
    ] {
        for invalid in [value, ""] {
            let out = child().env(key, invalid).output().unwrap();
            assert!(!out.status.success(), "{key}={invalid}");
            assert!(
                String::from_utf8_lossy(&out.stderr)
                    .contains("test instance host declaration rejected")
            );
        }
    }
}
