import json
import unittest
import os
from pathlib import Path
import subprocess
import tempfile
from unittest.mock import patch
from scripts.check_clippy_warning_count import main, measure

ROOT = Path(__file__).resolve().parents[1]
RUSTC = "rustc 1.94.1 (e408947bf 2026-03-25)\nrelease: 1.94.1\nhost: x86_64-unknown-linux-gnu\ncommit-hash: e408947bfd200af42db322daf0fadfe7e26d3bd1\n"
CLIPPY = "clippy 0.1.94 (e408947bf 2026-03-25)\n"


def stream(*events):
    return "\n".join(json.dumps(event) for event in events)


class WarningCountTest(unittest.TestCase):
    def test_valid_zero_and_warning_count(self):
        finish = {"reason": "build-finished", "success": True}
        warning = {"reason": "compiler-message", "message": {"level": "warning"}}
        self.assertEqual(measure(stream(finish)), 0)
        self.assertEqual(measure(stream(warning, warning, finish)), 2)

    def test_invalid_is_not_zero(self):
        for text in ("", "garbage", "[]", stream({"reason": "build-finished", "success": False}), stream({"reason": "compiler-message"}), stream({"reason": "compiler-message", "message": {"level": "error"}}), stream({"reason": "build-finished", "success": True}, {"reason": "build-finished", "success": True})):
            with self.subTest(text=text), self.assertRaises((ValueError, KeyError, TypeError)):
                measure(text)


