from __future__ import annotations

import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
from tempfile import TemporaryDirectory
import unittest


SCRIPT = Path(__file__).resolve().parents[1] / "scripts/check_operator_private_paths.py"


class OperatorPrivatePathsTest(unittest.TestCase):
    def test_git_index_boundary_and_inspection_failures(self) -> None:
        git = shutil.which("git")
        self.assertIsNotNone(git)
        cases = (("private-untracked", 0), ("private-tracked", 1),
                 ("nested-directory", 1), ("not-a-repository", 2),
                 ("git-unavailable", 2), ("git-failed", 2))
        private = ("routines/personal.js", "routines/with spaces.js", "routines/line\nbreak.js")
        for case, expected in cases:
            with self.subTest(case=case), TemporaryDirectory() as temp:
                root = Path(temp)
                repo = root / "repo"
                repo.mkdir()
                env = os.environ.copy()
                subprocess.run([git, "init", "-q", str(repo)], check=True, capture_output=True)
                (repo / ".gitignore").write_text("/routines/\n")
                (repo / "routines").mkdir()
                (repo / "routines/local.js").write_text("operator private\n")
                public = repo / "tests/fixtures/routines/example.js"
                public.parent.mkdir(parents=True)
                public.write_text("public fixture\n")
                subprocess.run([git, "-C", str(repo), "add", ".gitignore", "tests"],
                               check=True, capture_output=True)
                if expected == 1:
                    blob = subprocess.run([git, "-C", str(repo), "hash-object", "-w", "--stdin"],
                                          input=b"private\n", check=True, capture_output=True).stdout.strip().decode()
                    for name in private:
                        subprocess.run([git, "-C", str(repo), "update-index", "--add", "--cacheinfo",
                                        "100644", blob, name], check=True, capture_output=True)
                target = repo
                if case == "nested-directory":
                    target = public.parent
                if case == "not-a-repository":
                    target = root
                if case in {"git-unavailable", "git-failed"}:
                    binaries = root / "bin"
                    binaries.mkdir()
                    env["PATH"] = str(binaries)
                    if case == "git-failed":
                        fake_git = binaries / "git"
                        fake_git.write_text("#!/bin/sh\nprintf 'fixture git failure\\n' >&2\nexit 23\n")
                        fake_git.chmod(0o755)
                result = subprocess.run([sys.executable, str(SCRIPT), "--repo-root", str(target)],
                                        env=env, text=True, capture_output=True, check=False)
                self.assertEqual(result.returncode, expected, result.stdout + result.stderr)
                if expected == 1:
                    reported = [json.loads(line) for line in result.stderr.splitlines()[1:]]
                    self.assertEqual(set(reported), set(private))
                if expected == 2:
                    self.assertIn("cannot inspect", result.stderr)
                    self.assertNotIn("passed", result.stdout)


if __name__ == "__main__":
    unittest.main()
