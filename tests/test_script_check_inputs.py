from __future__ import annotations

import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

from scripts.ci.script_check_registry import registry_text, runner_prelude


ROOT = Path(__file__).resolve().parents[1]
BASH = shutil.which("bash") or "/bin/bash"
HELPER = ROOT / "scripts/ci/script_check_inputs.py"
TIMING = "scripts/ci/script_check_timing.sh"


class ScriptCheckInputSelection(unittest.TestCase):
    def env(self, **extra: str) -> dict[str, str]:
        env = {key: value for key, value in os.environ.items()
               if not key.startswith("SCRIPT_CHECK_")
               and key not in {"GITHUB_EVENT_NAME", "GFP_EVENT_NAME"}}
        env.update(GITHUB_EVENT_NAME="pull_request", SCRIPT_CHECK_CHANGES_RESULT="success",
                   SCRIPT_CHECK_CHANGED_FILES=json.dumps(["src/unrelated.txt"]))
        env.update(extra)
        return env

    def test_shellcheck_batches_file_arguments_and_propagates_failure(self) -> None:
        aggregate = registry_text(ROOT)
        marker = 'if run_check guards "shellcheck scripts"; then\n'
        prefix, remainder = runner_prelude(ROOT), aggregate.split(marker, 1)[1]
        block = remainder.split("\nif run_check ", 1)[0]
        files = ("./plain.sh", "./nested/two words.sh", "./nested/line\nbreak.sh")
        with tempfile.TemporaryDirectory(prefix="shellcheck-batch-") as directory:
            root = Path(directory)
            for name in (*files, "./target/ignored.sh", "./.git/ignored.sh", "./ignored.txt"):
                path = root / name
                path.parent.mkdir(parents=True, exist_ok=True)
                path.touch()
            helper = root / "scripts/ci/script_check_inputs.py"
            helper.parent.mkdir(parents=True)
            helper.write_bytes(HELPER.read_bytes())
            (root / TIMING).write_bytes((ROOT / TIMING).read_bytes())
            runner = root / "checks"
            runner.write_text(prefix + marker + block)
            fake = root / "shellcheck"
            fake.write_text(
                f"#!{sys.executable}\n"
                "import json, os, sys\n"
                "args = sys.argv[1:]\n"
                "status = 7 if os.environ['SHELLCHECK_FAIL_FILE'] in args[2:] else 0\n"
                "with open(os.environ['SHELLCHECK_LOG'], 'a') as log:\n"
                "    print(json.dumps([args, status]), file=log)\n"
                "raise SystemExit(status)\n"
            )
            fake.chmod(0o755)
            log = root / "invocations.jsonl"
            for fail_file, expected_status in (("", 0), (files[2], 7)):
                with self.subTest(fail_file=fail_file):
                    log.write_text("")
                    done = subprocess.run(
                        [BASH, str(runner)], cwd=root,
                        env=self.env(PYTHON=sys.executable, SCRIPT_CHECK_SHARD="guards",
                                     PATH=f"{root}{os.pathsep}{os.defpath}", BASH_ENV="/dev/null",
                                     GITHUB_STEP_SUMMARY="", SHELLCHECK_LOG=str(log),
                                     SHELLCHECK_FAIL_FILE=fail_file),
                        capture_output=True, text=True, timeout=10,
                    )
                    calls = [json.loads(line) for line in log.read_text().splitlines()]
                    self.assertEqual(len(calls), 1, calls)
                    (args, status), = calls
                    self.assertEqual(args[:2], ["-S", "warning"])
                    self.assertCountEqual(args[2:], (*files, f"./{TIMING}"))
                    self.assertEqual(status, expected_status)
                    self.assertEqual(done.returncode == 0, expected_status == 0,
                                     done.stdout + done.stderr)

    def test_shellcheck_respects_concurrency_override_and_rejects_invalid_values(self) -> None:
        aggregate = registry_text(ROOT)
        marker = 'if run_check guards "shellcheck scripts"; then\n'
        prefix, remainder = runner_prelude(ROOT), aggregate.split(marker, 1)[1]
        block = remainder.split("\nif run_check ", 1)[0]
        with tempfile.TemporaryDirectory(prefix="shellcheck-jobs-") as directory:
            root = Path(directory)
            for idx in range(9):
                (root / f"script_{idx}.sh").touch()
            helper = root / "scripts/ci/script_check_inputs.py"
            helper.parent.mkdir(parents=True)
            helper.write_bytes(HELPER.read_bytes())
            (root / TIMING).write_bytes((ROOT / TIMING).read_bytes())
            runner = root / "checks"
            runner.write_text(prefix + marker + block)
            active_dir = root / "active"
            active_dir.mkdir()
            counts = root / "counts.log"
            fake = root / "shellcheck"
            fake.write_text(
                f"#!{sys.executable}\n"
                "import os, time\n"
                "from pathlib import Path\n"
                "slot = Path(os.environ['SHELLCHECK_ACTIVE_DIR']) / str(os.getpid())\n"
                "slot.mkdir()\n"
                "with open(os.environ['SHELLCHECK_COUNTS'], 'a') as log:\n"
                "    print(len(list(slot.parent.iterdir())), file=log, flush=True)\n"
                "time.sleep(0.05)\n"
                "with open(os.environ['SHELLCHECK_COUNTS'], 'a') as log:\n"
                "    print(len(list(slot.parent.iterdir())), file=log, flush=True)\n"
                "slot.rmdir()\n"
            )
            fake.chmod(0o755)
            base_env = self.env(
                PYTHON=sys.executable, SCRIPT_CHECK_SHARD="guards",
                PATH=f"{root}{os.pathsep}{os.defpath}", BASH_ENV="/dev/null",
                GITHUB_STEP_SUMMARY="", SHELLCHECK_ACTIVE_DIR=str(active_dir),
                SHELLCHECK_COUNTS=str(counts), SHELLCHECK_JOBS="",
            )
            for extra in ({"SCRIPT_CHECK_INNER_JOBS": "1"},
                          {"SCRIPT_CHECK_INNER_JOBS": "4", "SHELLCHECK_JOBS": "1"}):
                with self.subTest(serial=extra):
                    counts.write_text("")
                    done = subprocess.run(
                        [BASH, str(runner)], cwd=root, env={**base_env, **extra},
                        capture_output=True, text=True, timeout=15,
                    )
                    self.assertEqual(done.returncode, 0, done.stdout + done.stderr)
                    observed = [int(line) for line in counts.read_text().splitlines()]
                    self.assertEqual(len(observed), 6, observed)
                    self.assertEqual(max(observed), 1, observed)
            for extra in ({"SCRIPT_CHECK_INNER_JOBS": "0"},
                          {"SCRIPT_CHECK_INNER_JOBS": "abc"},
                          {"SCRIPT_CHECK_INNER_JOBS": "4", "SHELLCHECK_JOBS": "0"},
                          {"SCRIPT_CHECK_INNER_JOBS": "4", "SHELLCHECK_JOBS": "abc"}):
                with self.subTest(invalid=extra):
                    counts.write_text("")
                    done = subprocess.run(
                        [BASH, str(runner)], cwd=root, env={**base_env, **extra},
                        capture_output=True, text=True, timeout=15,
                    )
                    self.assertNotEqual(done.returncode, 0, done.stdout + done.stderr)
                    self.assertEqual(counts.read_text(), "")

    def test_isolated_guards_execute_real_declarations_without_rust_tools(self) -> None:
        aggregate = registry_text(ROOT)
        sections = re.split(r"(?=^if run_check )", aggregate, flags=re.MULTILINE)
        blocks = [block for block in sections[1:]
                  if ' "Isolated instance ' in block.splitlines()[0]]
        self.assertTrue(blocks, "isolated instance checks must be registered")
        expected = sum(unittest.defaultTestLoader.loadTestsFromName(name).countTestCases()
                       for name in ("tests.test_dev_instance", "tests.test_dev_instance_files"))
        self.assertGreater(expected, 0)
        with tempfile.TemporaryDirectory(prefix="isolated-guards-without-rust-") as directory:
            root = Path(directory)
            tools = root / "bin"
            tools.mkdir()
            for name in ("awk", "cat", "mktemp", "rm", "tee"):
                target = shutil.which(name)
                self.assertIsNotNone(target)
                (tools / name).symlink_to(target)
            runner = root / "checks.sh"
            runner.write_text(runner_prelude(ROOT) + "".join(blocks))
            done = subprocess.run(
                [BASH, str(runner)], cwd=ROOT,
                env={"PATH": str(tools), "PYTHON": sys.executable, "BASH_ENV": "/dev/null",
                     "GITHUB_EVENT_NAME": "pull_request", "SCRIPT_CHECK_SHARD": "guards",
                     "SCRIPT_CHECK_CHANGES_RESULT": "success",
                     "SCRIPT_CHECK_CHANGED_FILES": json.dumps(["scripts/dev_instance/files.py"])},
                capture_output=True, text=True, timeout=60)
        self.assertEqual(done.returncode, 0, done.stdout + done.stderr)
        counts = [int(value) for value in re.findall(r"^Ran (\d+) tests? in ", done.stderr,
                                                    flags=re.MULTILINE)]
        self.assertEqual(sum(counts), expected, done.stdout + done.stderr)
        self.assertNotRegex(done.stderr, r"skipped=|FAILED|BLOCKED_BINARY")
