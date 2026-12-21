use super::*;

pub fn instance_child(test_name: &str) -> bool {
    crate::config::test_instance::tests::instance_child(test_name, "I2B_PROVIDER_CHILD")
}

pub fn with_instance(test_name: &str, check: impl FnOnce()) {
    if !instance_child(test_name) {
        return;
    }
    let _lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
    crate::config::test_instance::initialize().unwrap();
    check();
}

#[cfg(test)]
fn overlay(provider: ProviderKind) -> ProviderAuthOverlay {
    let id = format!("test-{}", provider.as_str());
    resolve(provider, Some(&id), None, &queries::provider_auth_catalog()).unwrap()
}

pub fn synthetic_login_shell(root: &Path) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let shell = root.join("fake-login-shell");
    std::fs::write(&shell, format!(
        "#!/bin/sh\nprintf called > '{}'\nprintf '__AGENTDESK_SHELL_ENV__PATH=/synthetic/login-path\\n__AGENTDESK_SHELL_ENV__'\n",
        root.join("login-shell.called").display(),
    )).unwrap();
    std::fs::set_permissions(&shell, std::fs::Permissions::from_mode(0o700)).unwrap();
    shell
}

#[cfg(test)]
fn direct_launch(provider: ProviderKind) {
    use crate::config::TestEnvVarGuard as Guard;
    use crate::services::agent_protocol::StreamMessage;
    use crate::services::provider_cli::ProviderExecutionContext;
    use std::os::unix::fs::PermissionsExt;

    let instance = crate::config::test_instance::current().unwrap().unwrap();
    let root = &instance.root;
    let expected_path = std::env::var("PATH").unwrap();
    let binaries = root.join("direct-binaries");
    std::fs::create_dir(&binaries).unwrap();
    let binary = binaries.join(provider.as_str());
    let capture = root.join("direct.env");
    let arguments = root.join("direct.argv");
    let path_capture = root.join("direct.path");
    let shell = synthetic_login_shell(root);
    let _shell = Guard::set_path_after_shared_test_env_lock("SHELL", &shell);
    let (version, response) = match provider {
        ProviderKind::Claude => (
            "2.1.0 (Claude Code)",
            r#"{"type":"result","subtype":"success","result":"ok","session_id":"fixture-session"}"#,
        ),
        ProviderKind::Codex => (
            "codex-cli 0.160.0",
            r#"{"type":"item.completed","item":{"type":"agent_message","text":"ok"}}"#,
        ),
        _ => unreachable!(),
    };
    std::fs::write(&binary, format!(
        "#!/bin/sh\nif [ \"$1\" = --version ]; then printf '%s\\n' '{version}'; exit 0; fi\nprintf '%s\\n' \"$@\" > '{}'\nprintf '%s' \"$PATH\" > '{}'\nset -- direct-capture\n{CAPTURE} > '{}'\ncat >/dev/null\nprintf '%s\\n' '{response}'\n",
        arguments.display(), path_capture.display(), capture.display(),
    )).unwrap();
    std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o700)).unwrap();
    let key = if provider == ProviderKind::Claude {
        "AGENTDESK_CLAUDE_PATH"
    } else {
        "AGENTDESK_CODEX_PATH"
    };
    let _binary = Guard::set_path_after_shared_test_env_lock(key, &binary);
    let context = ProviderExecutionContext {
        provider: provider.as_str().into(),
        agent_id: Some(provider.as_str().into()),
        execution_mode: Some("discord_turn".into()),
        ..Default::default()
    };
    let (tx, rx) = std::sync::mpsc::channel::<StreamMessage>();
    let result =
        crate::services::platform::with_provider_execution_context(context, || match provider {
            ProviderKind::Claude => crate::services::claude::execute_command_streaming(
                "instance direct prompt",
                None,
                root.to_str().unwrap(),
                tx,
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                0,
                None,
            ),
            ProviderKind::Codex => crate::services::codex::execute_command_streaming(
                "instance direct prompt",
                None,
                root.to_str().unwrap(),
                tx,
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                true,
            ),
            _ => unreachable!(),
        });
    assert!(result.is_ok(), "{provider:?}: {result:?}");
    assert!(
        rx.try_iter()
            .any(|message| matches!(message, StreamMessage::Done { .. }))
    );
    assert_environment_capture(&std::fs::read(&capture).unwrap(), root, "direct-capture");
    assert_eq!(
        std::fs::read_to_string(path_capture).unwrap(),
        expected_path
    );
    assert!(!root.join("login-shell.called").exists());
    let argv = std::fs::read_to_string(arguments).unwrap();
    if provider == ProviderKind::Claude {
        assert!(argv.lines().any(|argument| argument == "--output-format"));
        assert!(argv.lines().any(|argument| argument == "stream-json"));
    } else {
        let arguments: Vec<_> = argv.lines().collect();
        let exec = arguments
            .iter()
            .position(|argument| *argument == "exec")
            .unwrap();
        assert_eq!(
            &arguments[exec..exec + 3],
            &["exec", "--skip-git-repo-check", "--json"]
        );
        assert!(
            arguments
                .windows(2)
                .any(|pair| pair == ["-C", root.to_str().unwrap()])
        );
        assert_eq!(
            &arguments[arguments.len() - 2..],
            &["--", "instance direct prompt"]
        );
    }
}

