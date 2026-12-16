from __future__ import annotations

import io
import subprocess
import tempfile
import unittest
from contextlib import redirect_stderr
from pathlib import Path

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

    def test_counts_nested_python_and_root_shell_at_the_threshold(self):
        for path in ("scripts/deep/next/check.py", "scripts/check.sh"):
            with self.subTest(path=path):
                self.write(path, b"x\n" * 998 + b"x")
                self.stage(path)
                self.assertEqual(check.problems(self.root), [])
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
