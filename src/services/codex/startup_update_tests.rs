use super::tui_session_launch::launch_policy::render_codex_tui_launch_script;
use super::*;

#[test]
fn tui_launch_disables_update_checks_and_requests_reasoning_summaries() {
    let args = codex_tui_option_args(&CodexLaunchOptions::new("prompt"));
    for setting in [
        "check_for_update_on_startup=false",
        "model_reasoning_summary=detailed",
    ] {
        assert!(args.windows(2).any(|pair| pair == ["-c", setting]));
    }
}

fn registered(cwd: &std::path::Path) -> crate::config_live_reload::TestLiveGuard {
    let guard = crate::config_live_reload::test_live_guard_after_shared_test_env_lock();
    let mut config = crate::config::Config::default();
    config.agents.push(
        serde_json::from_value(serde_json::json!({
            "id":"fixture","name":"Fixture","channels":{"codex":{"workspace":cwd}}
        }))
        .unwrap(),
    );
    crate::config_live_reload::install(config);
    guard
}

#[test]
fn managed_project_trust_is_exact_and_tui_only() {
    use crate::config::TestEnvVarGuard as Guard;
    let _lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
    let root = tempfile::tempdir().unwrap();
    let _root = Guard::set_path_after_shared_test_env_lock("AGENTDESK_ROOT_DIR", root.path());
    for tree in ["workspaces", "worktrees"] {
        let name = if cfg!(unix) {
            "project.with.dot \u{7f} '한글'"
        } else {
            "project.with.dot '한글'"
        };
        let cwd = root.path().join(tree).join(name);
        std::fs::create_dir_all(&cwd).unwrap();
        let _config = registered(&cwd);
        for resume in [None, Some("session-123")] {
            let options = CodexLaunchOptions::new("prompt")
                .with_cwd(cwd.to_str())
                .with_resume_session_id(resume);
            let args = codex_tui_option_args(&options);
            let value = args
                .windows(2)
                .find(|pair| pair[0] == "-c" && pair[1].starts_with("projects="))
                .expect("managed TUI launch must trust its exact cwd")[1]
                .clone();
            let doc: toml_edit::DocumentMut = value.parse().unwrap();
            let projects = doc["projects"].as_inline_table().unwrap();
            assert_eq!(projects.len(), 1);
            assert_eq!(
                projects[cwd.canonicalize().unwrap().to_str().unwrap()]
                    .as_inline_table()
                    .unwrap()["trust_level"]
                    .as_str(),
                Some("trusted")
            );
            assert!(
                !build_codex_exec_args(&options)
                    .iter()
                    .any(|arg| arg.starts_with("projects="))
            );
        }
    }
}

#[cfg(unix)]
#[test]
fn managed_project_trust_rejects_escapes_and_external_git_root() {
    use crate::config::TestEnvVarGuard as Guard;
    use std::os::unix::fs::symlink;
    let _lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
    let root = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let _root = Guard::set_path_after_shared_test_env_lock("AGENTDESK_ROOT_DIR", root.path());
    std::fs::create_dir(root.path().join("workspaces")).unwrap();
    symlink(outside.path(), root.path().join("workspaces/escape")).unwrap();
    symlink(outside.path(), root.path().join("worktrees")).unwrap();
    std::fs::create_dir_all(root.path().join("workspaces-local/project")).unwrap();
    std::fs::create_dir_all(root.path().join("workspaces/project")).unwrap();
    std::fs::create_dir(root.path().join(".git")).unwrap();
    for cwd in [
        outside.path().to_path_buf(),
        root.path().join("workspaces/escape"),
        root.path().join("worktrees"),
        root.path().join("workspaces-local/project"),
        root.path().join("workspaces/project"),
        root.path().join("workspaces/missing"),
    ] {
        let args = codex_tui_option_args(&CodexLaunchOptions::new("prompt").with_cwd(cwd.to_str()));
        assert!(
            !args.iter().any(|arg| arg.starts_with("projects=")),
            "{}",
            cwd.display()
        );
    }
}

