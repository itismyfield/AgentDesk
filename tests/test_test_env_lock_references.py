"""Exercise the finite file-reference policy and its deliberate ownership limit."""

from pathlib import Path
import tempfile
import unittest

from scripts.check_test_env_lock_references import audit


TEST_ENV_GATE = '#[cfg(any(test, feature = "test-support"))]'
LOCK_EXPORT = "pub use test_env::{shared_test_env_lock, test_env_lock};"
CONFIG = f"""
{TEST_ENV_GATE}
pub mod test_env;
{TEST_ENV_GATE}
{LOCK_EXPORT}
{TEST_ENV_GATE}
pub use test_env::{{TestEnvVarGuard, TestRuntimeRootGuard, set_agentdesk_root_for_test}};
"""
ENV = TEST_ENV_GATE + """
pub fn shared_test_env_lock() -> &'static std::sync::Mutex<()> {
    crate::db::postgres::assert_test_lifecycle_lock_not_held_before_env_lock();
    static LOCK: std::sync::OnceLock<std::sync::Mutex<()>> = std::sync::OnceLock::new();
    LOCK.get_or_init(|| std::sync::Mutex::new(()))
}
""" + TEST_ENV_GATE + """
pub mod test_env_lock {
    pub fn acquire_shared_test_env_lock() -> SharedTestEnvLockGuard {
        let mutex = super::shared_test_env_lock();
        let lock = crate::test_support::lock_holder::ENV_LOCK
            .hold(|| mutex.lock().unwrap_or_else(|poison| poison.into_inner()));
        SharedTestEnvLockGuard { _lock: lock }
    }
}
impl TestEnvVarGuard {
    fn set_path(key: &str, value: &Path) {
        let lock = test_env_lock::acquire_shared_test_env_lock();
        std::env::set_var(key, value); Self { _lock: Some(lock) }
    }
}
fn set_agentdesk_root_for_test(path: &Path) {
    TestEnvVarGuard::set_path("AGENTDESK_ROOT_DIR", path)
}
impl TestRuntimeRootGuard {
    fn new() { let env = set_agentdesk_root_for_test(root.path()); Self { _env: env } }
}
"""
SUPPORT_DECL = '#[cfg(test)]#[path="turn_orchestrator/test_support_tests.rs"]pub mod test_support;'
SUPPORT_FILE = "src/services/turn_orchestrator/test_support_tests.rs"
SUPPORT = """
    impl SharedEnvLock {
        fn lock(&self) { crate::config::shared_test_env_lock().lock() }
    }
    static TEST_ENV_LOCK: SharedEnvLock = SharedEnvLock;
    fn lock_test_env() {
        TEST_ENV_LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }
"""
WRITE = 'std::env::set_var("AGENTDESK_ROOT_DIR", root);'
RAW = "crate::config::shared_test_env_lock().lock();"


class FileReferencePolicy(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name)
        self.write("src/config.rs", CONFIG)
        self.write("src/config/test_env.rs", ENV)
        self.write("src/services/turn_orchestrator.rs", SUPPORT_DECL)
        self.write(SUPPORT_FILE, SUPPORT)

    def write(self, path, text):
        target = self.root / path
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_text(text)

    def check(self, body, valid, path="src/victim.rs"):
        self.write(path, body)
        errors, count, _ = audit(self.root)
        self.assertGreaterEqual(count, 2)
        if valid:
            self.assertEqual(errors, [])
        else:
            self.assertTrue(any(path in error for error in errors), errors)

    def test_removing_last_owner_turns_file_red(self):
        self.check(RAW + WRITE, True)
        self.check(WRITE, False)
