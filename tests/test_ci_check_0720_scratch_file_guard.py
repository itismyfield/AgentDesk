import subprocess
import tempfile
import unittest
from pathlib import Path

from tests.test_ci_script_check_shards import clean_env, contracts_blocks


class ScratchGuardTrackedLookup(unittest.TestCase):
    def test_nested_scratch_lookup_reports_violation_without_listing_ordinary_paths(self) -> None:
        block = contracts_blocks(__file__)["Scratch file guard"]
        with tempfile.TemporaryDirectory() as tmp:
            repo, log = Path(tmp) / "repo", Path(tmp) / "git.out"
            (repo / "dir with space").mkdir(parents=True)
            (repo / "ordinary.txt").write_text("keep\n", encoding="utf-8")
            (repo / "dir with space/pr-body.md").write_text("body\n", encoding="utf-8")
            subprocess.run(["git", "init", "-q", str(repo)], check=True)
            subprocess.run(["git", "-C", str(repo), "add", "-A"], check=True)
            stub = f'git() {{ command git "$@" | tee -a "{log}"; }}\n'
            done = subprocess.run(
                ["bash", "--noprofile", "--norc", "-euo", "pipefail", "-c", stub + block],
                cwd=repo, env=clean_env(), capture_output=True, text=True, timeout=60,
            )
            listed_paths = log.read_bytes().split(b"\0") if log.exists() else []
        self.assertEqual(done.returncode, 1, done.stdout + done.stderr)
        self.assertEqual(done.stdout, "ERROR: Scratch file detected below repository root: dir with space/pr-body.md\n")
        self.assertNotIn(b"ordinary.txt", listed_paths)
