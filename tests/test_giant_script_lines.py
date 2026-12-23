from __future__ import annotations

import io
import subprocess
import tempfile
import unittest
from contextlib import redirect_stderr
from pathlib import Path
from unittest.mock import patch

from scripts import check_giant_script_lines as check


class GiantScriptLinesTest(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name)
        subprocess.run(["git", "init", "-q", self.root], check=True)
        self.write(check.REGISTRY, b"[script_line_caps]\n")

    def write(self, rel, body):
        path = self.root / rel
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(body)

    def stage(self, *paths):
        subprocess.run(["git", "add", "--", *paths], cwd=self.root, check=True)

    def git(self, *args):
        subprocess.run(["git", "-c", "user.name=Test", "-c", "user.email=test@example.org",
                        "-c", "commit.gpgsign=false", *args], cwd=self.root, check=True, capture_output=True)

    def commit(self):
        self.git("add", "-A")
        self.git("commit", "--allow-empty", "-qm", "fixture")

    def test_over_limit_scripts_may_stay_or_shrink_but_not_grow(self):
        registered, unregistered = "scripts/a.py", "scripts/nested/b.sh"
        self.write(check.REGISTRY, f'[script_line_caps]\n"{registered}" = 1000\n'.encode())
        for change, size in (("below", 999), ("cross", 1001), ("same", 1001), ("grow", 1002), ("shrink", 1001)):
            with self.subTest(change=change):
                for path in (registered, unregistered):
                    self.write(path, b"x\r\n" * (size - 1) + b"x")
                self.commit()
                self.assertEqual(check.problems(self.root), [
                    f"{registered}: {size} lines exceed registered cap 1000",
                    f"{unregistered}: {size} lines; giant script missing from {check.REGISTRY}",
                ] if change in {"cross", "grow"} else [])

    def test_merge_inherits_excess_only_from_first_parent(self):
        path = "scripts/tool.sh"
        self.write(path, b"x\n" * 999)
        self.commit()
        self.git("checkout", "-qb", "other-parent")
        self.write("other", b"other")
        self.commit()
        self.git("checkout", "-q", "-")
        self.write(path, b"x\n" * 1000)
        self.commit()
        self.git("branch", "giant-parent")
        self.git("merge", "--no-ff", "--no-edit", "other-parent")
        self.assertEqual(check.problems(self.root), [])
        self.git("checkout", "-q", "other-parent")
        self.git("merge", "--no-ff", "--no-edit", "giant-parent")
        self.assertEqual(check.problems(self.root), [f"{path}: 1000 lines; giant script missing from {check.REGISTRY}"])

    def test_missing_parent_scripts_and_shallow_history_fail_closed(self):
        path, was_dir = "scripts/new.sh", "scripts/tree.py"
        self.write(check.REGISTRY, f'[script_line_caps]\n"{was_dir}" = 2\n'.encode())
        self.write(f"{was_dir}/entry", b"x")
        self.commit()
        (self.root / was_dir).rename(self.root / "old")
        self.write(path, b"x\n" * 1000)
        self.write(was_dir, b"x\n" * 3)
        self.commit()
        expected = [f"{path}: 1000 lines; giant script missing from {check.REGISTRY}",
                    f"{was_dir}: 3 lines exceed registered cap 2"]
        self.assertEqual(check.problems(self.root), expected)
        self.commit()
        with tempfile.TemporaryDirectory() as shallow:
            self.git("clone", "-q", "--depth=1", self.root.as_uri(), shallow)
            self.assertEqual(check.problems(Path(shallow)), expected)

    def test_counts_nested_python_and_root_shell_at_the_threshold(self):
        for path in ("scripts/deep/next/check.py", "scripts/check.sh"):
            with self.subTest(path=path):
                self.write(path, b"x\n" * 998 + b"x")
                self.stage(path)
                with patch.object(subprocess, "run", wraps=subprocess.run) as git:
                    self.assertEqual(check.problems(self.root), [])
                self.assertEqual([call.args[0][1] for call in git.call_args_list], ["ls-files"])
                self.write(path, b"x\n" * 999 + b"x")
                output = io.StringIO()
                with redirect_stderr(output):
                    self.assertEqual(check.main(self.root), 1)
                self.assertIn(f"{path}: 1000 lines; giant script missing", output.getvalue())
                self.write(path, b"x\n")

    def test_exact_cap_passes_but_growth_fails(self):
        path = "scripts/tool.py"
        self.write(check.REGISTRY, f'[script_line_caps]\n"{path}" = 1000\n'.encode())
        self.write(path, b"x\r\n" * 1000)
        self.stage(path)
        self.assertEqual(check.problems(self.root), [])
        self.write(path, b"x\r\n" * 1000 + b"x")
        self.assertEqual(check.problems(self.root), [f"{path}: 1001 lines exceed registered cap 1000"])

    def test_ignores_non_script_extensions_other_roots_and_untracked_files(self):
        tracked = ("scripts/long.rs", "scripts/long.py.txt", "tests/long.sh")
        for path in (*tracked, "scripts/untracked.py"):
            self.write(path, b"x\n" * 1001)
        self.stage(*tracked)
        self.assertEqual(check.problems(self.root), [])

    def test_rejects_caps_for_retired_or_out_of_scope_paths(self):
        self.write("scripts/not-a-script.rs", b"x\n" * 1001)
        self.stage("scripts/not-a-script.rs")
        self.write(check.REGISTRY, b'[script_line_caps]\n"scripts/deleted.sh"=1000\n"scripts/not-a-script.rs"=1001\n')
        self.assertEqual(check.problems(self.root), [
            f"scripts/{file}: registered cap does not name a tracked Shell or Python script"
            for file in ("deleted.sh", "not-a-script.rs")
        ])
