use super::super::{prepare_claude_herdr_launch, prepared};
use super::*;
use crate::config::TestEnvVarGuard as Guard;
use crate::services::tui_prompt_dedupe::binding_context::{PreparedIncarnation, tests};
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};

const ID: &str = "11111111-1111-4111-8111-111111111111";

fn load(file: &Path) -> Value {
    serde_json::from_slice(&std::fs::read(file).unwrap()).unwrap()
}

#[test]
fn both_hosts_record_trust_before_an_approved_launch() {
    let _env_lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
    let _lock = crate::services::tui_prompt_dedupe::TEST_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let (root, _env) = tests::fixture_after_shared_test_env_lock();
    let home = root.path().canonicalize().unwrap();
    let claude = home.join("claude");
    std::fs::write(&claude, "#!/bin/sh\necho '2.1.354 (Claude Code)'\n").unwrap();
    std::fs::set_permissions(&claude, std::fs::Permissions::from_mode(0o700)).unwrap();
    let _bin = Guard::set_path_after_shared_test_env_lock("AGENTDESK_CLAUDE_PATH", &claude);
    let _home = Guard::set_path_after_shared_test_env_lock("HOME", &home);
    let _config = Guard::set_path_after_shared_test_env_lock("CLAUDE_CONFIG_DIR", &home);
    let account = home.join("account");
    std::fs::create_dir(&account).unwrap();
    for (claude_home, dir) in [(None, &home), (Some(account.as_path()), &account)] {
        let file = dir.join(CONFIG);
        std::fs::write(&file, json!({"oauthAccount": {"id": 1}}).to_string()).unwrap();
        let [tmux, herdr] = ["tmux", "herdr"].map(|host| {
            let cwd = dir.join("worktrees").join(host);
            std::fs::create_dir_all(&cwd).unwrap();
            cwd
        });
        prepared::prepare(
            prepared::Prepare {
                tmux_session_name: "AgentDesk-claude-trust",
                working_dir_path: &tmux,
                resolved_session_id: ID,
                system_prompt: None,
                launch: Default::default(),
                hook_endpoint: "http://127.0.0.1:1".into(),
                resume: false,
                auth_env_lines: "",
                claude_home,
                channel_id: None,
            },
            &mut None,
            || {},
        )
        .unwrap();
        let incarnation = PreparedIncarnation::prepare(
            "claude",
            "AgentDesk-claude-trust-herdr",
            None,
            Some(ID),
            false,
        )
        .unwrap();
        prepare_claude_herdr_launch(
            &incarnation,
            &herdr,
            (ID, None),
            None,
            (None, None),
            "http://127.0.0.1:1".into(),
            ("", claude_home),
        )
        .unwrap();
        let config = load(&file);
        assert_eq!(config["oauthAccount"]["id"], 1);
        for cwd in [tmux, herdr] {
            assert_eq!(
                config["projects"][cwd.to_str().unwrap()][ACCEPTED],
                true,
                "{}",
                cwd.display()
            );
        }
    }
}

#[test]
fn concurrent_config_writers_lose_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join(CONFIG);
    std::fs::write(&file, r#"{"mcpServers":{},"projects":{"/old":{"a":1}}}"#).unwrap();
    std::thread::scope(|scope| {
        for writer in 0..4 {
            let file = &file;
            scope.spawn(move || {
                for turn in 0..10 {
                    record(
                        file,
                        &format!("/work/{writer}-{turn}"),
                        Duration::from_secs(60),
                    )
                    .unwrap();
                }
            });
            scope.spawn(move || {
                for turn in 0..10 {
                    let _lock = ConfigLock::acquire(file, Duration::from_secs(60)).unwrap();
                    let mut config = load(file);
                    config["mcpServers"][format!("{writer}-{turn}")] = json!({});
                    let next = file.with_file_name(format!("claude-{writer}"));
                    std::fs::write(&next, config.to_string()).unwrap();
                    std::fs::rename(next, file).unwrap();
                }
            });
        }
    });
    let config = load(&file);
    assert_eq!(config["projects"]["/old"]["a"], 1);
    assert_eq!(config["projects"].as_object().unwrap().len(), 41);
    assert_eq!(config["mcpServers"].as_object().unwrap().len(), 40);
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
}

#[test]
fn config_alias_respects_the_target_lock() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("profile.json");
    let alias = dir.path().join("account").join(CONFIG);
    std::fs::create_dir(alias.parent().unwrap()).unwrap();
    std::fs::write(&target, "{}").unwrap();
    symlink(&target, &alias).unwrap();
    std::fs::create_dir(dir.path().join("profile.json.lock")).unwrap();
    assert!(record(&alias, "/work", Duration::ZERO).is_err());
    assert_eq!(load(&target), json!({}));
}

#[test]
fn credentials_only_account_gets_private_workspace_trust() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join(CONFIG);
    std::fs::write(dir.path().join(".credentials.json"), "{}").unwrap();
    record(&file, "/work", Duration::ZERO).unwrap();
    assert_eq!(load(&file)["projects"]["/work"][ACCEPTED], true);
    assert_eq!(std::fs::metadata(&file).unwrap().mode() & 0o777, 0o600);
}

#[test]
fn a_refused_record_leaves_the_config_as_it_was() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join(CONFIG);
    for body in [
        "{",
        "[]",
        r#"{"projects":[]}"#,
        r#"{"projects":{"/work":1}}"#,
    ] {
        std::fs::write(&file, body).unwrap();
        assert!(record(&file, "/work", Duration::ZERO).is_err(), "{body}");
        assert_eq!(std::fs::read_to_string(&file).unwrap(), body);
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }
    std::fs::write(&file, "{}").unwrap();
    let held = ConfigLock::acquire(&file, Duration::ZERO).unwrap();
    assert!(record(&file, "/work", Duration::ZERO).is_err());
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "{}");
    assert!(held.0.is_dir());
}

#[test]
fn a_record_keeps_the_link_and_mode_and_skips_a_trusted_folder() {
    let dir = tempfile::tempdir().unwrap();
    let (file, real) = (dir.path().join(CONFIG), dir.path().join("real.json"));
    std::fs::write(&real, "{}").unwrap();
    std::fs::set_permissions(&real, std::fs::Permissions::from_mode(0o600)).unwrap();
    symlink(&real, &file).unwrap();
    assert!(record(&file, "/work", Duration::ZERO).unwrap());
    let written = std::fs::metadata(&real).unwrap();
    assert!(file.is_symlink());
    assert_eq!(written.mode() & 0o777, 0o600);
    for key in ["/work", "/work/child"] {
        assert!(!record(&file, key, Duration::ZERO).unwrap());
    }
    assert_eq!(std::fs::metadata(&real).unwrap().ino(), written.ino());
}

#[test]
fn only_a_resolved_folder_below_home_is_approved() {
    let root = tempfile::tempdir().unwrap();
    let root = root.path().canonicalize().unwrap();
    let (home, outside) = (root.join("home"), root.join("home2"));
    let work = home.join("work");
    std::fs::create_dir_all(&work).unwrap();
    std::fs::create_dir(&outside).unwrap();
    symlink(&outside, home.join("escape")).unwrap();
    symlink(&work, root.join("link")).unwrap();
    let work_key = work.to_str().map(str::to_string);
    assert_eq!(approved_key(&work, &home), work_key);
    assert_eq!(approved_key(&root.join("link"), &home), work_key);
    for refused in [
        Path::new("/"),
        &home,
        &outside,
        &home.join("escape"),
        &home.join("missing"),
    ] {
        assert_eq!(approved_key(refused, &home), None, "{}", refused.display());
    }
}
