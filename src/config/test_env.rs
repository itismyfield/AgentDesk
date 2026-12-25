/// Child-process probe proving a test fixture restores the environment on return and unwind.
#[path = "../test_env_panic_probe.rs"]
pub mod panic_probe;
pub mod teardown_probe;

/// The process-global mutex serialising tests that mutate process environment
/// variables.
///
/// # Poison
///
/// A panicking holder poisons this mutex, and a site that propagates the
/// `PoisonError` dies with it instead of reaching its own assertion. In the
/// widened #5185 sweep one real failure (`voice_pcm_harness_unattended_e2e`)
/// reported itself as eleven, burying the primary under ten cascade victims.
///
/// The convention below is **not specific to this mutex**, and treating it as
/// specific to this mutex is what left the amplification in place after the
/// first attempt: a later sweep turned one real failure
/// (`session_resume::tests::resume_production_path_clears_stale_binding_and_rebinds_runtime`)
/// into 68, because that test and 66 `tui_prompt_dedupe` tests serialise on
/// `tui_prompt_dedupe::TEST_LOCK` -- a *different* process-global `Mutex<()>`
/// -- and every one of them still spelled the acquisition `.lock().unwrap()`.
/// Of 73 panics in that run, 67 were `PoisonError`. So the rule is: any
/// process-global `Mutex<()>` used to serialise tests recovers the guard at
/// every acquisition site. The unit payload is what makes that unconditionally
/// safe -- there is no data invariant a panicking holder could have torn --
/// and it is why the rule stops at `Mutex<()>` and does not extend to the
/// state mutexes (`Mutex<HashMap<..>>` and friends) that tests also touch.
///
/// **The rule is machine-checked, not merely written here.**
/// `scripts/check_test_mutex_poison_recovery.py` derives the inventory of
/// process-global `Mutex<()>` singletons from the tree and fails on any
/// acquisition spelled `.unwrap()`, `.expect(..)`, `?`, or an
/// `unwrap_or_else` whose handler never reaches `into_inner`.
/// `scripts/ci-script-checks.sh` runs it. It had to become a script because
/// this class recurred *after* being fixed once and *after* being documented
/// here; `grep` over the tree found nothing else asserting it.
///
/// The inventory it covers is **26 distinct names across 42 declaration
/// sites** at the time of writing, and the count is printed on every run
/// rather than pinned here, because a stale figure in prose is the failure
/// mode this paragraph is trying to avoid. Names are reused across modules --
/// `LOCK` is declared in nine files, `ENV_LOCK` and `STORE_WRITE_LOCK` in
/// four each, `TEST_LOCK` and `STATE_TEST_LOCK` in two each -- so counting
/// names and counting mutexes give different answers, and only the second is
/// the number of independent cascades that are possible.
///
/// The convention here is that every acquisition site recovers the guard
/// rather than propagating the `PoisonError`; direct `shared_test_env_lock().lock()`
/// sites pass an `into_inner` recovery to `unwrap_or_else`, except that
/// `turn_orchestrator::SharedEnvLock::lock` is a forwarding shim whose single
/// caller `lock_test_env()` applies the `unwrap_or_else`. The canonical
/// `test_env_lock::acquire_shared_test_env_lock` path recovers too.
/// `into_inner` is deliberate and is **not** interchangeable with
/// `Mutex::clear_poison`: `into_inner` recovers this one acquisition and leaves
/// the poison flag set as a durable record that some test panicked while
/// holding the environment, whereas `clear_poison` destroys that record for
/// every subsequent observer in the process.
///
/// Clearing is also the wrong shape for the race. Any accessor-side clear
/// happens *before* `lock()`, so it cannot help a thread already blocked in
/// `lock()` when the holder panics -- that waiter still receives
/// `Err(PoisonError)`. Recovery has to be at the acquisition site, which is
/// where `into_inner` puts it.
///
/// What this mutex guards is mutual exclusion over process env vars, not an
/// invariant over data, so a panic mid-critical-section leaves no torn value
/// for poison to warn about. It can leave an env var unrestored: restoration
/// is RAII-driven at the `TestEnvVarGuard`/`RuntimeRootGuard` sites but *not*
/// everywhere. #5185 converted the two hand-rolled sites it found --
/// `services::tmux_common`'s `dead_marker_path_is_cleaned_with_session_temp_files`
/// (env vars) and `session_resume`'s
/// `resume_production_path_clears_stale_binding_and_rebinds_runtime`
/// (a pane-liveness override) -- to guards that restore on unwind. Nothing
/// mechanically forbids the next one: the poison gate above checks lock
/// acquisition, not restoration shape, so "no hand-rolled sites remain" is a
/// statement about a review, not about a check.
///
/// # Lock hierarchy
///
/// This mutex (`E`) is the **outer** lock of the pair it is routinely held
/// with. `db::postgres::POSTGRES_TEST_LIFECYCLE_LOCK` (`P`) is the inner one,
/// so the canonical order is `E -> P`: acquire the environment before building
/// a PostgreSQL test database, never the other way round. Reversing it in even
/// one test is enough to deadlock the suite, because a concurrently in-flight
/// `E -> P` test closes the cycle and both locks are plain `std::sync::Mutex`
/// with no timeout and no deadlock detection.
///
/// The accessor enforces that: it trips before handing out the mutex if the
/// caller already holds `P`. The check lives here rather than in
/// `test_env_lock::acquire_shared_test_env_lock` so it also covers the direct
/// `shared_test_env_lock().lock()` sites, which the re-entry tripwire below
/// cannot reach.
#[cfg(any(test, feature = "test-support"))]
pub fn shared_test_env_lock() -> &'static std::sync::Mutex<()> {
    crate::db::postgres::assert_test_lifecycle_lock_not_held_before_env_lock();
    static LOCK: std::sync::OnceLock<std::sync::Mutex<()>> = std::sync::OnceLock::new();
    LOCK.get_or_init(|| std::sync::Mutex::new(()))
}

