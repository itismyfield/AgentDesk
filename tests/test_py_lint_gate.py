from __future__ import annotations

import json
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

from scripts.check_py_lint_gate import BASELINE, ROOT, scan


class PythonLintGateTests(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory(prefix="adk-py-lint-test-")
        self.addCleanup(temporary.cleanup)
        self.repo = Path(temporary.name)
        self.git("init", "-q")
        (self.repo / "scripts").mkdir()
        (self.repo / "tests").mkdir()

    def git(self, *args):
        subprocess.run(["git", *args], cwd=self.repo, check=True, capture_output=True, text=True)

    def write(self, path, text):
        (self.repo / path).write_text(text, encoding="utf-8")

    def baseline(self, entries):
        self.write(BASELINE, json.dumps(entries))

    def commit(self):
        self.git("add", "scripts", "tests")
        self.git("-c", "user.name=test", "-c", "user.email=test@example.invalid",
                 "-c", "commit.gpgsign=false", "commit", "-qm", "fixture")

    def gate(self):
        return subprocess.run(
            [sys.executable, str(ROOT / "scripts/check_py_lint_gate.py"), "--repo", str(self.repo),
             "--base-ref", "HEAD"],
            capture_output=True, text=True, check=False,
        )

    def test_import_bindings_follow_python_scopes(self):
        source = b"""import pathlib as path
import os
from collections import Counter as Exported
from typing import Literal
from uuid import UUID
from enum import Enum

__all__ = ["Exported"]

def formatter(os: "UUID") -> Literal["Enum"]:
    import ast as parser
    async def nested():
        return parser.parse(str(os)), path.Path(".")
    return nested
"""
        self.assertEqual(scan("test.py", source), [
            ("<module>: import os", 2),
            ("<module>: from enum import Enum", 6),
        ])

    def test_nested_shadow_does_not_count_as_use_of_the_module_import(self):
        source = b"""import os
import pathlib

class Example:
    import platform
    name = platform.system()
    def make(self):
        import os
        return os.fspath(pathlib.Path('.'))

def outer():
    import json
    def inner():
        return json.loads('{}')
    return inner
"""
        self.assertEqual(scan("test.py", source), [("<module>: import os", 1)])

    def test_comprehension_uses_and_shadowed_names_do_not_depend_on_compiler_lowering(self):
        source = b"""from pathlib import Path
import os
import json
import ast

paths = {i: Path(str(i)) for i in range(2)}
data = [(os, json.loads(os)) for os in ('{}',)]
get_names = lambda: [(ast, k) for ast in range(4) for k in range(ast)]
"""
        self.assertEqual(scan("test.py", source), [
            ("<module>: import os", 2),
            ("<module>: import ast", 4),
        ])

    def test_new_unused_import_fails_with_a_location_then_fix_passes(self):
        path = "tests/fixture.py"
        self.write(path, "print(1)\n")
        self.baseline({})
        self.commit()
        self.write(path, "import os\nprint(1)\n")
        bad = self.gate()
        self.assertEqual(bad.returncode, 1, bad.stdout + bad.stderr)
        self.assertIn("tests/fixture.py:1: unused-import: <module>: import os", bad.stdout)
        self.write(path, "import os\nprint(os.name)\n")
        good = self.gate()
        self.assertEqual(good.returncode, 0, good.stdout + good.stderr)

    def test_non_executed_source_reports_syntax_and_definition_errors(self):
        path = "scripts/fixture.py"
        self.write(path, "raise RuntimeError('must not execute')\n")
        self.baseline({})
        self.commit()
        clean = self.gate()
        self.assertEqual(clean.returncode, 0, clean.stdout + clean.stderr)
        for source in ["def bad(:\n", "def invalid():\n    nonlocal missing\n", "return 42\n"]:
            with self.subTest(source=source):
                self.write(path, source)
                bad = self.gate()
                self.assertEqual(bad.returncode, 1, bad.stdout + bad.stderr)
                self.assertIn("syntax-error", bad.stdout)

    def test_baseline_is_bound_to_existing_debt_and_must_shrink(self):
        path = "scripts/fixture.py"
        self.write(path, "import os\n")
        self.baseline({path: {"<module>: import os": 1}})
        self.commit()

        self.write(path, "import os\nimport sys\n")
        self.baseline({path: {"<module>: import os": 1, "<module>: import sys": 1}})
        growth = self.gate()
        self.assertEqual(growth.returncode, 1, growth.stdout + growth.stderr)
        self.assertIn("baseline increase: <module>: import sys (0 -> 1)", growth.stdout)

        self.write(path, "import os\nprint(os.name)\n")
        self.baseline({path: {"<module>: import os": 1}})
        stale = self.gate()
        self.assertEqual(stale.returncode, 1, stale.stdout + stale.stderr)
        self.assertIn("stale baseline: <module>: import os (0 < 1)", stale.stdout)
        self.baseline({})
        good = self.gate()
        self.assertEqual(good.returncode, 0, good.stdout + good.stderr)

    def test_first_baseline_cannot_add_new_violations(self):
        path = "scripts/fixture.py"
        self.write(path, "import os\n")
        self.commit()
        self.baseline({path: {"<module>: import os": 1}})
        initial = self.gate()
        self.assertEqual(initial.returncode, 0, initial.stdout + initial.stderr)
        self.write(path, "import os\nimport sys\n")
        self.baseline({path: {"<module>: import os": 1, "<module>: import sys": 1}})
        growth = self.gate()
        self.assertEqual(growth.returncode, 1, growth.stdout + growth.stderr)
        self.assertIn("baseline increase: <module>: import sys (0 -> 1)", growth.stdout)
