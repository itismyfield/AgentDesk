#[path = "../test_env_panic_probe.rs"]
pub mod panic_probe;

#[cfg(any(test, feature = "test-support"))]
pub fn shared_test_env_lock() -> &'static std::sync::Mutex<()> {
    crate::db::postgres::assert_test_lifecycle_lock_not_held_before_env_lock();
    static LOCK: std::sync::OnceLock<std::sync::Mutex<()>> = std::sync::OnceLock::new();
    LOCK.get_or_init(|| std::sync::Mutex::new(()))
}

#[cfg(any(test, feature = "test-support"))]
pub mod test_env_lock {

    thread_local! {
        static SHARED_TEST_ENV_LOCK_HELD: std::cell::Cell<bool> =
            const { std::cell::Cell::new(false) };
    }

    pub struct SharedTestEnvLockGuard {
        _lock: std::sync::MutexGuard<'static, ()>,
    }

    impl Drop for SharedTestEnvLockGuard {
        fn drop(&mut self) {
            crate::test_support::lock_holder::ENV_LOCK.release();
            SHARED_TEST_ENV_LOCK_HELD.with(|held| held.set(false));
        }
    }

    pub fn assert_shared_test_env_lock_held() {
        let held = SHARED_TEST_ENV_LOCK_HELD.with(|held| held.get());
        assert!(
            held,
            "an *_after_shared_test_env_lock helper needs acquire_shared_test_env_lock first"
        );
    }

    #[track_caller]
    pub fn acquire_shared_test_env_lock() -> SharedTestEnvLockGuard {
        let mutex = super::shared_test_env_lock();
        SHARED_TEST_ENV_LOCK_HELD.with(|held| {
            if held.get() {
                panic!("shared_test_env_lock re-entry detected before mutex acquisition");
            }
            held.set(true);
        });
        let lock = crate::test_support::lock_holder::ENV_LOCK
            .hold(|| mutex.lock().unwrap_or_else(|poison| poison.into_inner()));
        SharedTestEnvLockGuard { _lock: lock }
    }
}

pub struct TestEnvVarGuard {
    _lock: Option<test_env_lock::SharedTestEnvLockGuard>,
    key: &'static str,
    previous: Option<std::ffi::OsString>,
}

impl TestEnvVarGuard {
    #[track_caller]
    pub fn set_path(key: &'static str, value: &std::path::Path) -> Self {
        Self::set_path_with_lock(
            key,
            value,
            Some(test_env_lock::acquire_shared_test_env_lock()),
        )
    }

    fn set_path_with_lock(
        key: &'static str,
        value: &std::path::Path,
        lock: Option<test_env_lock::SharedTestEnvLockGuard>,
    ) -> Self {
        let previous = std::env::var_os(key);
        unsafe { std::env::set_var(key, value) };
        Self {
            _lock: lock,
            key,
            previous,
        }
    }

    pub fn set_path_after_shared_test_env_lock(key: &'static str, value: &std::path::Path) -> Self {
        Self::set_value_after_shared_test_env_lock(key, value.as_os_str())
    }

    pub fn remove_after_shared_test_env_lock(key: &'static str) -> Self {
        let guard = Self::capture_after_shared_test_env_lock(key);
        unsafe { std::env::remove_var(key) };
        guard
    }

    pub fn set_value_after_shared_test_env_lock(
        key: &'static str,
        value: &std::ffi::OsStr,
    ) -> Self {
        let guard = Self::capture_after_shared_test_env_lock(key);
        unsafe { std::env::set_var(key, value) };
        guard
    }

    #[cfg(unix)]
    pub fn prepend_path_after_shared_test_env_lock(dir: &std::path::Path) -> Self {
        let inherited = std::env::var_os("PATH").unwrap_or_default();
        let paths = std::iter::once(dir.to_path_buf()).chain(std::env::split_paths(&inherited));
        let joined = std::env::join_paths(paths).expect("join PATH");
        Self::set_value_after_shared_test_env_lock("PATH", &joined)
    }

    pub fn capture_after_shared_test_env_lock(key: &'static str) -> Self {
        Self {
            _lock: None,
            key,
            previous: std::env::var_os(key),
        }
    }
}

