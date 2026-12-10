"""Rust comment removal and diff guard CLI contracts."""

from __future__ import annotations

import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[1]


class StripCommentsTests(unittest.TestCase):
    def test_removes_only_unprotected_comments_and_is_idempotent(self) -> None:
        source = """\
/*
 * Copyright (c) 2026 Example Authors
 * Licensed under the MIT license.
 */

// SPDX-License-Identifier: MIT
//! crate doc
/// function doc
/** block doc */
fn main() {
    let url = "https://example.invalid//path";
    let raw = cr#"// raw /* content */

    "#;
    let slash = '/';
    // SAFETY: the pointer is valid.
    // cfg-test-in-crate: allow fixture boundary
    // CONSUMED-BY: decorative text
    let _ = (url, raw, slash); // ordinary trailing
    /* nested /* inner */ comment */
}
"""
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "probe.rs"
            path.write_text(source, encoding="utf-8")

            def run(*args: str) -> subprocess.CompletedProcess[str]:
                return subprocess.run(
                    [sys.executable, str(REPO_ROOT / "scripts" / "strip_comments.py"), str(path), *args],
                    capture_output=True, text=True, check=False,
                )

            check = run("--check")
            self.assertEqual(check.returncode, 1, check.stderr)
            self.assertIn(f"{path}:7", check.stdout)
            self.assertIn(f"{path}:18", check.stdout)
            self.assertEqual(path.read_text(), source)
            self.assertEqual((first := run()).returncode, 0, first.stderr)
            stripped = path.read_text()
            expected = source.replace(
                "//! crate doc\n/// function doc\n/** block doc */\n", ""
            ).replace(
                "    // CONSUMED-BY: decorative text\n", ""
            ).replace(
                " // ordinary trailing", ""
            ).replace(
                "    /* nested /* inner */ comment */\n", ""
            )
            self.assertEqual(stripped, expected)
            self.assertEqual(run("--check").returncode, 0)
            self.assertEqual(run().returncode, 0)
            self.assertEqual(path.read_text(), stripped)


class GitGateTests(unittest.TestCase):
    def setUp(self) -> None:
        self._tmp = tempfile.TemporaryDirectory(prefix="new-rust-comments-")
        self.root = Path(self._tmp.name)
        self.addCleanup(self._tmp.cleanup)
        (self.root / "scripts").mkdir()
        for name in (
            "check_new_file_comment_ratio.py",
            "check_comment_only_change.py",
            "strip_comments.py",
            "generate_cli_reference.py",
            "generate_env_reference.py",
            "env_descriptions.py",
            "generate_inventory_docs.py",
            "rust_cfg.py",
            "comment_markers.txt",
            "rust_lex.py",
        ):
            (self.root / "scripts" / name).write_bytes(
                (REPO_ROOT / "scripts" / name).read_bytes()
            )
        self.git("init", "-q", "-b", "main")
        self.git("config", "user.email", "gate@example.invalid")
        self.git("config", "user.name", "gate")

    def git(self, *args: str) -> str:
        return subprocess.run(
            ["git", "-C", str(self.root), *args],
            check=True, capture_output=True, text=True,
        ).stdout

    def write(self, rel: str, body: str) -> None:
        target = self.root / rel
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_text(body, encoding="utf-8")

    def commit(self, message: str) -> str:
        self.git("add", "-A")
        self.git("commit", "-q", "-m", message)
        return self.git("rev-parse", "HEAD").strip()

    def run_gate(self, base: str, head: str | None = "HEAD") -> subprocess.CompletedProcess[str]:
        return subprocess.run(
            [
                sys.executable,
                str(self.root / "scripts" / "check_new_file_comment_ratio.py"),
                "--base-ref", base,
                *(() if head is None else ("--head-ref", head)),
            ],
            cwd=self.root,
            env={**os.environ, "PYTHONDONTWRITEBYTECODE": "1"},
            capture_output=True, text=True, check=False,
        )

    def test_added_comment_fails_even_with_code_or_unrelated_deletions(self) -> None:
        self.write("src/old.rs", "// old prose\nfn old() {}\n")
        base = self.commit("seed")
        self.write("src/old.rs", "fn old() {}\n")
        self.write("tests/probe.rs", "fn new() {} // ordinary trailing\n")
        self.commit("add a Rust test and delete old prose")
        result = self.run_gate(base)
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertIn("tests/probe.rs:1", result.stdout)

    def test_exceptions_and_raw_literal_in_working_tree_pass(self) -> None:
        self.write("src/probe.rs", 'fn probe() { let _ = r#"\nold data\n"#; }\n')
        base = self.commit("seed")
        self.write(
            "src/probe.rs",
            '// SPDX-License-Identifier: MIT\n'
            '// SAFETY: the pointer is valid.\n'
            '// cfg-test-in-crate: allow fixture boundary\n'
            '#[derive(clap::Parser)]\nstruct Args {\n    /// Help shown by clap.\n    flag: bool,\n}\n'
            'fn probe() { let _ = r#"\n// raw string data\n"#; }\n',
        )
        result = self.run_gate(base, head=None)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)

    def test_deletion_and_pure_rename_pass(self) -> None:
        self.write("src/old.rs", "// old prose\nfn old() { /* delete */ } // keep\n")
        self.write("src/rename.rs", "//! grandfathered header\nfn moved() {}\n")
        base = self.commit("seed")
        self.write("src/old.rs", "fn old() {} // keep\n")
        self.git("mv", "src/rename.rs", "src/moved.rs")
        self.commit("delete prose and rename source")
        result = self.run_gate(base)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)

    def test_added_rows_inside_existing_block_comment_fail(self) -> None:
        self.write("src/probe.rs", "/* existing\n   comment */\nfn probe() {}\n")
        base = self.commit("seed")
        self.write("src/probe.rs", "/* existing\n   new line\n   comment */\nfn probe() {}\n")
        self.commit("extend the block")
        result = self.run_gate(base)
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertIn("src/probe.rs:2", result.stdout)

    def test_unresolvable_base_exits_two(self) -> None:
        self.commit("seed")
        result = self.run_gate("no-such-ref")
        self.assertEqual(result.returncode, 2, result.stdout + result.stderr)
        self.assertIn("ERROR:", result.stderr)


if __name__ == "__main__":
    unittest.main()
