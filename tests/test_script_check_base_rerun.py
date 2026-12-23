import json
import os
import shutil
import subprocess
import tempfile
import unittest
from unittest import mock
from pathlib import Path

from tests import test_nextest_ci


class ScriptChecks(unittest.TestCase):
    def test_reuse(self):
        sweep = test_nextest_ci.SweepReuse()
        self.addCleanup(sweep.doCleanups)
        sweep.setUp()
        sweep.prepare_sweep()
        self.assertEqual(sweep.invoke("pr"), "mode=full\n", sweep.out.getvalue())
        windows = next(job["id"] for job in sweep.jobs if job["name"].endswith("(windows)"))
        endpoint = f"actions/jobs/{windows}/logs"
        clean = sweep.logs[endpoint]
        with mock.patch.dict(next(job for job in sweep.jobs if job["name"] == "Script checks runner"), id=windows):
            self.assertEqual(sweep.invoke("pr"), "")
        for log in (clean.replace(b": 0", b": 1"), b"", clean * 2):
            with self.subTest(log=log):
                sweep.logs[endpoint] = log
                self.assertEqual(sweep.invoke("pr"), "")

    def check(self, changed="notes.md", command="echo 'FAIL: src/large.rs 948>943' >&2",
              fragment="0006-cap.sh", extra='"$PYTHON" -m unittest tests.test_unused\n',
              inputs="src/large.rs migrations/postgres/**", **override):
        root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        env = {"PATH": os.environ["PATH"], "GIT_CONFIG_GLOBAL": os.devnull}

        def git(*args):
            return subprocess.check_output(["git", *args], cwd=root, env=env, text=True).strip()

        git("init", "-q", "-b", "main")
        git("config", "user.name", "CI")
        git("config", "user.email", "ci@example.org")
        git("commit", "-qm", "initial", "--allow-empty")
        checks = root / "scripts/ci/checks.d"
        checks.mkdir(parents=True)
        for name in ("ci-script-checks.sh", "ci/script_check_inputs.py", "ci/script_check_timing.sh",
                     "ci/script_check_base_rerun.py", "pr_cap_check.sh", "pr_cap_prod.py", "cap_generated_data.tsv",
                     "ci/checks.d/0970-production-pr-cap.sh"):
            src = Path(__file__).resolve().parents[1] / "scripts" / name
            shutil.copy(src, root / "scripts" / name)
        declaration = f"# self-test-inputs: {inputs}\n" if inputs else ""
        (checks / fragment).write_text('if run_check guards "Cap"; then\n' + declaration +
                                       'bash scripts/check.sh\n' + extra + 'fi\n')
        (root / "scripts/check.sh").write_text(command + "\nexit 1\n")
        git("add", ".")
        git("commit", "-qm", "base")
        base = git("rev-parse", "HEAD")
        git("switch", "-qc", "pr")
        path = root / changed
        path.parent.mkdir(exist_ok=True, parents=True)
        path.write_text("fn added() {}\n" * 6000)
        git("add", ".")
        git("commit", "-qm", "change")
        head = git("rev-parse", "HEAD")
        git("switch", "-q", "main")
        git("merge", "-q", "--no-ff", "pr", "-m", "candidate")
        event = root / "event.json"
        event.write_text(json.dumps({"pull_request": {"base": {"sha": base}, "head": {"sha": head}}}))
        env.update(GFP_EVENT_NAME="pull_request", GITHUB_EVENT_NAME="pull_request", GITHUB_EVENT_PATH=str(event),
                   GFP_BASE_SHA=base, GFP_HEAD_SHA=head, GFP_CANDIDATE_SHA=git("rev-parse", "HEAD"),
                   SCRIPT_CHECK_SHARD="guards")
        return subprocess.run(["bash", "scripts/ci-script-checks.sh"], cwd=root, env=env | override,
                              stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, timeout=10)

    def test_same_cap(self):
        result = self.check()
        self.assertEqual(result.returncode, 0, result.stdout)
        self.assertIn("BASE_FAIL_WAIVERS: 1", result.stdout)

    def test_hidden_input_or_unknown_scope(self):
        for args in (dict(changed="migrations/postgres/0001_initial_schema.sql"), dict(inputs="")):
            with self.subTest(args=args):
                result = self.check(**args)
                self.assertNotEqual(result.returncode, 0, result.stdout)
                self.assertIn("FAILED_CHECKS: Cap", result.stdout)
                self.assertIn("BASE_FAIL_WAIVERS: 0", result.stdout)

    def test_waiver_summary(self):
        with tempfile.TemporaryDirectory() as tmp:
            summary = Path(tmp) / "summary"
            result = self.check("src/db/campaigns/tests.rs", command="echo 'FAIL: tests cap' >&2",
                                inputs="@script-tests", GITHUB_STEP_SUMMARY=str(summary))
            self.assertEqual(result.returncode, 0, result.stdout)
            self.assertIn("BASE_FAIL_WAIVED: Cap", summary.read_text())
            self.assertNotRegex(summary.read_text(), r"(?m)^FAIL(:|ED_)")

    def test_production_cap(self):
        result = self.check("src/new.rs", SCRIPT_CHECK_SHARD="census")
        self.assertIn("CAP: FAIL", result.stdout)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("BASE_FAIL_WAIVERS: 0", result.stdout)

    def test_changed_inputs(self):
        for changed in ("scripts/import.py", "scripts/giant_file_registry.toml", "tests/helper.py", "src/large.rs"):
            with self.subTest(changed=changed):
                result = self.check(changed)
                self.assertIn("FAILED_CHECKS: Cap", result.stdout)
                self.assertNotEqual(result.returncode, 0)

    def test_unmatched_failure(self):
        for args in (dict(command="test -f notes.md || exit 0; echo FAIL"),
                     dict(command="echo FAIL; git rev-parse HEAD"),
                     dict(extra="", command='test "$GITHUB_EVENT_NAME" = pull_request || exit 0; echo FAIL'),
                     dict(command="echo FAIL; test -z \"$SCRIPT_CHECK_SHARD\" || echo original >&2"),
                     dict(fragment="0997-network.sh"), dict(extra='bash scripts/second.sh\n"$PYTHON" -m unittest tests.test_unused\n'),
                     dict(command="echo silent"), dict(GFP_BASE_SHA=""), dict(GFP_HEAD_SHA="0" * 40),
                     dict(GFP_EVENT_NAME="push", GITHUB_EVENT_NAME="push")):
            with self.subTest(args=args):
                result = self.check(**args)
                self.assertNotEqual(result.returncode, 0, result.stdout)
                self.assertIn("BASE_FAIL_WAIVERS: 0", result.stdout)
