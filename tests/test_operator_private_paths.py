from __future__ import annotations

import json
from pathlib import Path
import subprocess
import sys
from tempfile import TemporaryDirectory
import unittest


SCRIPT = Path(__file__).resolve().parents[1] / "scripts/check_operator_private_paths.py"


class OperatorPrivatePathsTest(unittest.TestCase):
    def test_git_index_boundary_and_inspection_failure(self) -> None:
        with TemporaryDirectory() as temp:
            repo = Path(temp)
            subprocess.run(["git", "init", "-q"], cwd=repo, check=True, capture_output=True)
            private = Path("routines/personal routine.js")
            (repo / private.parent).mkdir()
            (repo / private).write_text("// Private routine.\n", encoding="utf-8")
            (repo / ".gitignore").write_text("/routines/\n", encoding="utf-8")

            def run_guard(root: Path) -> subprocess.CompletedProcess[str]:
                return subprocess.run(
                    [sys.executable, str(SCRIPT), "--repo-root", str(root)],
                    capture_output=True, text=True, check=False,
                )

            untracked = run_guard(repo)
            self.assertEqual(untracked.returncode, 0, untracked.stderr)

            subprocess.run(["git", "add", "-f", "--", private.as_posix()],
                           cwd=repo, check=True, capture_output=True)
            tracked = run_guard(repo)
            self.assertEqual(tracked.returncode, 1, tracked.stdout + tracked.stderr)
            self.assertIn(json.dumps(private.as_posix()), tracked.stderr)

            failed = run_guard(repo / "missing")
            self.assertEqual(failed.returncode, 2, failed.stdout + failed.stderr)
            self.assertIn("cannot inspect Git index", failed.stderr)


if __name__ == "__main__":
    unittest.main()
