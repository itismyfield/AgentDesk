from __future__ import annotations

import json
from pathlib import Path
import subprocess
import sys
from tempfile import TemporaryDirectory
import unittest


SCRIPT = Path(__file__).resolve().parents[1] / "scripts/check_repo_agent_contract_files.py"


class RepoAgentContractFilesTest(unittest.TestCase):
    def test_tracked_contract_file_fails_and_untracked_copy_passes(self) -> None:
        with TemporaryDirectory() as temp:
            repo = Path(temp)
            subprocess.run(["git", "init", "-q"], cwd=repo, check=True, capture_output=True)

            def run_guard(root: Path) -> subprocess.CompletedProcess[str]:
                return subprocess.run(
                    [sys.executable, str(SCRIPT), "--repo-root", str(root)],
                    capture_output=True,
                    text=True,
                    check=False,
                )

            (repo / "CLAUDE.md").write_text("repo contract\n", encoding="utf-8")
            untracked = run_guard(repo)
            self.assertEqual(untracked.returncode, 0, untracked.stderr)

            subprocess.run(["git", "add", "--", "CLAUDE.md"], cwd=repo, check=True, capture_output=True)
            tracked = run_guard(repo)
            self.assertEqual(tracked.returncode, 1, tracked.stdout + tracked.stderr)
            self.assertIn(json.dumps("CLAUDE.md"), tracked.stderr)

            nested = repo / "docs" / "AGENTS.md"
            nested.parent.mkdir()
            nested.write_text("nested contract\n", encoding="utf-8")
            subprocess.run(["git", "add", "--", "docs/AGENTS.md"], cwd=repo, check=True, capture_output=True)
            nested_tracked = run_guard(repo)
            self.assertEqual(nested_tracked.returncode, 1, nested_tracked.stdout + nested_tracked.stderr)
            self.assertIn(json.dumps("docs/AGENTS.md"), nested_tracked.stderr)

            failed = run_guard(repo / "missing")
            self.assertEqual(failed.returncode, 2, failed.stdout + failed.stderr)
            self.assertIn("cannot inspect Git index", failed.stderr)


if __name__ == "__main__":
    unittest.main()
