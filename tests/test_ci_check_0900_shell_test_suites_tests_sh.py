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

    def test_shell_test_concurrency_override_enforces_serial_and_rejects_invalid(self) -> None:
        body = contracts_blocks(__file__)[SHELL_SUITES_CHECK]
        with tempfile.TemporaryDirectory() as tmp:
            active_dir = Path(tmp) / "active"
            active_dir.mkdir()
            counts = Path(tmp) / "counts.log"
            stub = (
                "bash() {\n"
                f'  local slot="{active_dir}/$BASHPID"\n'
                '  mkdir "$slot"\n'
                f'  set -- "{active_dir}"/*\n'
                f'  printf "%s\\n" "$#" >> "{counts}"\n'
                "  sleep 0.01\n"
                f'  set -- "{active_dir}"/*\n'
                f'  printf "%s\\n" "$#" >> "{counts}"\n'
                '  rmdir "$slot"\n'
                "}\n"
            )
            for extra in ({"SCRIPT_CHECK_INNER_JOBS": "1", "SHELL_TEST_JOBS": ""},
                          {"SCRIPT_CHECK_INNER_JOBS": "4", "SHELL_TEST_JOBS": "1"}):
                with self.subTest(serial=extra):
                    counts.unlink(missing_ok=True)
                    done = subprocess.run(
                        ["bash", "--noprofile", "--norc", "-euo", "pipefail", "-c", stub + body],
                        cwd=REPO_ROOT, env=clean_env(PYTHON="true", **extra),
                        capture_output=True, text=True, timeout=30,
                    )
                    self.assertEqual(done.returncode, 0, done.stdout + done.stderr)
                    observed = [int(line) for line in counts.read_text(encoding="utf-8").splitlines()]
                    self.assertGreater(len(observed), 2, observed)
                    self.assertEqual(max(observed), 1, observed)
            for extra in ({"SCRIPT_CHECK_INNER_JOBS": "0", "SHELL_TEST_JOBS": ""},
                          {"SCRIPT_CHECK_INNER_JOBS": "abc", "SHELL_TEST_JOBS": ""},
                          {"SCRIPT_CHECK_INNER_JOBS": "4", "SHELL_TEST_JOBS": "0"},
                          {"SCRIPT_CHECK_INNER_JOBS": "4", "SHELL_TEST_JOBS": "abc"}):
                with self.subTest(invalid=extra):
                    counts.unlink(missing_ok=True)
                    done = subprocess.run(
                        ["bash", "--noprofile", "--norc", "-euo", "pipefail", "-c", stub + body],
                        cwd=REPO_ROOT, env=clean_env(PYTHON="true", **extra),
                        capture_output=True, text=True, timeout=15,
                    )
                    self.assertNotEqual(done.returncode, 0, done.stdout + done.stderr)
                    self.assertFalse(counts.exists())
