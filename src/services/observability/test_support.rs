use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::Duration;

pub fn test_runtime_lock() -> MutexGuard<'static, ()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// The runtime lock held by a helper thread, for async tests that await while holding it:
/// no executor thread blocks on the guard, and dropping this releases it.
pub struct AsyncRuntimeLock {
    _release: std::sync::mpsc::Sender<()>,
}

pub fn async_test_runtime_lock() -> AsyncRuntimeLock {
    // PostgreSQL tests can hold the lock across several consecutive waits.
    const LOCK_WAIT_CAP: Duration = Duration::from_secs(120);

    let (locked, wait_locked) = std::sync::mpsc::channel();
    let (release, wait_release) = std::sync::mpsc::channel::<()>();
    std::thread::spawn(move || {
        let _guard = test_runtime_lock();
        let _ = locked.send(());
        let _ = wait_release.recv_timeout(LOCK_WAIT_CAP);
    });
    wait_locked
        .recv_timeout(LOCK_WAIT_CAP)
        .expect("runtime lock holder thread");
    AsyncRuntimeLock { _release: release }
}

pub struct EnvRuntimeGuard {
    _runtime: MutexGuard<'static, ()>,
    _env: crate::config::test_env_lock::SharedTestEnvLockGuard,
}

// Dual-lock fixtures acquire environment first and release runtime first.
pub fn lock_env_then_runtime() -> EnvRuntimeGuard {
    let env = crate::config::test_env_lock::acquire_shared_test_env_lock();
    let runtime = test_runtime_lock();
    EnvRuntimeGuard {
        _runtime: runtime,
        _env: env,
    }
}