#[test]
fn test_instance_claude_direct_launch_preserves_startup_path() {
    with_instance(
        concat!(
            module_path!(),
            "::test_instance_claude_direct_launch_preserves_startup_path"
        ),
        || direct_launch(ProviderKind::Claude),
    );
}

#[test]
fn test_instance_codex_direct_launch_preserves_startup_path() {
    with_instance(
        concat!(
            module_path!(),
            "::test_instance_codex_direct_launch_preserves_startup_path"
        ),
        || direct_launch(ProviderKind::Codex),
    );
}

pub const CAPTURE: &str = r#"printf '%s\n' "$HOME" "$TMPDIR" "$XDG_CONFIG_HOME" "$CLAUDE_CONFIG_DIR" "$CODEX_HOME" "$AGENTDESK_API_URL" "$ADK_API_URL" "$AGENTDESK_DCSERVER_LABEL" "$AGENTDESK_RELEASE_TMUX_SESSION" "$AGENTDESK_TEST_MANIFEST" "$AGENTDESK_ROOT_DIR" "$AGENTDESK_CONFIG" "${MEMENTO_ACCESS_KEY+present}" "${ANTHROPIC_API_KEY+present}" "${OPENAI_API_KEY+present}" "${OP_SERVICE_ACCOUNT_TOKEN+present}" "$1""#;

pub fn assert_child_environment(output: std::process::Output, root: &Path, argument: &str) {
    assert!(output.status.success());
    assert_environment_capture(&output.stdout, root, argument);
}

pub fn assert_environment_capture(value: &[u8], root: &Path, argument: &str) {
    let value = std::str::from_utf8(value).unwrap();
    let lines: Vec<_> = value.lines().collect();
    let id = root.file_name().unwrap().to_str().unwrap();
    assert_eq!(lines.len(), 17);
    for (index, relative) in [
        (0, "home"),
        (1, "tmp"),
        (2, "xdg"),
        (3, "home/.adk/profiles/claude/test-claude"),
        (4, "home/.adk/profiles/codex/test-codex"),
    ] {
        assert_eq!(lines[index], root.join(relative).to_str().unwrap());
    }
    assert_eq!(lines[5], std::env::var("AGENTDESK_API_URL").unwrap());
    assert_eq!(lines[6], lines[5]);
    assert_eq!(lines[7], format!("com.agentdesk.test.{id}"));
    assert_eq!(lines[8], format!("AdkTest-{id}-dcserver"));
    assert_eq!(lines[9], root.join("manifest.json").to_str().unwrap());
    assert_eq!(lines[10], root.to_str().unwrap());
    assert_eq!(
        lines[11],
        root.join("config/agentdesk.yaml").to_str().unwrap()
    );
    assert_eq!(&lines[12..16], &["", "", "", ""]);
    assert_eq!(lines[16], argument);
}

