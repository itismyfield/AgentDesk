import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

from tests.test_ci_script_check_shards import REPO_ROOT, clean_env, contracts_blocks


PORTABLE_PATH_CHECK = "Portable deployable path lint"
LIVE_TREE_PROBE = """\
import os, sys
from pathlib import Path
script, args = Path(sys.argv[0]), sys.argv[1:]
if script.name == "check-portable-paths.py":
    root = args[args.index("--root") + 1] if "--root" in args else "."
    if Path(root).resolve() == Path(os.environ["LIVE_TREE_ROOT"]) and args in ([], ["--root", root]):
        with open(os.environ["LIVE_TREE_LOG"], "a", encoding="utf-8") as log:
            log.write("scan\\n")
        if os.environ.get("LIVE_TREE_FAIL"):
            print("injected-stdout")
            print("injected-stderr", file=sys.stderr, flush=True)
            sys.stdout.flush()
            os._exit(1)
"""


class PortablePathLiveTreeScannedOnce(unittest.TestCase):
    def test_block_scans_live_tree_once_and_reports_cli_output_on_failure(self) -> None:
        body = contracts_blocks(__file__)[PORTABLE_PATH_CHECK]
        with tempfile.TemporaryDirectory() as tmp:
            (Path(tmp) / "sitecustomize.py").write_text(LIVE_TREE_PROBE, encoding="utf-8")
            for fail in ("", "1"):
                log = Path(tmp) / f"scans{fail}.log"
                done = subprocess.run(
                    ["bash", "--noprofile", "--norc", "-euo", "pipefail", "-c", body],
                    cwd=REPO_ROOT, capture_output=True, text=True, timeout=300,
                    env=clean_env(PYTHON=sys.executable, PYTHONPATH=tmp, LIVE_TREE_ROOT=str(REPO_ROOT.resolve()),
                                  LIVE_TREE_LOG=str(log), LIVE_TREE_FAIL=fail),
                )
                output = done.stdout + done.stderr
                with self.subTest(fail=bool(fail)):
                    self.assertEqual(done.returncode != 0, bool(fail), output[-4000:])
                    self.assertEqual(log.read_text(encoding="utf-8").splitlines(), ["scan"], output[-4000:])
                    if fail:
                        self.assertIn("test_default_deployable_surfaces_have_no_specific_user_home_literals", output)
                        self.assertIn("injected-stdout", output)
                        self.assertIn("injected-stderr", output)
