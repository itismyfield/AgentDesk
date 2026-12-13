import re
import subprocess
import sys
import unittest

from tests.test_ci_script_check_shards import REPO_ROOT, SCRIPT, clean_env, contracts_blocks, list_checks, listed


GIANT_DEADLINE_CHECK = "Giant deadline warning reporter contract"
GIANT_DEADLINE_ACS = [f"c1_{number:02d}" for number in range(1, 14)]


class GiantDeadlineReporterRegistration(unittest.TestCase):
    def test_reporter_suite_is_a_contracts_check(self) -> None:
        self.assertIn(("contracts", GIANT_DEADLINE_CHECK), listed(list_checks(SCRIPT)))

    def test_registered_block_runs_every_acceptance_test_unskipped(self) -> None:
        done = subprocess.run(
            ["bash", "--noprofile", "--norc", "-euo", "pipefail", "-c", contracts_blocks(__file__)[GIANT_DEADLINE_CHECK]],
            cwd=REPO_ROOT, env=clean_env(PYTHON=sys.executable), capture_output=True, text=True, timeout=300,
        )
        output = done.stdout + done.stderr
        self.assertEqual(done.returncode, 0, output[-4000:])
        ran = re.search(r"^Ran (\d+) tests?", output, re.MULTILINE)
        self.assertTrue(ran and int(ran.group(1)) > 0, output[-4000:])
        results = re.findall(r"^(test_\w+) \([^)]*\) \.\.\. (\w+)", output, re.MULTILINE)
        for ac in GIANT_DEADLINE_ACS:
            with self.subTest(ac=ac):
                outcomes = [outcome for name, outcome in results if name.startswith(f"test_{ac}_")]
                self.assertTrue(outcomes, f"no {ac} test ran")
                self.assertEqual(set(outcomes), {"ok"})