#[cfg(any(test, feature = "test-support"))]
pub mod test_env_lock {
    //! Canonical acquisition path for the shared test-environment mutex.
    //! New test sites must use `acquire_shared_test_env_lock`; directly locking
    //! `shared_test_env_lock` is forbidden.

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

    /// Panics unless this thread took the lock through `acquire_shared_test_env_lock`.
    pub fn assert_shared_test_env_lock_held() {
        let held = SHARED_TEST_ENV_LOCK_HELD.with(|held| held.get());
        assert!(
            held,
            "an *_after_shared_test_env_lock helper needs acquire_shared_test_env_lock first"
        );
    }

    #[track_caller]
    pub fn acquire_shared_test_env_lock() -> SharedTestEnvLockGuard {
        // Resolve the mutex first: the accessor carries the `E`-after-`P`
        // ordering tripwire, and running it before the re-entry flag is armed
        // keeps an ordering panic from stranding `SHARED_TEST_ENV_LOCK_HELD`
        // set on a thread that never got a guard to clear it.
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
        let lock = test_env_lock::acquire_shared_test_env_lock();
        let previous = std::env::var_os(key);
        unsafe { std::env::set_var(key, value) };
        Self {
            _lock: Some(lock),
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

    /// Set a non-path value while the caller owns the shared environment lock.
    pub fn set_value_after_shared_test_env_lock(
        key: &'static str,
        value: &std::ffi::OsStr,
    ) -> Self {
        let guard = Self::capture_after_shared_test_env_lock(key);
        unsafe { std::env::set_var(key, value) };
        guard
    }

    /// Put `dir` in front of `PATH` while the caller owns the shared env lock. The system
    /// dirs stay, because tests that spawn `sh`/`sleep`/`python3` by name run unlocked.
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
        teardown_probe::before_restore(self.key);
        match self.previous.take() {
            Some(value) => unsafe { std::env::set_var(self.key, value) },
            None => unsafe { std::env::remove_var(self.key) },
        }
    }
}

#[track_caller]
pub fn set_agentdesk_root_for_test(path: &std::path::Path) -> TestEnvVarGuard {
    TestEnvVarGuard::set_path("AGENTDESK_ROOT_DIR", path)
}

/// A fresh TMPDIR for a fixture that moves it. Never removed: tests on other threads create
/// their temp dirs inside it meanwhile, and removing it would delete those under them.
pub fn kept_test_tmpdir(label: &str) -> std::path::PathBuf {
    tempfile::Builder::new()
        .prefix(&format!("adk-{label}-"))
        .tempdir()
        .expect("fixture TMPDIR")
        .keep()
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
        TestEnvVarGuard::set_value_after_shared_test_env_lock(key, value.as_ref())
    }

