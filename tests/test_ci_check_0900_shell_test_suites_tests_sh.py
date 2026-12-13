import subprocess
import tempfile
import unittest
from pathlib import Path

from tests.test_ci_script_check_shards import REPO_ROOT, clean_env, contracts_blocks


RETIRED_WATCHDOG_SUITE = "tests/test_deploy_retired_relay_watchdog_6597.sh"
SHELL_SUITES_CHECK = "Shell test suites (tests/*.sh)"


class RetiredRelayWatchdogRunsOnce(unittest.TestCase):
    def test_contracts_blocks_execute_retired_watchdog_suite_once(self) -> None:
        blocks = contracts_blocks(__file__)
        chosen = [body for title, body in blocks.items()
                  if title == SHELL_SUITES_CHECK or RETIRED_WATCHDOG_SUITE in body]
        with tempfile.TemporaryDirectory() as tmp:
            log = Path(tmp) / "bash.log"
            stub = f'bash() {{ printf "%s\\n" "$1" >> "{log}"; }}\n'
            for body in chosen:
                done = subprocess.run(
                    ["bash", "--noprofile", "--norc", "-euo", "pipefail", "-c", stub + body],
                    cwd=REPO_ROOT, env=clean_env(PYTHON="true"), capture_output=True, text=True, timeout=60,
                )
                self.assertEqual(done.returncode, 0, done.stdout + done.stderr)
            runs = log.read_text(encoding="utf-8").splitlines() if log.exists() else []
        self.assertEqual(runs.count(RETIRED_WATCHDOG_SUITE), 1, runs)
        self.assertIn(RETIRED_WATCHDOG_SUITE, blocks[SHELL_SUITES_CHECK].split("required_shell_suites=(", 1)[1].split(")", 1)[0])
