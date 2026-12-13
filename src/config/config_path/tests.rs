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
    write_config(&legacy_config_file_path(&release), 3);
    assert_eq!(resolve(), legacy_config_file_path(&release));
    write_config(&config_file_path(&cwd), 2);
    assert_eq!(resolve(), config_file_path(&cwd));
    assert_eq!(
        resolve_with(None, None, Some(cwd.clone()), Some(home.clone())),
        config_file_path(&cwd)
    );
    std::fs::create_dir_all(root.join("config")).unwrap();
    assert_eq!(resolve(), config_file_path(&cwd));
    write_config(&legacy_config_file_path(&root), 1);
    assert_eq!(resolve(), legacy_config_file_path(&root));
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
    write_config(&legacy_config_file_path(root.path()), 2);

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
    let explicit = dir.path().join("explicit.yaml");
    write_config(&explicit, 2);

    let _lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
    let _root = set_env("AGENTDESK_ROOT_DIR", Some(root.as_os_str()));
    let _explicit = set_env(EXPLICIT_ENV, Some(explicit.as_os_str()));

    let (config, path) = load_runtime_config_file().unwrap();
    assert_eq!((config.server.port, path), (2, explicit.clone()));
    assert_eq!(resolved_config_path(), explicit);
    assert_eq!(config_path_in(&other), config_file_path(&other));
}

#[test]
fn test_builds_never_resolve_the_home_release_config() {
    let dir = tempfile::tempdir().unwrap();
    let (home, root) = (dir.path().join("home"), dir.path().join("root"));
    let release = home.join(".adk").join("release");
    write_config(&config_file_path(&release), 1);
    write_config(&legacy_config_file_path(&release), 2);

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
    let _root = set_env("AGENTDESK_ROOT_DIR", None);
    let fake_home = || Some(home.clone());
    let root = runtime_root_guard::resolve(fake_home);
    let path = {
        let _root = set_env("AGENTDESK_ROOT_DIR", Some(empty.as_os_str()));
        resolved_config_path()
    };
    assert_eq!(
        (root, path),
        (Some(release.clone()), config_file_path(&release))
    );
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