    pub fn with_isolated_config() -> Self {
        let mut guard = Self::new();
        // Restore the config override before the root guard releases the environment lock.
        guard._config = Some(TestEnvVarGuard::remove_after_shared_test_env_lock(
            "AGENTDESK_CONFIG",
        ));
        guard
    }

    #[track_caller]
    pub fn new() -> Self {
        let root = tempfile::tempdir().expect("runtime root");
        let env = set_agentdesk_root_for_test(root.path());
        Self {
            _config: None,
            _env: env,
            _root: root,
        }
    }
}

/// Runtime root plus both provider homes, each pinned to a fresh empty tempdir.
///
/// Added for #5452 PR-A, where a path's verdict depends on all three: a test that
/// inherited the host's `CLAUDE_CONFIG_DIR` / `CODEX_HOME` would flip an
/// owned-or-unknown case to foreign if that home happened to contain the fixture,
/// and would let a foreign case pass for the wrong reason if it did not.
///
/// Field order is drop order, and here it is what keeps the three overrides a
/// single atom. The shared env mutex lives in its own field declared last, so it
/// is released last: the tempdirs are removed and all three vars are restored
/// while this thread still holds it. Parking the mutex inside one of the
/// `TestEnvVarGuard`s instead — which is what `set_path` does — releases it when
/// that one guard drops, and the remaining restores then run unlocked; a sibling
/// test that takes the mutex in that gap sees a half-restored environment, and
/// the vars still to be restored name tempdirs this value has already deleted.
#[cfg(any(test, feature = "test-support"))]
pub struct PinnedRuntimeHost {
    pub root: tempfile::TempDir,
    pub claude_home: tempfile::TempDir,
    pub(crate) codex_home: tempfile::TempDir,
    _guards: Option<[TestEnvVarGuard; 3]>,
    _env_lock: super::test_env_lock::SharedTestEnvLockGuard,
}

/// The mutex is taken once, up front, and every var is then set through the
/// after-lock constructor. `set_agentdesk_root_for_test` cannot be used for the
/// runtime root here because it takes that mutex itself, and re-acquiring it on
/// one thread panics by design — which is why the root's env key is spelled out
/// below rather than reached through that helper.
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
    // Check existing ancestors before creating directories, including dangling file symlinks.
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

/// Writes a default config with `agents` bindings into `root`'s config file.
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

#[test]
fn pinned_runtime_host_restores_all_three_paths() {
    panic_probe::assert_restores_on_return_and_panic(
        &["AGENTDESK_ROOT_DIR", "CLAUDE_CONFIG_DIR", "CODEX_HOME"],
        true,
        || {
            let previous_root = std::env::var_os("AGENTDESK_ROOT_DIR");
            let previous_claude_home = std::env::var_os("CLAUDE_CONFIG_DIR");
            let _before_codex_restore =
                teardown_probe::on_before_restore_of("CODEX_HOME", move || {
                    super::test_env_lock::assert_shared_test_env_lock_held();
                    assert_eq!(std::env::var_os("AGENTDESK_ROOT_DIR"), previous_root);
                    assert_eq!(std::env::var_os("CLAUDE_CONFIG_DIR"), previous_claude_home);
                });
            let host: crate::config::test_env::PinnedRuntimeHost =
                crate::config::pin_runtime_host_for_test();
            panic_probe::checkpoint(&[
                ("AGENTDESK_ROOT_DIR", host.root.path().as_os_str()),
                ("CLAUDE_CONFIG_DIR", host.claude_home.path().as_os_str()),
                ("CODEX_HOME", host.codex_home.path().as_os_str()),
            ]);
        },
    );
}