#[test]
fn test_instance_provider_resolver_command_and_shell_share_scope() {
    with_instance(
        concat!(
            module_path!(),
            "::test_instance_provider_resolver_command_and_shell_share_scope"
        ),
        || {
            let instance = crate::config::test_instance::current().unwrap().unwrap();
            let catalog = queries::provider_auth_catalog();
            assert_eq!(catalog.len(), 2);
            assert_eq!(
                extra_accounts_root().unwrap(),
                instance.root.join("home/.adk/profiles")
            );
            for provider in [ProviderKind::Claude, ProviderKind::Codex] {
                let mut overlay = overlay(provider);
                for key in ["HOME", "AGENTDESK_API_URL", "AGENTDESK_TEST_MANIFEST"] {
                    overlay.unset.insert(key.into());
                }
                let mut direct = Command::new("/bin/sh");
                direct.args(["-c", CAPTURE, "fake-provider", "provider-argument"]);
                apply_overlay_to_command(&mut direct, &overlay).unwrap();
                assert_child_environment(
                    direct.output().unwrap(),
                    &instance.root,
                    "provider-argument",
                );
                let script = format!(
                    "{}\n[ -z \"${{MEMENTO_MCP_TOKEN+x}}\" ] && [ -z \"${{AGENT_OP_TEST_SECRET+x}}\" ] && [ -z \"${{XDG_DATA_HOME+x}}\" ] && [ -z \"${{CLAUDE_CODE_OAUTH_TOKEN+x}}\" ] || exit 71\n{}",
                    overlay_shell_env_lines(&overlay).unwrap(),
                    CAPTURE
                );
                let output = Command::new("/bin/sh")
                    .args(["-c", &script, "fake-provider", "provider-argument"])
                    .env_clear()
                    .env("MEMENTO_ACCESS_KEY", "synthetic-parent")
                    .env("ANTHROPIC_API_KEY", "synthetic-parent")
                    .env("OPENAI_API_KEY", "synthetic-parent")
                    .env("OP_SERVICE_ACCOUNT_TOKEN", "synthetic-parent")
                    .env("MEMENTO_MCP_TOKEN", "synthetic-parent")
                    .env("AGENT_OP_TEST_SECRET", "synthetic-parent")
                    .env("XDG_DATA_HOME", "/synthetic/herdr-data")
                    .env("CLAUDE_CODE_OAUTH_TOKEN", "synthetic-parent")
                    .output()
                    .unwrap();
                assert_child_environment(output, &instance.root, "provider-argument");
            }
        },
    );
}

#[test]
fn test_instance_provider_rejects_default_unknown_foreign_and_linked_homes() {
    with_instance(
        concat!(
            module_path!(),
            "::test_instance_provider_rejects_default_unknown_foreign_and_linked_homes"
        ),
        || {
            use std::os::unix::fs::symlink;
            let catalog = queries::provider_auth_catalog();
            for provider in [ProviderKind::Claude, ProviderKind::Codex] {
                for requested in [None, Some("default"), Some("unknown")] {
                    assert!(resolve(provider.clone(), requested, None, &catalog).is_err());
                }
                let id = format!("test-{}", provider.as_str());
                let mut foreign = catalog.clone();
                foreign.get_mut(&id).unwrap().home = Some("/synthetic/foreign/home".into());
                assert!(resolve(provider.clone(), Some(&id), None, &foreign).is_err());
                let home = overlay(provider.clone()).home.unwrap();
                let moved = home.with_extension("moved");
                std::fs::rename(&home, &moved).unwrap();
                symlink(&moved, &home).unwrap();
                assert!(resolve(provider.clone(), Some(&id), None, &catalog).is_err());
                std::fs::remove_file(&home).unwrap();
                std::fs::rename(&moved, &home).unwrap();
                assert!(resolve(provider, Some(&id), None, &catalog).is_ok());
            }
            assert!(resolve(ProviderKind::Antigravity, Some("test-agy"), None, &catalog).is_err());
            let instance = crate::config::test_instance::current().unwrap().unwrap();
            let org = instance.root.join("config/org.yaml");
            let saved = instance.root.join("saved-org.json");
            let foreign = instance.root.join("foreign-org.json");
            std::fs::copy(&org, &foreign).unwrap();
            std::fs::rename(&org, &saved).unwrap();
            symlink(&foreign, &org).unwrap();
            assert!(crate::services::org_catalog::read_auth_catalog_at(&org).is_err());
            assert!(queries::provider_auth_catalog().is_empty());
            assert!(queries::provider_auth_primary_profiles().is_empty());
            assert!(queries::list_profile_bindings().is_empty());
            std::fs::remove_file(&org).unwrap();
            std::fs::rename(&saved, &org).unwrap();
            assert_eq!(queries::provider_auth_catalog().len(), 2);

            let mut credential = Command::new("/bin/false");
            credential.env("MEMENTO_ACCESS_KEY", "synthetic-child");
            assert!(
                apply_overlay_to_command(&mut credential, &overlay(ProviderKind::Codex)).is_err()
            );
            let mut foreign = overlay(ProviderKind::Codex);
            foreign
                .env
                .insert("HOME".into(), "/synthetic/foreign/home".into());
            assert!(apply_overlay_to_command(&mut Command::new("/bin/false"), &foreign).is_err());
            assert!(overlay_shell_env_lines(&foreign).is_err());
        },
    );
}

