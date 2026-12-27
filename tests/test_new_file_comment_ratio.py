"""New comment diff guard CLI contracts."""

from __future__ import annotations

import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[1]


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

    def test_port_marker_requires_nightly_port_number_on_same_line(self) -> None:
        self.write("src/probe.rs", "fn probe() {}\n")
        base = self.commit("seed")
        self.write("src/probe.rs", "const PORT: u16 = 8791; // port for the fixture\n")
        result = self.run_gate(base, head=None)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.write(
            "src/probe.rs",
            "const PORT: u16 = 8799;\n// port selection follows the configuration.\n",
        )
        result = self.run_gate(base, head=None)
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertIn("src/probe.rs:2", result.stdout)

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

    def test_added_typescript_comments_fail_but_addresses_and_tool_markers_pass(self) -> None:
        name = "dashboard/src/View.tsx"
        self.write(name, "export const old = 1; // old prose\n")
        self.write("dashboard/src/api.ts", "export {};\n")
        base = self.commit("seed")
        clean = (
            "// @vitest-environment happy-dom\n"
            "// SPDX-License-Identifier: MIT\n"
            '/// <reference types="vite/client" />\n'
            "const load = () => import(/* @vite-ignore */ `https://${host + `//${port}`}//x`);\n"
            "const pattern = /https?:\\/\\/[/\"']/;\n"
            "// @ts-expect-error untyped\n"
            "const pick = <T,>(items: T[]) => items.length / 2;\n"
            "// eslint-disable-next-line no-console\n"
            'const view = <Link<string> href="https://a.invalid//b">it\'s https://a.invalid {"//"}</Link>;\n'
            "export const old = 1; // old prose\n"
        )
        self.write(name, clean)
        result = self.run_gate(base, head=None)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.write(name, clean + "const next = (\n  <p>\n    {/* prose */}\n  </p>\n); // trailing\n")
        self.write("dashboard/src/api.ts", "/** doc */\nexport {};\n")
        self.commit("add TypeScript prose")
        result = self.run_gate(base)
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertEqual(result.stdout.splitlines()[:-1], [
            f"{name}:13: new comment", f"{name}:15: new comment", "dashboard/src/api.ts:1: new comment",
        ])

    def run_added(self, name: str, source: str) -> subprocess.CompletedProcess[str]:
        base = self.commit("seed")
        self.write(name, source)
        return self.run_gate(base, head=None)

    def test_tsx_type_argument_comment(self) -> None:
        r = self.run_added("dashboard/src/Box.tsx", (
            "function Box<T>() { return null }\n"
            "export const view = <Box< /* prose */ string> />;\n"
            'export const nested = <Box<Map<"a>b", () => void>> key="//">{1}</Box /* closing */>;\n'
        ))
        self.assertEqual(r.returncode, 1, r.stdout + r.stderr)
        self.assertIn("Box.tsx:2: new comment", r.stdout)
        self.assertIn("Box.tsx:3: new comment", r.stdout)

    def test_regex_after_block(self) -> None:
        r = self.run_added("dashboard/src/url.ts", (
            "export function log(): void {}\n"
            "/^\\//.test('input');\n"
            "switch (1) { case 1: {} /^\\//.test('input'); }\n"
        ))
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)

    def test_division_after_identifier(self) -> None:
        r = self.run_added("dashboard/src/half.ts", (
            "const of = 4;\n"
            "export const half = of / 2; // prose\n"
            "for (const item of /a\\//.exec('a/') ?? []) item;\n"
            "export const ratio = { valueOf: () => 4 } / 2; // object prose\n"
        ))
        self.assertEqual(r.returncode, 1, r.stdout + r.stderr)
        self.assertEqual(r.stdout.splitlines()[:-1], [
            "dashboard/src/half.ts:2: new comment", "dashboard/src/half.ts:4: new comment",
        ])

    def test_division_after_keyof_literal(self) -> None:
        r = self.run_added("dashboard/src/key.ts", "export const half = 4 as keyof { 4: string } / 2; // prose\n")
        self.assertEqual(r.returncode, 1, r.stdout + r.stderr)
        self.assertIn("dashboard/src/key.ts:1: new comment", r.stdout)

    def test_for_await_regex(self) -> None:
        r = self.run_added("dashboard/src/async.ts", (
            "export async function scan() {\n"
            "  for await (const item of /a\\//.exec('a/') ?? []) { void item; }\n"
            "}\n"
        ))
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)

    def test_for_binding_regex(self) -> None:
        r = self.run_added("dashboard/src/binding.ts",
                           "for (const { length } of /a\\//.exec('a/') ?? []) { void length; }\n")
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)

    def test_escaped_tsx_type_string(self) -> None:
        r = self.run_added("dashboard/src/Box.tsx", (
            "function Box<T>() { return null }\n"
            r'export const view = <Box<"a\"//b"> />;' "\n"
        ))
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)

    def test_comment_after_escaped_tsx_type_string(self) -> None:
        r = self.run_added("dashboard/src/Box.tsx", (
            "function Box<T>() { return null }\n"
            r'export const view = <Box<"a\"" /* prose */ | "b"> />;' "\n"
        ))
        self.assertEqual(r.returncode, 1, r.stdout + r.stderr)
        self.assertIn("dashboard/src/Box.tsx:2: new comment", r.stdout)

    def test_license_tag(self) -> None:
        r = self.run_added("dashboard/src/lib.ts", "/** @license MIT */\nexport {};\n")
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)

    def test_unresolvable_base_exits_two(self) -> None:
        self.commit("seed")
        result = self.run_gate("no-such-ref")
        self.assertEqual(result.returncode, 2, result.stdout + result.stderr)
        self.assertIn("ERROR:", result.stderr)


if __name__ == "__main__":
    unittest.main()
