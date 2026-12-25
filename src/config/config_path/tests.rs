use super::*;
use std::path::{Path, PathBuf};

fn write_config(path: &Path, port: u16) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let mut config = Config::default();
    config.server.port = port;
    crate::config::save_to_path(path, &config).unwrap();
}

fn write_broken(path: &Path) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, "agents: [\n").unwrap();
}

#[test]
fn roots_are_searched_runtime_root_then_cwd_then_release() {
    let dir = tempfile::tempdir().unwrap();
    let (root, cwd, home) = (
        dir.path().join("r"),
        dir.path().join("c"),
        dir.path().join("h"),
    );
    let release = home.join(".adk").join("release");
    let resolve = || {
        resolve_with(
            None,
            Some(root.clone()),
            Some(cwd.clone()),
            Some(home.clone()),
        )
    };

    assert_eq!(resolve(), config_file_path(&root));
    write_config(&release.join("agentdesk.yaml"), 3);
    write_config(&root.join("agentdesk.yaml"), 1);
    assert_eq!(resolve(), config_file_path(&root));
    write_config(&config_file_path(&release), 3);
    assert_eq!(resolve(), config_file_path(&release));
    write_config(&config_file_path(&cwd), 2);
    assert_eq!(resolve(), config_file_path(&cwd));
    assert_eq!(
        resolve_with(None, None, Some(cwd.clone()), Some(home.clone())),
        config_file_path(&cwd)
    );
    std::fs::create_dir_all(root.join("config")).unwrap();
    assert_eq!(resolve(), config_file_path(&cwd));
    write_config(&config_file_path(&root), 4);
    assert_eq!(resolve(), config_file_path(&root));
    assert_eq!(
        resolve_with(None, None, None, None),
        PathBuf::from("config").join("agentdesk.yaml")
    );
}

#[test]
fn broken_canonical_file_is_an_error_not_a_legacy_fallback() {
    let root = tempfile::tempdir().unwrap();
    write_broken(&config_file_path(root.path()));
    write_config(&root.path().join("agentdesk.yaml"), 2);

    let path = config_path_in(root.path());

    assert_eq!(path, config_file_path(root.path()));
    assert!(load_config_file(&path).is_err());
    assert!(
        load_config_file(&root.path().join("absent.yaml"))
            .unwrap()
            .is_none()
    );

    let _lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
    let _root = set_env("AGENTDESK_ROOT_DIR", Some(root.path().as_os_str()));
    let _explicit = set_env(EXPLICIT_ENV, None);
    assert!(load_runtime_config_file().is_none());
}

#[test]
fn env_path_is_used_for_the_runtime_root_only() {
    let dir = tempfile::tempdir().unwrap();
    let (root, other) = (dir.path().join("root"), dir.path().join("other"));
    write_config(&config_file_path(&root), 1);
    write_config(&config_file_path(&other), 3);
    let explicit = dir.path().join("config.yaml");
    write_config(&explicit, 2);

    let _lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
    let _root = set_env("AGENTDESK_ROOT_DIR", Some(root.as_os_str()));
    let selected = set_env(EXPLICIT_ENV, Some(explicit.as_os_str()));

    let (config, path) = load_runtime_config_file().unwrap();
    assert_eq!((config.server.port, path), (2, explicit.clone()));
    assert_eq!(resolved_config_path(), explicit);
    assert_eq!(config_path_in(&other), config_file_path(&other));

    let missing = root.join("agentdesk.yaml");
    drop(selected);
    let _explicit = set_env(EXPLICIT_ENV, Some(missing.as_os_str()));
    assert_eq!(resolved_config_path(), missing);
    assert!(load_runtime_config_file().is_none());
}

#[test]
fn test_builds_never_resolve_the_home_release_config() {
    let dir = tempfile::tempdir().unwrap();
    let (home, root) = (dir.path().join("home"), dir.path().join("root"));
    let release = home.join(".adk").join("release");
    write_config(&config_file_path(&release), 1);

    let _lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
    let _home = set_env("HOME", Some(home.as_os_str()));
    let _root = set_env("AGENTDESK_ROOT_DIR", Some(root.as_os_str()));
    let _explicit = set_env(EXPLICIT_ENV, None);

    assert_eq!(resolved_config_path(), config_file_path(&root));
}

#[test]
fn injected_home_policy_preserves_production_and_isolated_resolution() {
    use crate::config::runtime_root_guard;

    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    let release = home.join(".adk").join("release");
    let empty = dir.path().join("empty");
    std::fs::create_dir(&empty).unwrap();
    write_config(&config_file_path(&release), 1);

    let _lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
    let _home = set_env("HOME", Some(home.as_os_str()));
    let _explicit = set_env(EXPLICIT_ENV, None);
    let temporary = std::sync::OnceLock::new();
    let production = HomePolicy::new(false, false);
    let isolated = HomePolicy::new(true, false);
    let child = HomePolicy::new(false, true);
    let fake_home = || Some(home.clone());
    let root = |policy| runtime_root_guard::resolve_with_policy(policy, fake_home, &temporary);
    let config = |policy| resolve_with_policy(policy, fake_home, Some(empty.clone()), None);
    for value in [None, Some(""), Some(" \t ")] {
        let _root = set_env("AGENTDESK_ROOT_DIR", value.map(std::ffi::OsStr::new));
        assert_eq!(root(production), Some(release.clone()));
        assert_eq!(config(production), config_file_path(&release));
        let temp = root(isolated).unwrap();
        assert!(temp.starts_with(std::env::temp_dir()));
        assert!(!temp.starts_with(&release));
        assert_eq!(config(isolated), config_file_path(&empty));
        assert_eq!(root(child), Some(temp));
        assert_eq!(config(child), config_file_path(&release));
    }

    assert_eq!(
        resolve_with_policy(isolated, || panic!(), Some(empty.clone()), None),
        config_file_path(&empty)
    );
    let explicit = format!("  {}  ", empty.display());
    for policy in [production, isolated, child] {
        let _root = set_env("AGENTDESK_ROOT_DIR", Some(explicit.as_ref()));
        let selected = runtime_root_guard::resolve_with_policy(policy, || panic!(), &temporary);
        assert_eq!(selected, Some(empty.clone()));
    }
    let _root = set_env("AGENTDESK_ROOT_DIR", None);
    assert_eq!(
        runtime_root_guard::resolve_with_policy(production, || None, &temporary),
        None
    );
    for policy in [production, isolated] {
        assert_eq!(
            resolve_with_policy(policy, || None, Some(empty.clone()), None),
            config_file_path(&empty)
        );
    }
}

/// Sets or removes one variable while the caller holds the shared env lock.
fn set_env(key: &'static str, value: Option<&std::ffi::OsStr>) -> crate::config::TestEnvVarGuard {
    let guard = crate::config::TestEnvVarGuard::capture_after_shared_test_env_lock(key);
    match value {
        Some(value) => unsafe { std::env::set_var(key, value) },
        None => unsafe { std::env::remove_var(key) },
    }
    guard
}