class WarningGateTest(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name)
        self.git("init", "-q")
        self.git("config", "user.name", "Fixture")
        self.git("config", "user.email", "fixture@example.com")
        (self.root / "scripts").mkdir()
        self.baseline = self.root / "scripts/clippy_warning_baseline.json"
        self.data = json.loads((ROOT / "scripts/clippy_warning_baseline.json").read_text())
        self.limit = self.data["warnings"]
        self.baseline.write_text(json.dumps(self.data))
        self.git("add", ".")
        self.git("commit", "-qm", "baseline")
        self.base = self.git("rev-parse", "HEAD")
        (self.root / "bin").mkdir()
        for name, variable in (("rustc", "RUSTC_VERSION"), ("cargo", "CLIPPY_VERSION")):
            path = self.root / "bin" / name
            path.write_text('#!/bin/bash\nprintf "%s" "$' + variable + '"\n')
            path.chmod(0o755)
        self.env = dict(os.environ, PATH=str(self.root / "bin") + ":" + os.environ["PATH"],
                        RUSTC_VERSION=RUSTC, CLIPPY_VERSION=CLIPPY, RUNNER_OS="Linux")

    def git(self, *args):
        return subprocess.check_output(["git", "-C", str(self.root), *args], text=True).strip()

    def run_gate(self, count=None, payload=None, *, diff=False):
        count = self.limit if count is None else count
        warning = {"reason": "compiler-message", "message": {"level": "warning"}}
        diagnostics = self.root / "diagnostics.jsonl"
        diagnostics.write_text(payload if payload is not None else stream(*([warning] * count), {"reason": "build-finished", "success": True}))
        result = subprocess.run(["python3", str(ROOT / "scripts/check_clippy_warning_count.py"),
                                 "--input", str(diagnostics), "--output", str(self.root / "report.json"),
                                 "--baseline", str(self.baseline), "--base-ref", self.base,
                                 *(["--diff-base", self.base] if diff else [])],
                                cwd=self.root, env=self.env, capture_output=True, text=True)
        report_path = self.root / "report.json"
        return result, json.loads(report_path.read_text()) if report_path.exists() else {}

    def test_gate_streams_diagnostics_through_build_finish(self):
        diagnostics = self.root / "diagnostics.jsonl"
        output = self.root / "report.json"
        argv = ["check_clippy_warning_count.py", "--input", str(diagnostics), "--output", str(output)]
        original_open = open

        def reject_bulk_read(*args, **kwargs):
            raise AssertionError("diagnostics must be read one line at a time")

        def open_for_iteration(path, *args, **kwargs):
            source = original_open(path, *args, **kwargs)
            if path in (diagnostics, str(diagnostics)):
                source.read = source.readlines = reject_bulk_read
            return source

        warning = {"reason": "compiler-message", "message": {"level": "warning"}}
        finish = {"reason": "build-finished", "success": True}
        payload = stream(warning, warning, finish).replace("\n", "\r\n")
        for suffix, expected_rc in (("", 0), ("\r\n{", 1)):
            with self.subTest(suffix=suffix):
                diagnostics.write_bytes((payload + suffix).encode())
                with (
                    patch.dict(os.environ, self.env),
                    patch("sys.argv", argv),
                    patch("builtins.open", open_for_iteration),
                    patch("io.open", open_for_iteration),
                ):
                    self.assertEqual(main(), expected_rc)
                report = json.loads(output.read_text())
                self.assertEqual(report["valid"], expected_rc == 0)
                if expected_rc == 0:
                    self.assertEqual(report["warnings"], 2)
                else:
                    self.assertNotIn("warnings", report)
                    self.assertIn("error", report)

    def test_gate_counts_actual_diagnostics_and_blocks_growth(self):
        for count, rc in ((self.limit, 0), (self.limit - 1, 0), (self.limit + 1, 1)):
            with self.subTest(count=count):
                result, report = self.run_gate(count)
                self.assertEqual(result.returncode, rc, result.stderr)
                self.assertTrue(report["valid"])
                self.assertEqual(report["warnings"], count)
                self.assertEqual(report["gate"], "PASS" if rc == 0 else "FAIL")

    def test_invalid_stream_and_toolchain_are_not_pass_or_zero(self):
        for payload, rustc, clippy in (("garbage", RUSTC, CLIPPY), (stream({"reason": "build-finished", "success": True}), RUSTC.replace("1.94.1", "1.95.0"), CLIPPY), (stream({"reason": "build-finished", "success": True}), RUSTC, CLIPPY.replace("e408947bf", "000000000"))):
            with self.subTest(payload=payload, rustc=rustc, clippy=clippy):
                self.env.update(RUSTC_VERSION=rustc, CLIPPY_VERSION=clippy)
                result, report = self.run_gate(payload=payload)
                self.assertEqual(result.returncode, 1, result.stderr)
                self.assertFalse(report["valid"])
                self.assertNotEqual(report.get("gate"), "PASS")

    def test_baseline_increase_is_rejected_even_if_count_fits(self):
        self.data["warnings"] = self.limit + 1
        self.baseline.write_text(json.dumps(self.data))
        result, report = self.run_gate(self.limit + 1)
        self.assertEqual(result.returncode, 1, result.stderr)
        self.assertIn("baseline increase", report["error"])

    def set_rollout_base(self, previous_command=None):
        previous = self.data.copy()
        previous["command"] = previous_command or previous["command_rollout_from"]
        del previous["command_rollout_from"]
        self.baseline.write_text(json.dumps(previous))
        self.git("add", "scripts/clippy_warning_baseline.json")
        self.git("commit", "-qm", "before rollout")
        self.base = self.git("rev-parse", "HEAD")

    def test_exact_command_rollout_allows_unchanged_or_lower_baseline(self):
        self.set_rollout_base()
        for count in (self.limit, self.limit - 1):
            with self.subTest(count=count):
                self.data["warnings"] = count
                self.baseline.write_text(json.dumps(self.data))
                result, report = self.run_gate(count)
                self.assertEqual(result.returncode, 0, result.stdout)
                self.assertEqual(report["gate"], "PASS")

    def test_command_rollout_cannot_raise_baseline(self):
        self.set_rollout_base()
        self.data["warnings"] = self.limit + 1
        self.baseline.write_text(json.dumps(self.data))
        result, report = self.run_gate(self.limit + 1)
        self.assertEqual(result.returncode, 1, result.stdout)
        self.assertIn("baseline increase", report["error"])

    def test_command_rollout_cannot_change_other_environment_fields(self):
        self.set_rollout_base()
        self.data["runner"] = self.env["RUNNER_OS"] = "Windows"
        self.baseline.write_text(json.dumps(self.data))
        result, report = self.run_gate()
        self.assertEqual(result.returncode, 1, result.stdout)
        self.assertIn("environment change requires a separate rollout", report["error"])

    def test_command_rollout_requires_exact_pair_and_declaration(self):
        self.set_rollout_base()
        undeclared = self.data.copy()
        old = undeclared.pop("command_rollout_from")
        wrong = old.replace("--all-targets", "--lib")
        for data in (undeclared, dict(self.data, command_rollout_from=wrong)):
            with self.subTest(data=data):
                self.baseline.write_text(json.dumps(data))
                result, report = self.run_gate()
                self.assertEqual(result.returncode, 1, result.stdout)
                self.assertIn("environment change requires a separate rollout", report["error"])

        self.set_rollout_base(wrong)
        self.data["command_rollout_from"] = wrong
        self.baseline.write_text(json.dumps(self.data))
        result, report = self.run_gate()
        self.assertEqual(result.returncode, 1, result.stdout)
        self.assertIn("environment change requires a separate rollout", report["error"])

    def test_reviewed_decrease_and_initial_baseline_are_allowed(self):
        self.data["warnings"] = self.limit - 1
        self.baseline.write_text(json.dumps(self.data))
        self.assertEqual(self.run_gate(self.limit - 1)[0].returncode, 0)
        self.git("rm", "--cached", "scripts/clippy_warning_baseline.json")
        (self.root / "placeholder").write_text("bootstrap")
        self.git("add", "placeholder")
        self.git("commit", "-qm", "without baseline")
        self.base = self.git("rev-parse", "HEAD")
        self.assertEqual(self.run_gate(self.limit - 1)[0].returncode, 0)

    def test_bad_base_and_invalid_baseline_fail_closed(self):
        self.base = "missing"
        self.assertEqual(self.run_gate()[0].returncode, 1)
        self.base = self.git("rev-parse", "HEAD")
        for count in (True, -1, str(self.limit)):
            self.data["warnings"] = count
            self.baseline.write_text(json.dumps(self.data))
            self.assertEqual(self.run_gate()[0].returncode, 1)

    def write_source(self, relative, value):
        path = self.root / relative
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(value)

    def commit_sources(self):
        self.git("add", "src")
        self.git("commit", "-qm", "sources")
        return self.git("rev-parse", "HEAD")

    def warning(self, line, *, path="src/lib.rs", lint="clippy::double_parens", target_kind="lib",
                start=1, end=4, related=None, lines=None):
        primary = dict(file_name=path, line_start=line, line_end=lines or line,
                       column_start=start, column_end=end, is_primary=True)
        spans = [primary]
        if related:
            spans.append(dict(primary, line_start=related, line_end=related, is_primary=False))
        return {"reason": "compiler-message", "manifest_path": str(self.root / "Cargo.toml"),
                "target": {"src_path": str(self.root / "src/lib.rs"), "kind": [target_kind]},
                "message": {"level": "warning", "code": {"code": lint}, "spans": spans}}

    def diff_gate(self, *messages):
        return self.run_gate(payload=stream(*messages, {"reason": "build-finished", "success": True}), diff=True)

    def test_diff_bad_base_or_incomplete_diagnostics_does_not_pass(self):
        self.write_source("src/lib.rs", "pub fn existing() {}\n")
        self.base = self.commit_sources()
        result, report = self.run_gate(payload=stream(self.warning(1)), diff=True)
        self.assertEqual(result.returncode, 1)
        self.assertEqual(report["diff_gate"], "FAIL")
        self.assertIn("missing build-finished", report["error"])
        self.base = "not-a-commit"
        result, report = self.diff_gate()
        self.assertEqual(result.returncode, 1)
        self.assertEqual(report["diff_gate"], "FAIL")

    def test_diff_counts_only_primary_clippy_diagnostics_on_added_or_edited_production_lines(self):
        self.write_source("src/lib.rs", "pub fn existing() {}\npub fn edited() {}\n")
        self.base = self.commit_sources()
        self.write_source("src/lib.rs", "pub fn existing() {}\npub fn edited() { let x = 1; }\n")
        self.write_source("src/added.rs", "pub fn added() {}\n")
        self.commit_sources()
        unchanged = self.warning(1, related=2)
        rustc = self.warning(2, lint="dead_code")
        result, report = self.diff_gate(unchanged, rustc)
        self.assertEqual(result.returncode, 0, result.stdout)
        self.assertEqual(report["warnings"], 2)
        self.assertEqual(report["diff_warnings"], 0)
        edited = self.warning(2)
        result, report = self.diff_gate(unchanged, rustc, edited, edited, self.warning(1, path="src/added.rs"))
        self.assertEqual(result.returncode, 1)
        self.assertEqual(report["warnings"], 5)
        self.assertEqual(report["diff_warnings"], 2)
        self.assertEqual(report["gate"], "PASS")
        self.assertEqual(report["diff_gate"], "FAIL")
        self.assertIn("src/lib.rs:2", result.stdout)
        self.assertIn("src/added.rs:1", result.stdout)

    def test_diff_excludes_test_targets_inline_tests_and_inherited_test_modules(self):
        self.write_source("src/lib.rs", '#[cfg(test)]\nmod fixtures;\n')
        self.write_source("src/fixtures.rs", "fn probe() {}\n")
        self.base = self.commit_sources()
        self.write_source("src/fixtures.rs", "fn probe() { drop(()); }\n")
        self.write_source("src/lib.rs", '''#[cfg(test)]
mod fixtures;
#[cfg(test)]
mod internal {
    fn inline_probe() {}
}
#[test]
fn standalone() {}
#[cfg(test)] fn same_line() {} pub fn live() {}
''')
        self.commit_sources()
        result, report = self.diff_gate(
            self.warning(1, path="src/fixtures.rs"),
            self.warning(5, start=5, end=7),
            self.warning(8),
            self.warning(9, start=14, end=16),
            self.warning(9, start=32, end=35, target_kind="test"),
        )
        self.assertEqual(result.returncode, 0, result.stdout)
        self.assertEqual(report["diff_warnings"], 0)
        result, report = self.diff_gate(self.warning(9, start=32, end=35))
        self.assertEqual(result.returncode, 1)
        self.assertEqual(report["diff_warnings"], 1)

    def test_diff_does_not_hide_a_shared_source_with_a_production_mount(self):
        self.write_source("src/lib.rs", """#[cfg(test)]
#[path = "shared.rs"]
mod fixtures;
#[cfg(not(test))]
#[path = "shared.rs"]
mod live;
""")
        self.write_source("src/shared.rs", "fn probe() {}\n")
        self.commit_sources()
        result, report = self.diff_gate(self.warning(1, path="src/shared.rs"))
        self.assertEqual(result.returncode, 1)
        self.assertEqual(report["diff_warnings"], 1)

    def test_diff_uses_rust_source_even_when_git_attributes_disable_text_diffs(self):
        (self.root / ".gitattributes").write_text("*.rs -diff\n")
        self.git("add", ".gitattributes")
        self.write_source("src/lib.rs", "pub fn demo() {}\n")
        self.base = self.commit_sources()
        self.write_source("src/lib.rs", "pub fn demo() { drop(()); }\n")
        self.commit_sources()
        result, report = self.diff_gate(self.warning(1))
        self.assertEqual(result.returncode, 1, result.stdout)
        self.assertEqual(report["diff_warnings"], 1)

    def test_diff_renames_do_not_turn_moved_unchanged_lines_into_new_code(self):
        self.write_source("src/original.rs", "pub fn existing() {}\n" * 20)
        self.base = self.commit_sources()
        self.git("mv", "src/original.rs", "src/replacement.rs")
        self.commit_sources()
        result, report = self.diff_gate(self.warning(1, path="src/replacement.rs"))
        self.assertEqual(result.returncode, 0, result.stdout)
        self.assertEqual(report["diff_warnings"], 0)

    def test_diff_malformed_warning_or_modified_checkout_does_not_pass(self):
        self.write_source("src/lib.rs", "pub fn demo() {}\n")
        self.commit_sources()
        broken = self.warning(1)
        del broken["message"]["spans"][0]["line_end"]
        result, report = self.diff_gate(broken)
        self.assertEqual(result.returncode, 1)
        self.assertEqual(report["diff_gate"], "FAIL")
        self.write_source("src/lib.rs", "pub fn different() {}\n")
        result, report = self.diff_gate(self.warning(1))
        self.assertEqual(result.returncode, 1)
        self.assertIn("source differs", report["error"])
