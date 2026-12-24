use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::{Value, json};

use super::super::prepare_claude_herdr_launch;
use crate::config::TestEnvVarGuard as Guard;
use crate::services::tui_prompt_dedupe::binding_context::{PreparedIncarnation, tests};

const ID: &str = "11111111-1111-4111-8111-111111111111";

fn load(file: &Path) -> Value {
    serde_json::from_slice(&std::fs::read(file).unwrap()).unwrap()
}

fn git(cwd: &Path, args: &[&str]) {
    let output = Command::new("git")
        .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
        .args(args)
        .current_dir(cwd)
        .output()
        .unwrap();
    assert!(output.status.success(), "{args:?}: {output:?}");
}

fn repository(path: &Path) {
    git(path, &["init", "-q"]);
    git(path, &["commit", "-q", "--allow-empty", "-m", "base"]);
}

fn worktree(repo: &Path, path: PathBuf) -> PathBuf {
    git(
        repo,
        &["worktree", "add", "-q", "--detach", path.to_str().unwrap()],
    );
    path
}

fn launch(cwd: &Path, claude_home: Option<&Path>) {
    let prepared =
        PreparedIncarnation::prepare("claude", "AgentDesk-claude-trust", None, Some(ID), false)
            .unwrap();
    prepare_claude_herdr_launch(
        &prepared,
        cwd,
        (ID, None),
        None,
        (None, None, None),
        "http://127.0.0.1:1".into(),
        ("", claude_home),
    )
    .unwrap();
}

#[test]
fn a_launch_trusts_only_registered_workspaces_and_keeps_other_settings() {
    crate::config::snapshot_reader_support::isolated(check_launch_trust);
}

fn check_launch_trust() {
    let _env_lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
    let _lock = crate::services::tui_prompt_dedupe::TEST_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let (root, _env) = tests::fixture_after_shared_test_env_lock();
    let root = root.path().canonicalize().unwrap();
    let (home, outside) = (root.join("home"), root.join("home2"));
    let folder = |path: PathBuf| {
        std::fs::create_dir_all(&path).unwrap();
        path
    };
    let plain = folder(home.join("plain"));
    let repo = folder(home.join("repo"));
    let unregistered = folder(home.join("unregistered"));
    let foreign = folder(outside.join("foreign"));
    for path in [&repo, &unregistered, &foreign] {
        repository(path);
    }
    let thread = worktree(&repo, home.join("worktrees/thread"));
    let foreign_thread = worktree(&foreign, home.join("foreign-thread"));
    let outside_thread = worktree(&repo, outside.join("thread"));
    let escape = home.join("escape");
    symlink(&foreign, &escape).unwrap();
    let channels: Vec<_> = [&plain, &repo, &foreign, &escape, &foreign_thread, &home]
        .iter()
        .enumerate()
        .map(|(at, path)| {
            json!({"id": format!("agent-{at}"), "name": "Agent",
                "channels": {"claude": {"id": format!("7600{at}"), "workspace": path}}})
        })
        .collect();
    std::fs::write(
        root.join("config.yaml"),
        json!({"server": {}, "agents": channels}).to_string(),
    )
    .unwrap();
    let claude = root.join("claude");
    std::fs::write(&claude, "#!/bin/sh\necho '2.1.357 (Claude Code)'\n").unwrap();
    std::fs::set_permissions(&claude, std::fs::Permissions::from_mode(0o700)).unwrap();
    let _bin = Guard::set_path_after_shared_test_env_lock("AGENTDESK_CLAUDE_PATH", &claude);
    let _home = Guard::set_path_after_shared_test_env_lock("HOME", &home);
    let _config = Guard::set_path_after_shared_test_env_lock("CLAUDE_CONFIG_DIR", &home);
    let account = folder(root.join("account"));

    for (claude_home, dir) in [(None, &home), (Some(account.as_path()), &account)] {
        let file = dir.join(".claude.json");
        let original = json!({
            "oauthAccount": {"id": 1},
            "mcpServers": {"kept": {"command": "true"}},
            "projects": {
                "/other": {"hasTrustDialogAccepted": false},
                plain.to_str().unwrap(): {"hasTrustDialogAccepted": false, "allowedTools": ["Bash"]}
            }
        });
        std::fs::write(&file, original.to_string()).unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();
        for refused in [
            &unregistered,
            &foreign,
            &escape,
            &foreign_thread,
            &outside_thread,
            &home,
        ] {
            launch(refused, claude_home);
            assert_eq!(load(&file), original, "{}", refused.display());
        }
        let mut expected = original;
        for (cwd, workspace) in [(&plain, &plain), (&thread, &repo)] {
            launch(cwd, claude_home);
            expected["projects"][workspace.to_str().unwrap()]["hasTrustDialogAccepted"] =
                true.into();
            assert_eq!(load(&file), expected, "{}", cwd.display());
        }
        let mode = std::fs::metadata(&file).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        assert!(!dir.join(".claude.json.lock").exists());
    }
}
