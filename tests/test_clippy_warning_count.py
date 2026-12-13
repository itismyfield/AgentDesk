import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

from scripts.check_clippy_warning_count import warnings


ROOT = Path(__file__).resolve().parents[1]
RUSTC = "rustc 1.94.1 (e408947bf 2026-03-25)\nrelease: 1.94.1\nhost: x86_64-unknown-linux-gnu\ncommit-hash: e408947bfd200af42db322daf0fadfe7e26d3bd1\n"
CLIPPY = "clippy 0.1.94 (e408947bf 2026-03-25)\n"
FINISHED = {"reason": "build-finished", "success": True}


def stream(*events):
    return "\n".join(json.dumps(event) for event in events)


def warning(path, start, end=None, *, primary=True):
    return {"reason": "compiler-message",
            "message": {"level": "warning", "message": "test lint", "code": {"code": "clippy::fixture"},
                        "spans": [{"file_name": str(path), "line_start": start,
                                   "line_end": end if end is not None else start, "is_primary": primary}]}}


class WarningCountTest(unittest.TestCase):
    def test_valid_zero_and_warning_count(self):
        event = warning("src/old.rs", 1)
        self.assertEqual(warnings(iter([json.dumps(FINISHED)])), [])
        self.assertEqual(len(warnings(iter(stream(event, event, FINISHED).splitlines()))), 2)

    def test_invalid_is_not_zero(self):
        for text in ("", "garbage", "[]", stream({"reason": "build-finished", "success": False}),
                     stream({"reason": "compiler-message"}),
                     stream({"reason": "compiler-message", "message": {"level": "error"}}, FINISHED),
                     stream(FINISHED, FINISHED)):
            with self.subTest(text=text), self.assertRaises((ValueError, KeyError, TypeError)):
                warnings(iter(text.splitlines()))


class WarningGateTest(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name)
        self.git("init", "-q", "-b", "main")
        self.git("config", "user.name", "Fixture")
        self.git("config", "user.email", "fixture@example.invalid")
        self.git("config", "commit.gpgsign", "false")
        self.source = self.root / "src" / "old.rs"
        self.source.parent.mkdir()
        self.original = "".join(f"line {i}\n" for i in range(1, 41))
        self.source.write_text(self.original)
        self.commit()
        self.base = self.git("rev-parse", "HEAD")
        bin_dir = self.root / "bin"
        bin_dir.mkdir()
        for name, variable in (("rustc", "RUSTC_VERSION"), ("cargo", "CLIPPY_VERSION")):
            path = bin_dir / name
            path.write_text('#!/bin/sh\nprintf "%s" "$' + variable + '"\n')
            path.chmod(0o755)
        self.env = dict(os.environ, PATH=f"{bin_dir}{os.pathsep}{os.environ['PATH']}",
                        RUSTC_VERSION=RUSTC, CLIPPY_VERSION=CLIPPY, RUNNER_OS="Linux")

    def git(self, *args):
        return subprocess.check_output(["git", "-C", str(self.root), *args], text=True).strip()

    def commit(self):
        self.git("add", "src")
        self.git("commit", "-qm", "fixture")

    def change(self, source=None):
        (source or self.source).write_text(self.original.replace("line 10\n", "changed 10\n"))
        self.commit()

    def run_gate(self, *messages, payload=None):
        diagnostics = self.root / "diagnostics.jsonl"
        diagnostics.write_text(payload if payload is not None else stream(*messages, FINISHED))
        report_path = self.root / "report.json"
        result = subprocess.run([sys.executable, str(ROOT / "scripts/check_clippy_warning_count.py"),
                                 "--input", str(diagnostics), "--output", str(report_path), "--base-ref", self.base],
                                cwd=self.root, env=self.env, capture_output=True, text=True)
        return result.returncode, json.loads(report_path.read_text())

    def test_only_added_or_modified_primary_lines_fail(self):
        self.change()
        cases = [
            ("unchanged line", [warning("src/old.rs", 1)] * 350, 0),
            ("changed secondary only", [warning("src/old.rs", 10, primary=False)], 0),
            ("changed primary", [warning("src/old.rs", 10)], 1),
            ("multi-line primary", [warning(self.source, 9, 11)], 1),
            ("not in the repo", [warning("/tmp/external.rs", 10)], 0),
        ]
        for label, messages, expected in cases:
            with self.subTest(label=label):
                rc, report = self.run_gate(*messages)
                self.assertEqual(rc, expected, report)
                self.assertTrue(report["valid"])
                self.assertEqual(report["warnings"], len(messages))
                self.assertEqual(report["changed_warnings"], expected)
                self.assertEqual(report["comparison_base"], self.base)

    def test_rename_preserves_unchanged_lines_not_changed_ones(self):
        renamed = self.source.with_name("새 이름.rs")
        self.git("mv", str(self.source), str(renamed))
        self.change(renamed)
        rel = renamed.relative_to(self.root).as_posix()
        old = warning(rel, 3)
        self.assertEqual(self.run_gate(old)[0], 0)
        rc, report = self.run_gate(old, warning(rel, 10))
        self.assertEqual(rc, 1, report)
        self.assertEqual(report["changed_warnings"], 1)
        self.assertEqual(report["findings"][0]["spans"], [{"file": rel, "line_start": 10, "line_end": 10}])

    def test_deletion_alone_does_not_gate_shifted_lines(self):
        self.source.write_text(self.original.replace("line 10\n", ""))
        self.commit()
        self.assertEqual(self.run_gate(warning("src/old.rs", 10))[0], 0)

    def test_diff_anchor_is_the_merge_base_not_the_tip_of_the_other_branch(self):
        base = self.base
        self.change()
        head = self.git("rev-parse", "HEAD")
        self.git("switch", "-qc", "other", base)
        self.source.write_text(self.original.replace("line 30\n", "other edit\n"))
        self.commit()
        self.base = self.git("rev-parse", "HEAD")
        self.git("switch", "-q", "--detach", head)
        rc, report = self.run_gate(warning("src/old.rs", 30))
        self.assertEqual(rc, 0, report)
        self.assertEqual(report["comparison_base"], base)

    def test_invalid_stream_span_toolchain_and_base_fail_closed(self):
        self.change()
        bad_span = warning("src/old.rs", True)
        for payload in ("garbage", stream(bad_span, FINISHED), stream(FINISHED, FINISHED)):
            with self.subTest(payload=payload):
                rc, report = self.run_gate(payload=payload)
                self.assertEqual(rc, 1, report)
                self.assertFalse(report["valid"])
        self.env["CLIPPY_VERSION"] = CLIPPY.replace("e408947bf", "000000000")
        self.assertFalse(self.run_gate()[1]["valid"])
        self.env["CLIPPY_VERSION"] = CLIPPY
        self.base = "no-such-commit"
        self.assertFalse(self.run_gate()[1]["valid"])


if __name__ == "__main__":
    unittest.main()