impl Drop for TestEnvVarGuard {
    fn drop(&mut self) {
        match self.previous.take() {
            Some(value) => unsafe { std::env::set_var(self.key, value) },
            None => unsafe { std::env::remove_var(self.key) },
        }
    }
}

pub(super) fn runtime_root_process_isolated() -> bool {
    let mut args = std::env::args_os().skip(1);
    let (mut exact, mut serial, mut filters) = (false, false, 0);
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("--exact") => exact = true,
            Some("--test-threads=1") if !serial => serial = true,
            Some("--test-threads") if !serial => {
                if args.next().as_deref() != Some(std::ffi::OsStr::new("1")) {
                    return false;
                }
                serial = true;
            }
            Some(
                "--nocapture" | "--no-capture" | "--ignored" | "--include-ignored" | "--quiet"
                | "-q" | "--show-output",
            ) => {}
            Some("--skip" | "--format" | "--color" | "--logfile") => {
                if args.next().is_none() {
                    return false;
                }
            }
            Some(value) if !value.starts_with('-') => filters += 1,
            _ => return false,
        }
    }
    serial || (exact && filters == 1)
}

#[track_caller]
pub fn set_agentdesk_root_for_test(path: &std::path::Path) -> TestEnvVarGuard {
    let lock = (!runtime_root_process_isolated()).then(test_env_lock::acquire_shared_test_env_lock);
    TestEnvVarGuard::set_path_with_lock("AGENTDESK_ROOT_DIR", path, lock)
}

pub fn kept_test_tmpdir(label: &str) -> std::path::PathBuf {
    tempfile::Builder::new()
        .prefix(&format!("adk-{label}-"))
        .tempdir()
        .expect("fixture TMPDIR")
        .keep()
}

#[cfg(test)]
pub(crate) fn tempdir_outside_workspace() -> tempfile::TempDir {
    [
        Some(std::env::temp_dir()),
        #[cfg(unix)]
        Some("/var/tmp".into()),
        dirs::home_dir(),
    ]
    .into_iter()
    .flatten()
    .filter_map(|base| base.canonicalize().ok())
    .filter(|base| {
        !base
            .ancestors()
            .any(|dir| dir.ends_with("workspaces") || dir.join(".git").exists())
    })
    .find_map(|base| tempfile::tempdir_in(base).ok())
    .expect("writable test directory outside Git repositories and managed workspaces")
}

pub struct TestRuntimeRootGuard {
    _config: Option<TestEnvVarGuard>,
    _env: TestEnvVarGuard,
    _root: tempfile::TempDir,
}

impl Default for TestRuntimeRootGuard {
    fn default() -> Self {
        Self::new()
    }
}

impl TestRuntimeRootGuard {
    pub fn path(&self) -> &std::path::Path {
        self._root.path()
    }

    pub fn set_value(&self, key: &'static str, value: &str) -> TestEnvVarGuard {
        test_env_lock::assert_shared_test_env_lock_held();
        TestEnvVarGuard::set_value_after_shared_test_env_lock(key, value.as_ref())
    }

    pub fn with_isolated_config() -> Self {
        let mut guard = Self::with_env_lock();
        guard._config = Some(TestEnvVarGuard::remove_after_shared_test_env_lock(
            "AGENTDESK_CONFIG",
        ));
        guard
    }

    #[track_caller]
    pub fn new() -> Self {
        let root = tempfile::tempdir().expect("runtime root");
        let env = set_agentdesk_root_for_test(root.path());
        Self::from_root(root, env)
    }

    #[track_caller]
    pub fn with_env_lock() -> Self {
        let lock = test_env_lock::acquire_shared_test_env_lock();
        let root = tempfile::tempdir().expect("runtime root");
        let env =
            TestEnvVarGuard::set_path_with_lock("AGENTDESK_ROOT_DIR", root.path(), Some(lock));
        Self::from_root(root, env)
    }

    fn from_root(root: tempfile::TempDir, env: TestEnvVarGuard) -> Self {
        Self {
            _config: None,
            _env: env,
            _root: root,
        }
    }
}