#[test]
fn test_instance_provider_snapshot_survives_marker_removal_and_refuses_home_drift() {
    with_instance(
        concat!(
            module_path!(),
            "::test_instance_provider_snapshot_survives_marker_removal_and_refuses_home_drift"
        ),
        || {
            use crate::config::TestEnvVarGuard as Guard;
            let overlay = overlay(ProviderKind::Claude);
            assert_eq!(
                crate::services::platform::binary_resolver::prepared_runtime_path(),
                Some(std::ffi::OsStr::new(&std::env::var("PATH").unwrap()))
            );
            let _home = Guard::set_value_after_shared_test_env_lock(
                "HOME",
                std::ffi::OsStr::new("/synthetic/foreign/home"),
            );
            let _marker = Guard::remove_after_shared_test_env_lock("AGENTDESK_TEST_MANIFEST");
            assert!(crate::config::test_instance::requested());
            assert!(crate::services::platform::binary_resolver::prepared_runtime_path().is_none());
            assert!(crate::services::platform::merged_runtime_path().is_none());
            assert!(
                crate::services::platform::binary_resolver::runtime_command("/bin/false").is_err()
            );
            let mut command = Command::new("/bin/false");
            crate::services::platform::binary_resolver::apply_runtime_path(&mut command);
            assert_eq!(
                command
                    .get_envs()
                    .find(|(key, _)| *key == "PATH")
                    .unwrap()
                    .1,
                Some(std::ffi::OsStr::new(""))
            );
            assert!(resolve(ProviderKind::Claude, None, None, &HashMap::new()).is_err());
            assert!(apply_overlay_to_command(&mut Command::new("/bin/false"), &overlay).is_err());
            assert!(overlay_shell_env_lines(&overlay).is_err());
            assert!(crate::services::claude_tui::transcript_tail::default_claude_home().is_none());
            assert!(crate::services::codex_tui::rollout_tail::default_codex_home().is_none());
        },
    );
}

#[test]
fn test_instance_restart_discovery_reads_only_declared_provider_homes() {
    with_instance(
        concat!(
            module_path!(),
            "::test_instance_restart_discovery_reads_only_declared_provider_homes"
        ),
        || {
            use crate::services::claude_tui::transcript_tail::claude_transcript_path;
            use crate::services::codex_tui::rollout_tail::{
                find_rollout_by_session_id, find_rollout_by_session_id_under,
            };
            let instance = crate::config::test_instance::current().unwrap().unwrap();
            let session = "c48f4954-32b9-4d48-b2eb-bcf7eb2a35a1";
            let named = instance
                .root
                .join("home/.adk/profiles/codex/test-codex/sessions");
            let foreign = instance.root.join("home/.codex/sessions");
            for directory in [&named, &foreign] {
                std::fs::create_dir_all(directory).unwrap();
                std::fs::write(directory.join(format!("rollout-{session}.jsonl")), b"{}\n")
                    .unwrap();
            }
            assert_eq!(
                find_rollout_by_session_id(session),
                Some(named.join(format!("rollout-{session}.jsonl")))
            );
            assert!(find_rollout_by_session_id_under(&foreign, session).is_none());
            let owned = named.join(format!("rollout-{session}.jsonl"));
            let saved = instance.root.join("owned-rollout.jsonl");
            std::fs::rename(&owned, &saved).unwrap();
            std::os::unix::fs::symlink(foreign.join(format!("rollout-{session}.jsonl")), &owned)
                .unwrap();
            assert!(find_rollout_by_session_id(session).is_none());
            std::fs::remove_file(&owned).unwrap();
            std::fs::rename(&saved, &owned).unwrap();
            let nested = "00112233-4455-4677-8899-aabbccddeeff";
            std::fs::write(foreign.join(format!("rollout-{nested}.jsonl")), b"{}\n").unwrap();
            std::os::unix::fs::symlink(&foreign, named.join("foreign-date")).unwrap();
            assert!(find_rollout_by_session_id(nested).is_none());
            std::fs::remove_file(named.join("foreign-date")).unwrap();

            let claude = overlay(ProviderKind::Claude).home.unwrap();
            let transcript = claude_transcript_path(&instance.root, session, None).unwrap();
            std::fs::create_dir_all(transcript.parent().unwrap()).unwrap();
            std::fs::write(&transcript, b"{}\n").unwrap();
            assert!(transcript.starts_with(&claude));
            let saved = instance.root.join("owned-transcript.jsonl");
            std::fs::rename(&transcript, &saved).unwrap();
            std::os::unix::fs::symlink(&saved, &transcript).unwrap();
            assert!(claude_transcript_path(&instance.root, session, None).is_err());
            std::fs::remove_file(&transcript).unwrap();
            std::fs::rename(&saved, &transcript).unwrap();
            let project = transcript.parent().unwrap();
            let saved = instance.root.join("owned-project");
            std::fs::rename(project, &saved).unwrap();
            std::os::unix::fs::symlink(&saved, project).unwrap();
            assert!(claude_transcript_path(&instance.root, session, None).is_err());
            std::fs::remove_file(project).unwrap();
            std::fs::rename(&saved, project).unwrap();

            assert_eq!(
                claude_transcript_path(&instance.root, session, Some(&claude)).unwrap(),
                transcript
            );
            assert!(
                claude_transcript_path(
                    &instance.root,
                    session,
                    Some(&instance.root.join("home/.claude"))
                )
                .is_err()
            );
            let _foreign = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
                "CODEX_HOME",
                &foreign,
            );
            assert!(find_rollout_by_session_id(session).is_none());
        },
    );
}

