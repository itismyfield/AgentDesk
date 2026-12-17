"""Exercise the finite file-reference policy and its deliberate ownership limit."""

from pathlib import Path
import tempfile
import unittest
from unittest import mock

from scripts import check_test_env_lock_references as checker
from scripts.check_test_env_lock_references import audit, canonical_owners, rust_text, use_paths
from scripts.ci.script_check_registry import registry_text


class CountedAlias(str):
    unrelated = 0

    def __eq__(self, other):
        CountedAlias.unrelated += str(self) != other
        return str.__eq__(self, other)

    __hash__ = str.__hash__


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
SETTER = 'crate::config::TestEnvVarGuard::set_path("AGENTDESK_ROOT_DIR", root);'
BORROWED = 'crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock("AGENTDESK_ROOT_DIR", root);'
WRAPPER = "crate::services::turn_orchestrator::test_support::lock_test_env();"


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

    def test_new_root_set_file_is_red(self):
        self.check(WRITE, False)

    def test_new_root_remove_file_is_red(self):
        self.check('std::env::remove_var("AGENTDESK_ROOT_DIR");', False)

    def test_borrowed_after_helper_is_not_an_owner(self):
        self.check(BORROWED, False)

    def test_borrowed_only_skips_write_scans_but_still_requires_owner(self):
        self.write("src/borrowed.rs", BORROWED)
        self.write("src/constant.rs", 'const KEY: &str = "AGENTDESK_ROOT_DIR"; env::remove_var(KEY);')
        self.write("src/dynamic.rs", "std::env::set_var(name, value);")
        borrowed = rust_text(BORROWED)
        with mock.patch.object(checker.re, "findall", wraps=checker.re.findall) as findall:
            errors, _, dynamic = audit(self.root)

        self.assertEqual(len(errors), 2)
        self.assertIn("UNKNOWN src/borrowed.rs:", errors[0])
        self.assertIn("UNKNOWN src/constant.rs:", errors[1])
        self.assertEqual(dynamic, ["src/dynamic.rs"])
        scans = [pattern for pattern, text in (call.args for call in findall.call_args_list)
                 if text == borrowed]
        self.assertEqual((sum(r"\bconst" in p for p in scans),
                          sum("set_var|remove_var" in p for p in scans)), (0, 0))

    def test_removing_last_owner_turns_file_red(self):
        self.check(RAW + WRITE, True)
        self.check(WRITE, False)

    def test_prose_cannot_supply_owner(self):
        self.check('// ' + RAW + '\nlet example = "' + RAW + '";\n' + WRITE, False)

    def test_local_same_named_mutex_and_wrapper_are_red(self):
        self.check('fn shared_test_env_lock() { OTHER.lock(); } shared_test_env_lock();' + WRITE, False)
        self.check('fn lock_test_env() { OTHER.lock(); } lock_test_env();' + WRITE, False)

    def test_qualified_canonical_raw_lock_is_green(self):
        self.check(RAW + WRITE, True)
        self.check("use crate::config::{self}; config::shared_test_env_lock();" + WRITE, True)

    def test_moved_lock_requires_gated_canonical_reexport(self):
        for prefix in ("crate::config", "crate::config::test_env"):
            for call in ("shared_test_env_lock().lock()", "test_env_lock::acquire_shared_test_env_lock()"):
                self.check(f"{prefix}::{call};" + WRITE, True)
        for path, source, expected in (
            ("src/config.rs", CONFIG.replace(f"{TEST_ENV_GATE}\n{LOCK_EXPORT}", LOCK_EXPORT),
             "gated re-export"),
            ("src/config/test_env.rs", ENV.replace(TEST_ENV_GATE, "", 1), "test-only declarations"),
            ("src/config/test_env.rs", ENV.replace("super::shared_test_env_lock()", "&OTHER"),
             "canonical mutex"),
        ):
            with self.subTest(expected=expected):
                self.write(path, source)
                self.assertIn(expected, audit(self.root)[0][0])
                self.write(path, CONFIG if path == "src/config.rs" else ENV)

    def test_canonical_owning_setter_is_green(self):
        self.check(SETTER, True)
        self.check('crate::config::set_agentdesk_root_for_test(root);', True)
        self.check('crate::config::TestRuntimeRootGuard::new();', True)

    def test_verified_wrapper_qualified_and_imported_calls(self):
        self.check(WRAPPER + WRITE, True)
        self.check('use crate::services::turn_orchestrator::test_support::{lock_test_env as guard}; guard();' + WRITE, True)

    def test_embedded_multiline_and_constant_discovery(self):
        self.check('mod tests { const ROOT_KEY: &str = "AGENTDESK_ROOT_DIR";\n std::env::set_var(\n ROOT_KEY, root); }', False)
        self.check('mod tests { std::env::remove_var(\n AGENTDESK_ROOT_DIR_ENV\n); }', False)

    def test_unresolved_wrapper_is_unknown_red(self):
        self.check('new_wrapper::lock_test_env();' + WRITE, False)

    def test_forwarding_mutant_is_red(self):
        self.write(SUPPORT_FILE, SUPPORT.replace('crate::config::shared_test_env_lock()', 'OTHER'))
        errors, _, _ = audit(self.root)
        self.assertIn("canonical", errors[0])

    def test_decoy_canonical_call_cannot_validate_wrapper(self):
        self.write(SUPPORT_FILE, SUPPORT.replace(RAW[:-1], RAW + ' OTHER.lock()'))
        self.assertTrue(audit(self.root)[0])

    def test_wrapper_cannot_discard_canonical_guard_and_return_other(self):
        self.write(SUPPORT_FILE, SUPPORT.replace(
            'TEST_ENV_LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner())',
            'TEST_ENV_LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner()); OTHER.lock()'))
        self.assertTrue(audit(self.root)[0])

    def test_same_file_unlocked_function_is_intentionally_green(self):
        self.check('fn guarded() { ' + RAW + WRITE + '} fn unlocked() { ' + WRITE + '}', True)
        self.check(RAW + RAW + WRITE, True)
        self.check(RAW + WRITE, True)

    def test_relative_wrapper_import_and_static_receiver(self):
        path = "src/services/turn_orchestrator/registry_purge.rs"
        decoys = ('use crate::other::lock_test_env; use crate::config::TestEnvVarGuard as Unrelated; '
                  'mod tests { use super::super::test_support::lock_test_env; '
                  'mod inner { use crate::other::lock_test_env; } lock_test_env();' + WRITE + '}')
        real_use_paths = checker.use_paths

        def counted_use_paths(tree):
            return [(target, CountedAlias(alias)) for target, alias in real_use_paths(tree)]

        CountedAlias.unrelated = 0
        with mock.patch.object(checker, "use_paths", counted_use_paths):
            self.check(decoys, True, path)
        self.assertEqual(CountedAlias.unrelated, 0)
        self.check('mod tests { use super::super::test_support::lock_test_env; lock_test_env();' + WRITE + '}', True, path)
        self.check('use crate::services::turn_orchestrator::test_support::TEST_ENV_LOCK; TEST_ENV_LOCK.lock();' + WRITE, True, path)

    def test_unrelated_import_scope_cannot_supply_owner(self):
        self.check('mod a { use crate::config::shared_test_env_lock; } mod b { shared_test_env_lock();' + WRITE + '}', False)

    def test_call_scope_compares_only_its_own_alias_declarations(self):
        unrelated = []

        class Alias(str):
            __hash__ = str.__hash__

            def __eq__(self, other):
                if str(self) != str(other):
                    unrelated.append((str(self), str(other)))
                return str.__eq__(self, other)

        use_paths = checker.use_paths
        noise = "use crate::other::{a0, a1, a2, a3, a4, a5, a6, a7};"
        guard = "use crate::config::shared_test_env_lock as guard;"
        with mock.patch.object(checker, "use_paths", lambda *args: [
                (target, Alias(alias)) for target, alias in use_paths(*args)]):
            self.check(f"use crate::other::lock as guard; {noise} mod outer {{ {noise} mod inner {{ {guard} {noise} guard();" + WRITE + "} }", True)
            self.check(f"mod a {{ {guard} }} mod b {{ {noise} guard();" + WRITE + "}", False)
        self.assertEqual(unrelated, [])

    def test_root_table_dynamic_restore_is_checked(self):
        self.check('const KEYS: &[&str] = &["AGENTDESK_ROOT_DIR", "OTHER"];\nstd::env::remove_var(name);', False)
        self.check(RAW + 'const KEYS: &[&str] = &["AGENTDESK_ROOT_DIR"];\nstd::env::set_var(name, value);', True)

    def test_capture_function_value_requires_real_owner(self):
        capture = "keys.map(crate::config::TestEnvVarGuard::capture_after_shared_test_env_lock);"
        for owner, valid in [("", False), ("PRIVATE_ENV_LOCK.lock();", False),
                             ('// ' + RAW + '\nlet example = "' + RAW + '";', False),
                             (RAW, True)]:
            with self.subTest(owner=owner):
                self.check(owner + capture, valid)

    def test_actual_connector_capture_stays_a_candidate(self):
        path = "src/services/operator_connectors.rs"
        source = (Path(__file__).resolve().parents[1] / path).read_text()
        source = source[source.index("    fn with_connector_env"):source.index("    fn connector_checkpoint")]
        canonical = "crate::config::shared_test_env_lock()"
        self.assertIn(".map(crate::config::TestEnvVarGuard::capture_after_shared_test_env_lock)", source)
        self.assertIn(canonical, source)
        self.check(source, True, path)
        self.check(source.replace(canonical, "PRIVATE_ENV_LOCK.lock()"), False, path)

    def test_nonroot_dynamic_keys_are_reported_not_proved_safe(self):
        self.write('src/unknown.rs', 'std::env::set_var(name, value);')
        errors, _, outside = audit(self.root)
        self.assertEqual(errors, [])
        self.assertEqual(outside, ['src/unknown.rs'])

    def test_rust_literals_and_comments(self):
        for literal in ('"AGENTDESK_ROOT_DIR"', 'r"AGENTDESK_ROOT_DIR"', 'r##"AGENTDESK_ROOT_DIR"##'):
            with self.subTest(literal=literal):
                self.check('std::env::set_var(' + literal + ', root);', False)
        self.assertNotIn('shared_test_env_lock', rust_text('/* /* nested */ shared_test_env_lock */ r#"shared_test_env_lock {"#'))

    def test_use_tree_aliases(self):
        self.assertEqual(use_paths('crate::config::{self, test_env_lock::{acquire_shared_test_env_lock as acquire}, TestEnvVarGuard}'), [
            ('crate::config', 'config'), ('crate::config::test_env_lock::acquire_shared_test_env_lock', 'acquire'), ('crate::config::TestEnvVarGuard', 'TestEnvVarGuard')])

    def test_integration_test_file_is_scanned(self):
        self.check(WRITE, False, 'tests/ordinary.rs')

    def test_actual_wrapper_forwarding_mutation_is_red(self):
        repo = Path(__file__).resolve().parents[1]
        paths = ('src/config.rs', 'src/config/test_env.rs',
                 'src/services/turn_orchestrator.rs', SUPPORT_FILE,
                 'src/services/observability/mod.rs',
                 'src/services/observability/test_support.rs')
        sources = {Path(path): rust_text((repo / path).read_text()) for path in paths}
        canonical_owners(sources)
        path = Path(SUPPORT_FILE)
        before = sources[path]
        sources[path] = before.replace('crate::config::shared_test_env_lock().lock()', 'OTHER.lock()')
        self.assertNotEqual(before, sources[path])
        with self.assertRaisesRegex(ValueError, 'canonical mutex'):
            canonical_owners(sources)

    def test_test_support_feature_mount_uses_verified_wrapper(self):
        self.write("src/services/turn_orchestrator.rs", SUPPORT_DECL.replace(
            "#[cfg(test)]", '#[cfg(any(test, feature = "test-support"))]\n'))
        self.check(WRAPPER + WRITE, True)

    def test_routine_test_support_mount_preserves_gate_and_env_policy(self):
        parent = "src/services/routines/agent_executor.rs"
        fixture = "src/services/routines/agent_executor/test_support.rs"
        mount = "pub mod test_support;"
        self.write(parent, '#[cfg(any(test, feature = "test-support"))]\n' + mount)
        self.check(WRITE, False, fixture)
        self.check(RAW + WRITE, True, fixture)
        for cfg in ("", "#[cfg(test)]\n"):
            with self.subTest(cfg=cfg):
                self.write(parent, cfg + mount)
                errors, _, _ = audit(self.root)
                self.assertEqual(errors, [
                    "UNKNOWN canonical source: routine executor fixtures must use the test-support gate",
                ])

    def test_unreviewed_test_support_gate_is_unknown_red(self):
        for gate in ('#[cfg(any(test, feature = "other"))]',
                     '#[cfg(feature = "test-support")]',
                     '#[cfg(any(test, feature = "test-support", unix))]'):
            with self.subTest(gate=gate):
                self.write("src/services/turn_orchestrator.rs", SUPPORT_DECL.replace(
                    "#[cfg(test)]", gate))
                errors, _, _ = audit(self.root)
                self.assertEqual(errors, [
                    "UNKNOWN canonical source: test_support must use the reviewed test-only module source",
                ])

    def test_changed_module_path_is_unknown_red(self):
        self.write("src/services/turn_orchestrator.rs", SUPPORT_DECL.replace(
            "test_support_tests.rs", "other.rs"))
        self.assertIn("reviewed test-only module source", audit(self.root)[0][0])

    def test_ungated_or_crate_visible_mount_is_unknown_red(self):
        for changed in (
            SUPPORT_DECL.replace("#[cfg(test)]", ""),
            SUPPORT_DECL.replace("pub mod", "pub(crate) mod"),
        ):
            with self.subTest(changed=changed):
                self.write("src/services/turn_orchestrator.rs", changed)
                self.assertIn("reviewed test-only module source", audit(self.root)[0][0])

    def test_missing_module_body_is_unknown_red(self):
        (self.root / SUPPORT_FILE).unlink()
        self.assertIn("UNKNOWN canonical source", audit(self.root)[0][0])

    def test_ci_wiring_runs_checker(self):
        source = registry_text()
        self.assertIn('"$PYTHON" scripts/check_test_env_lock_references.py\n', source)


if __name__ == '__main__':
    unittest.main()