#[cfg(any(test, feature = "test-support"))]
pub struct PinnedRuntimeHost {
    pub root: tempfile::TempDir,
    pub claude_home: tempfile::TempDir,
    pub codex_home: tempfile::TempDir,
    _guards: Option<[TestEnvVarGuard; 3]>,
    _env_lock: super::test_env_lock::SharedTestEnvLockGuard,
}

#[cfg(any(test, feature = "test-support"))]
#[track_caller]
pub fn pin_runtime_host_for_test() -> PinnedRuntimeHost {
    pin_runtime_host_with_lock(super::test_env_lock::acquire_shared_test_env_lock())
}

#[track_caller]
pub fn pin_runtime_host_with_lock(
    env_lock: test_env_lock::SharedTestEnvLockGuard,
) -> PinnedRuntimeHost {
    let mut host = PinnedRuntimeHost {
        root: tempfile::tempdir().expect("tempdir"),
        claude_home: tempfile::tempdir().expect("tempdir"),
        codex_home: tempfile::tempdir().expect("tempdir"),
        _guards: None,
        _env_lock: env_lock,
    };
    host._guards = Some([
        TestEnvVarGuard::set_path_after_shared_test_env_lock(
            "AGENTDESK_ROOT_DIR",
            host.root.path(),
        ),
        TestEnvVarGuard::set_path_after_shared_test_env_lock(
            "CLAUDE_CONFIG_DIR",
            host.claude_home.path(),
        ),
        TestEnvVarGuard::set_path_after_shared_test_env_lock("CODEX_HOME", host.codex_home.path()),
    ]);
    host
}

pub fn assert_test_config_write_within_root(root: &std::path::Path, path: &std::path::Path) {
    assert!(
        !path
            .components()
            .any(|part| part == std::path::Component::ParentDir),
        "test config write must not traverse parent directories"
    );
    let existing = path
        .ancestors()
        .find(|candidate| match std::fs::symlink_metadata(candidate) {
            Ok(_) => true,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
            Err(error) => panic!("cannot inspect test config write target: {error}"),
        })
        .expect("test config write has an existing ancestor");
    let resolved = existing.canonicalize().expect("resolve test config target");
    let root = root.canonicalize().expect("resolve test root");
    assert!(
        resolved.starts_with(root),
        "test config write must stay inside its temporary root"
    );
}

pub fn write_bindings_for_test(root: &std::path::Path, agents: serde_json::Value) {
    let mut config = crate::config::Config::default();
    config.agents = serde_json::from_value(agents).expect("test agent bindings");
    let path = crate::config::config_path::config_path_in(root);
    assert_test_config_write_within_root(root, &path);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, serde_yaml::to_string(&config).unwrap()).unwrap();
}

#[cfg(test)]
fn probe_root_config_isolation(prior_present: bool, owning: bool) {
    panic_probe::assert_restores_on_return_and_panic(
        &["AGENTDESK_ROOT_DIR", "AGENTDESK_CONFIG"],
        prior_present,
        || {
            let checkpoint = |path: &std::path::Path| {
                panic_probe::checkpoint_values(&[
                    ("AGENTDESK_ROOT_DIR", Some(path.as_os_str())),
                    ("AGENTDESK_CONFIG", None),
                ]);
            };
            if owning {
                let root = TestRuntimeRootGuard::with_isolated_config();
                checkpoint(root.path());
            } else {
                let _lock = test_env_lock::acquire_shared_test_env_lock();
                let root = tempfile::tempdir().unwrap();
                let _env = TestEnvVarGuard::set_path_after_shared_test_env_lock(
                    "AGENTDESK_ROOT_DIR",
                    root.path(),
                );
                let _config =
                    TestEnvVarGuard::remove_after_shared_test_env_lock("AGENTDESK_CONFIG");
                checkpoint(root.path());
            }
        },
    );
}

#[test]
fn root_guard_restores_present_config_on_return_and_panic() {
    probe_root_config_isolation(true, true);
}

#[test]
fn borrowed_root_guard_restores_present_config_on_return_and_panic() {
    probe_root_config_isolation(true, false);
}