#[cfg(unix)]
#[test]
fn managed_project_trust_roundtrips_through_launch_script_without_config_writes() {
    use crate::config::TestEnvVarGuard as Guard;
    use std::os::unix::fs::PermissionsExt;
    let _lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
    let root = tempfile::tempdir().unwrap();
    let _root = Guard::set_path_after_shared_test_env_lock("AGENTDESK_ROOT_DIR", root.path());
    let cwd = root.path().join("workspaces/project.with.dot '한글'");
    std::fs::create_dir_all(&cwd).unwrap();
    let _config = registered(&cwd);
    let fixture_codex_home = root.path().join("codex-home");
    std::fs::create_dir(&fixture_codex_home).unwrap();
    let _codex_home = Guard::set_path_after_shared_test_env_lock("CODEX_HOME", &fixture_codex_home);
    let config = fixture_codex_home.join("config.toml");
    let original_config =
        "model = \"fixture\"\n[projects.\"/external\"]\ntrust_level = \"untrusted\"\n";
    std::fs::write(&config, original_config).unwrap();
    let cli = root.path().join("stub-cli");
    std::fs::write(&cli, "#!/bin/sh\nprintf '%s\\0' \"$@\"\n").unwrap();
    std::fs::set_permissions(&cli, std::fs::Permissions::from_mode(0o755)).unwrap();
    for resume in [None, Some("native-session")] {
        let args = codex_tui_option_args(
            &CodexLaunchOptions::new("--literal 'prompt'")
                .with_cwd(cwd.to_str())
                .with_resume_session_id(resume),
        );
        let script = render_codex_tui_launch_script("", cli.to_str().unwrap(), &args);
        let output = std::process::Command::new("bash")
            .arg("-c")
            .arg(script)
            .output()
            .unwrap();
        assert!(output.status.success());
        let received: Vec<_> = output
            .stdout
            .split(|byte| *byte == 0)
            .filter(|arg| !arg.is_empty())
            .map(|arg| String::from_utf8(arg.to_vec()).unwrap())
            .collect();
        assert_eq!(received, args);
    }
    assert_eq!(std::fs::read_to_string(config).unwrap(), original_config);
}

#[cfg(unix)]
#[test]
fn project_trust_requires_registered_roots_or_their_git_worktrees() {
    let root = crate::config::TestRuntimeRootGuard::with_isolated_config();
    let repo = root.path().join("workspaces/registered");
    let nested = repo.join("foreign");
    let other = root.path().join("workspaces/other");
    let linked = root.path().join("alias");
    let worktree = root.path().join("linked worktree");
    let git = |args: &[&str]| {
        assert!(
            crate::services::git::git_command()
                .current_dir(root.path())
                .args(args)
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .output()
                .unwrap()
                .status
                .success()
        );
    };
    git(&["init", repo.to_str().unwrap()]);
    git(&[
        "-C",
        repo.to_str().unwrap(),
        "-c",
        "user.name=Fixture",
        "-c",
        "user.email=test@example.org",
        "commit",
        "--allow-empty",
        "-m",
        "fixture",
    ]);
    git(&[
        "-C",
        repo.to_str().unwrap(),
        "worktree",
        "add",
        "--detach",
        worktree.to_str().unwrap(),
    ]);
    git(&["init", nested.to_str().unwrap()]);
    git(&["init", other.to_str().unwrap()]);
    std::os::unix::fs::symlink(&repo, &linked).unwrap();
    let _config = registered(&repo);
    for (cwd, expected) in [
        (&repo, true),
        (&linked, true),
        (&worktree, true),
        (&nested, false),
        (&other, false),
    ] {
        let args = codex_tui_option_args(&CodexLaunchOptions::new("prompt").with_cwd(cwd.to_str()));
        let mut agy = crate::services::agy_acp::Launch {
            program: "agy".into(),
            resolution: None,
            args: vec![],
            cwd: cwd.clone(),
            env: vec![],
            unset_env: vec![],
        };
        agy.on_screen(None, &(None, None));
        agy.prepare_workspace(&crate::domain::provider::ProviderKind::Antigravity);
        let inline = agy
            .args
            .windows(2)
            .find(|pair| pair[0] == "--settings")
            .map(|pair| serde_json::from_str::<serde_json::Value>(&pair[1]).unwrap());
        assert_eq!(
            inline,
            expected
                .then(|| serde_json::json!({"trustedWorkspaces":[cwd.canonicalize().unwrap()]}))
        );
        let settings = args.iter().find(|arg| arg.starts_with("projects="));
        assert_eq!(settings.is_some(), expected, "{}", cwd.display());
        if let Some(value) = settings {
            let doc: toml_edit::DocumentMut = value.parse().unwrap();
            assert_eq!(
                doc["projects"][cwd.canonicalize().unwrap().to_str().unwrap()]["trust_level"]
                    .as_str(),
                Some("trusted")
            );
        }
    }
}