pub fn fake_provider(root: &Path, provider: &str) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let binary = root.join("fixture-worktree/target/debug").join(provider);
    let argv = root.join(format!("{provider}.argv"));
    let version = if provider == "claude" {
        "2.1.0 (Claude Code)"
    } else {
        "codex-cli 0.160.0"
    };
    let body = format!(
        "#!/bin/bash\nif [ \"$1\" = --version ]; then echo '{version}'; exit 0; fi\nif [ \"$1 $2\" = 'resume --help' ]; then echo '--no-daemon --dangerously-bypass-hook-trust'; exit 0; fi\nprintf '%s\\n' \"$@\" > {}\nset -- native-capture\n{CAPTURE}\n",
        crate::services::process::shell_escape(&argv.to_string_lossy()),
    );
    std::fs::write(&binary, body).unwrap();
    std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o700)).unwrap();
    binary
}

#[test]
fn test_instance_claude_herdr_launch_and_resume_execute_declared_environment() {
    use crate::config::TestEnvVarGuard as Guard;
    use crate::services::claude::herdr_turn::prepare_herdr_for_login_test;
    use crate::services::tui_prompt_dedupe::binding_context::PreparedIncarnation;

    with_instance(
        concat!(
            module_path!(),
            "::test_instance_claude_herdr_launch_and_resume_execute_declared_environment"
        ),
        || {
            let instance = crate::config::test_instance::current().unwrap().unwrap();
            let root = &instance.root;
            let binary = fake_provider(root, "claude");
            let _binary =
                Guard::set_path_after_shared_test_env_lock("AGENTDESK_CLAUDE_PATH", &binary);
            let auth = overlay_shell_env_lines(&overlay(ProviderKind::Claude)).unwrap();
            let session = "00000000-0000-4000-8000-000000000052";
            for resume in [false, true] {
                let prepared = PreparedIncarnation::prepare_at(
                    "claude",
                    &format!("{}-claude-native-{resume}", instance.tmux.prefix),
                    Some(1),
                    Some(session),
                    resume,
                    None,
                )
                .unwrap();
                let launch = prepare_herdr_for_login_test(
                    &prepared,
                    root,
                    session,
                    None,
                    None,
                    "http://127.0.0.1:9".into(),
                    &auth,
                )
                .unwrap();
                let output = std::process::Command::new("/bin/bash")
                    .args(["-c", &launch.command])
                    .current_dir(launch.cwd)
                    .output()
                    .unwrap();
                assert_child_environment(output, root, "native-capture");
                let argv = std::fs::read_to_string(root.join("claude.argv")).unwrap();
                let flag = if resume { "--resume" } else { "--session-id" };
                assert!(
                    argv.lines()
                        .collect::<Vec<_>>()
                        .windows(2)
                        .any(|pair| pair == [flag, session])
                );
            }
        },
    );
}
