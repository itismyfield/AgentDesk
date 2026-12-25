import json
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

from tests.test_ci_script_checks_registry import ROOT, clean_env


CHECK = "scripts/check_cfg_not_test_ratchet.py"
BASELINE = "scripts/cfg_not_test_baseline.json"
SOURCE = "src/fixture.rs"
GATE = "#[cfg(not(test))] fn production() {}"
OTHER = '#[cfg(not(any(test, feature = "test-support")))] fn other() {}'


class CfgNotTestRatchet(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name)
        (self.root / "scripts").mkdir()
        (self.root / "src").mkdir()
        shutil.copy2(ROOT / CHECK, self.root / CHECK)

    def write(self, source, baseline=None):
        (self.root / SOURCE).write_text(source, encoding="utf-8")
        if baseline is not None:
            (self.root / BASELINE).write_text(json.dumps(baseline), encoding="utf-8")

    def commit(self):
        for args in (("init", "-q"), ("add", "src", "scripts"),
                     ("-c", "user.name=test", "-c", "user.email=test@example.invalid", "commit", "-qm", "base")):
            subprocess.run(["git", *args], cwd=self.root, check=True, capture_output=True, timeout=20)

    def check(self, status, *args, event="push"):
        run = subprocess.run(
            [sys.executable, CHECK, *args], cwd=self.root,
            env={**clean_env(), "PYTHONPATH": str(ROOT / "scripts"), "TEST_LANE_BASELINE_REF": "HEAD",
                 "GFP_EVENT_NAME": event},
            check=False, capture_output=True, text=True, timeout=20,
        )
        self.assertEqual(run.returncode, status, run.stdout + run.stderr)
        return run.stdout

    def test_measure_uses_effective_cfg_and_not_non_gating_attributes(self):
        self.write('''
#![cfg(not(test))]
#[cfg(all(unix, not(test), feature = "extra"))]
fn unix_production() {}
#[cfg_attr(
    test,
    cfg_attr(feature = "extra", cfg(any())),
)]
fn excludes_unit_test_with_feature() {}
#[cfg(not(any(test, feature = r#"test-support"#)))]
fn basic_production() {}
#[cfg(any(not(test), test))]
fn tautology() {}
#[cfg(all(test, not(test)))]
fn impossible() {}
#[cfg(not(test))]
#[cfg(test)]
fn impossible_when_stacked() {}
#[cfg(not(test))]
#[cfg(not(feature = "test-support"))]
fn one_separately_written_site() {}
#[cfg(any(feature = "extra", not(all(feature = "extra", test))))]
fn repeated_predicate_is_one_atom() {}
#[cfg_attr(not(test), cfg(unix))]
fn only_adds_reachability_in_tests() {}
#[cfg_attr(not(test), allow(dead_code))]
fn non_gating_attribute() {}
#[cfg(not(any(test, feature /* semantically whitespace */ = "test-supp\\x6frt")))]
fn escaped_feature() {}
#[cfg(any(test, feature = "test-support"))]
fn only_testing() {}
''')
        self.assertEqual(json.loads(self.check(0, "--measure")), {SOURCE: 6})

    def test_ignores_comments_and_literals_without_losing_real_line(self):
        self.write('''
/* #[cfg(not(test))]
   /* nested comment */
*/
const STRING: &str = "#[cfg(not(test))]";
const RAW: &str = r#"#[cfg(not(any(test, feature = "test-support")))]"#;
const TOKENS: &str = stringify!(#[cfg(not(test))]);
#[cfg(/* ordinary comment */ not(
  test,
))]
fn real() {}
''', {})
        self.commit()
        self.assertIn(f"{SOURCE}:8: production-only cfg increased 0 -> 1", self.check(1))

    def test_first_baseline_cannot_admit_new_production_gate(self):
        self.write(GATE)
        self.commit()
        self.write(GATE + "\n" + OTHER, {SOURCE: 2})
        self.assertIn("baseline increased 1 -> 2", self.check(1))
        self.write(GATE, {SOURCE: 1})
        self.assertIn("ratchet PASS: 1/1", self.check(0))

    def test_unused_allowance_is_reported_without_failing_pr_or_main(self):
        self.write(GATE, {SOURCE: 1})
        self.commit()
        self.write("fn shared() {}")
        for event in ("push", "pull_request"):
            output = self.check(0, event=event)
            self.assertIn("ratchet PASS: 0/1", output)
            self.assertIn("stale production-only cfg baseline 1 -> 0", output)
        self.assertEqual(json.loads((self.root / BASELINE).read_text()), {SOURCE: 1})
        self.write("fn shared() {}", {SOURCE: 2})
        for mode in ((), ("--prune",)):
            self.assertIn("baseline increased 1 -> 2", self.check(1, *mode, event="pull_request"))
            self.assertEqual(json.loads((self.root / BASELINE).read_text()), {SOURCE: 2})
        self.write("fn shared() {}", {})
        self.assertIn("ratchet PASS: 0/0", self.check(0))

    def test_new_path_cannot_hide_behind_an_unused_allowance(self):
        self.write(GATE + "\n" + OTHER, {SOURCE: 2})
        self.commit()
        moved = "src/moved.rs"
        (self.root / moved).write_text(OTHER, encoding="utf-8")
        self.write(GATE, {SOURCE: 1, moved: 1})
        self.assertIn(f"{moved}: production-only cfg baseline increased 0 -> 1", self.check(1))

    def test_prune_lowers_only_existing_counts_and_keeps_growth_visible(self):
        growing, removed, new = "src/growing.rs", "src/removed.rs", "src/new.rs"
        self.write(GATE + "\n" + OTHER, {SOURCE: 2, growing: 1, removed: 1})
        for name in (growing, removed):
            (self.root / name).write_text(GATE, encoding="utf-8")
        self.commit()
        self.write(GATE)
        (self.root / removed).unlink()
        (self.root / growing).write_text(GATE + "\n" + OTHER, encoding="utf-8")
        (self.root / new).write_text(OTHER, encoding="utf-8")
        self.assertIn("stale production-only cfg baseline 2 -> 1", self.check(1))
        self.check(1, "--prune")
        self.assertEqual(json.loads((self.root / BASELINE).read_text()), {SOURCE: 1, growing: 1})
        errors = self.check(1)
        self.assertIn(f"{growing}:1,2: production-only cfg increased 1 -> 2", errors)
        self.assertIn(f"{new}:1: production-only cfg increased 0 -> 1", errors)

    def test_more_code_with_unchanged_baseline_and_duplicate_keys_fail_closed(self):
        self.write(GATE, {SOURCE: 1})
        self.commit()
        self.write(GATE + "\n" + OTHER)
        self.assertIn("production-only cfg increased 1 -> 2", self.check(1))
        self.assertIn("production-only cfg increased 1 -> 2", self.check(1, event="pull_request"))
        (self.root / BASELINE).write_text(f'{{"{SOURCE}": 1, "{SOURCE}": 2}}', encoding="utf-8")
        self.assertIn("duplicate path", self.check(1))
