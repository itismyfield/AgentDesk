"""scripts/ci/nextest-timings.sh against a fake gh: which CI Main run feeds the plan, and every gap stays uniform."""

import contextlib
import datetime
import importlib.util
import io
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch


ROOT = Path(__file__).resolve().parents[1]
spec = importlib.util.spec_from_file_location("nextest_ci", ROOT / "scripts/ci/nextest_ci.py")
nci = importlib.util.module_from_spec(spec)
spec.loader.exec_module(nci)
BIN = "agentdesk"
WORKERS = 12
LEGACY_WORKERS = 6

# GitHub's run list, artifact list and download, filtered the way the real API filters; --jq runs through jq.
FAKE_GH = f"""#!{sys.executable}
import fnmatch, json, os, subprocess, sys
from pathlib import Path
state = json.loads(Path(os.environ["FAKE_GH_STATE"]).read_text())
argv = sys.argv[1:]
def opt(name):
    return argv[argv.index(name) + 1] if name in argv else None
def jq(doc):
    sys.stdout.write(subprocess.run(["jq", "-r", opt("--jq")], input=json.dumps(doc), text=True,
                                    capture_output=True, check=True).stdout)
command = " ".join(argv[:2])
artifact = opt("--name") or opt("--pattern")
if command in state.get("fail", []) or f"{{command}} {{artifact}}" in state.get("fail", []):
    sys.exit("HTTP 403: API rate limit exceeded")
if command == "run list":
    runs = [r for r in state["runs"] if r["workflow"] == opt("--workflow")
            and (opt("--branch") is None or r["headBranch"] == opt("--branch"))][:int(opt("--limit"))]
    jq([{{k: r[k] for k in opt("--json").split(",")}} for r in runs])
elif argv[0] == "api":
    run = argv[1].split("/")[-2]
    jq({{"artifacts": [{{"name": name, "expired": f"{{run}}/{{name}}" in state.get("expired", [])}}
                       for name in state["artifacts"].get(run, {{}})]}})
elif command == "run download":
    requested = opt("--name")
    pattern = requested or opt("--pattern")
    matched = {{name: files for name, files in state["artifacts"].get(argv[2], {{}}).items()
               if fnmatch.fnmatch(name, pattern) and f"{{argv[2]}}/{{name}}" not in state.get("expired", [])}}
    if not matched:
        sys.exit("no artifact matches any of the names or patterns provided")
    for name, files in matched.items():
        for rel, text in files.items():
            target = Path(opt("--dir"))
            path = target / rel if requested else target / name / rel
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(text)
else:
    sys.exit(f"unexpected gh {{argv}}")
"""


def junit(seconds):
    """seconds: {test name: time} under one agentdesk suite."""
    rows = "".join(f'<testcase name="{n}" classname="{BIN}" time="{s}"/>' for n, s in seconds.items())
    return f'<testsuites name="nextest-run"><testsuite name="{BIN}">{rows}</testsuite></testsuites>'


def worker_artifacts(seconds, attempt=1, skip=(), workers=WORKERS):
    """One artifact per worker; worker i's report times m::t<i> at `seconds` and m::slow at 10*seconds."""
    baseline = {"plan.json": json.dumps({"workers": [{"index": i} for i in range(workers)]})}
    return {"nextest-baseline": baseline, **{f"nextest-worker-{i}-attempt-{attempt}": {
        "junit.xml": junit({f"m::t{i}": seconds, "m::slow": 10 * seconds}), "exit-code": "0\n"}
        for i in range(workers) if i not in skip}}


def created(days_ago):
    when = datetime.datetime.now(datetime.UTC) - datetime.timedelta(days=days_ago)
    return when.strftime("%Y-%m-%dT%H:%M:%SZ")


def main_run(run_id, days_ago=0.1, event="push", branch="main", workflow="ci-main.yml"):
    return {"databaseId": run_id, "event": event, "createdAt": created(days_ago), "headBranch": branch,
            "workflow": workflow, "status": "completed", "conclusion": "success"}


def test_older_compatible_baseline_keeps_removal_failure(self):
    """Run by BaseDiffScript with the shared CI Main artifact fixtures."""
    head = self.head_plan(["m::b"])
    incompatible = self.baseline(["m::a"], out="incompatible", build={
        "--rust-version": "1.94.1", "--nextest-version": "0.9.149", "--target": "x86_64-unknown-linux-gnu",
        "--features": "extra",
    })
    compatible = self.baseline(["m::a"])
    rc, out, summary, cargo = self.run_script(head, **self.main_runs(
        ("9", "workflow_dispatch", "completed", "success", incompatible, False),
        ("8", "push", "in_progress", "", compatible, False),
    ))
    self.assertEqual(cargo.count("nextest archive"), 0, out)
    self.assertEqual(rc, 1, out)
    self.assertIn(f"lost without a justification row: {BIN} m::a | removed", out)
    self.assertIn(f"nextest-baseline for {self.base_sha} from run 8 (in_progress/)", summary)
    self.assertRegex(summary, rf"base_sha={self.base_sha} run_id=8 recompiled=no elapsed=\d+s")


class TimingsScript(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory(prefix="nextest-timings-")
        self.addCleanup(tmp.cleanup)
        self.dir = Path(tmp.name)
        (self.dir / "bin").mkdir()
        (self.dir / "bin/gh").write_text(FAKE_GH)
        (self.dir / "bin/gh").chmod(0o755)

    def run_script(self, state):
        (self.dir / "state.json").write_text(json.dumps(state))
        summary = self.dir / "summary.md"
        summary.write_text("")
        env = {**os.environ, "PATH": f"{self.dir / 'bin'}{os.pathsep}{os.environ['PATH']}",
               "FAKE_GH_STATE": str(self.dir / "state.json"), "GITHUB_REPOSITORY": "o/r",
               "GITHUB_STEP_SUMMARY": str(summary)}
        done = subprocess.run(["bash", str(ROOT / "scripts/ci/nextest-timings.sh"), str(self.dir / "timings")],
                              cwd=ROOT, env=env, capture_output=True, text=True)
        return done.returncode, done.stdout.splitlines(), done.stderr, summary.read_text()

    def plan(self, args, workers=WORKERS):
        """Plan with the script's arguments and return the log line and plan."""
        names = [f"m::t{i}" for i in range(workers)] + ["m::slow"]
        universe = {"rust-suites": {BIN: {"binary-id": BIN, "kind": "lib", "status": "listed", "testcases": {
            n: {"ignored": False, "filter-match": {"status": "matches"}} for n in names}}}}
        (self.dir / "list.json").write_text(json.dumps(universe))
        (self.dir / "archive").write_bytes(b"x")
        (self.dir / "empty.toml").write_text("version = 1\n")
        out = io.StringIO()
        with contextlib.redirect_stdout(out), contextlib.redirect_stderr(io.StringIO()):
            rc = nci.main(["plan", "--universe", str(self.dir / "list.json"), "--archive", str(self.dir / "archive"),
                           "--workers", "2", "--sha", "a" * 40, "--scope", "linux-lib", "--rust-version", "1.94.1",
                           "--nextest-version", "0.9.149", "--target", "x86_64-unknown-linux-gnu",
                           "--base-config", str(ROOT / ".config/nextest.toml"),
                           "--retry-policy", str(self.dir / "empty.toml"), "--output", str(self.dir / "plan"), *args])
        self.assertEqual(rc, 0, out.getvalue())
        return out.getvalue(), json.loads((self.dir / "plan/plan.json").read_text())

    def test_newest_complete_main_push_run_feeds_the_plan_with_every_attempt(self):
        complete = worker_artifacts(7, workers=LEGACY_WORKERS)
        complete.update(worker_artifacts(9, attempt=2, skip={0, 2, 3, 4, 5}, workers=LEGACY_WORKERS))
        state = {"runs": [main_run(13, event="pull_request"), main_run(12, branch="feature", event="workflow_dispatch"),
                          main_run(11, workflow="ci-pr.yml"), main_run(10), main_run(9), main_run(8),
                          main_run(7, days_ago=1), main_run(6, days_ago=8)],
                 "artifacts": {"13": worker_artifacts(1), "12": worker_artifacts(1), "11": worker_artifacts(1),
                               "10": worker_artifacts(1, skip=range(LEGACY_WORKERS, WORKERS)),
                               "9": worker_artifacts(1, skip={2}),
                               "8": worker_artifacts(1), "7": complete, "6": worker_artifacts(1)},
                 "expired": ["8/nextest-worker-3-attempt-1"]}
        rc, args, err, summary = self.run_script(state)
        self.assertEqual(rc, 0, err)
        self.assertNotIn("::warning", err)
        self.assertIn("nextest timings: 7 JUnit reports from CI Main run 7", summary)
        self.assertEqual(args[0], "--timing-table")
        timings = nci.load_timing_table(args[1])
        # Worker 1's second attempt (9s) beats its first (7s); nothing from runs 13..8 or the 8-day-old run 6.
        self.assertEqual(timings[(BIN, "m::t1")], 9.0)
        self.assertEqual({timings[(BIN, f"m::t{i}")] for i in (0, 2, 3, 4, 5)}, {7.0})
        self.assertEqual(timings[(BIN, "m::slow")], 90.0)
        line, plan = self.plan(args, workers=LEGACY_WORKERS)
        self.assertIn("timing timed, known 7, fallback 0", line)
        self.assertEqual([[BIN, "m::slow"]], plan["workers"][0]["tests"])

        state["artifacts"]["10"] = worker_artifacts(3)
        rc, args, err, summary = self.run_script(state)
        self.assertEqual(rc, 0, err)
        self.assertIn("nextest timings: 12 JUnit reports from CI Main run 10", summary)
        self.assertEqual(args[0], "--timing-table")
        line, _ = self.plan(args)
        self.assertIn("timing timed, known 13, fallback 0", line)

    def test_expired_worker_uses_previous_roster_and_every_attempt_without_worker_grep(self):
        grep_log = self.dir / "worker-grep.log"
        grep_log.touch()
        grep = self.dir / "bin/grep"
        grep.write_text("""#!/bin/bash
for arg; do
    if [[ "$arg" == *nextest-worker-* ]]; then
        printf '%s\\n' "$arg" >> "${0%/bin/grep}/worker-grep.log"
        break
    fi
done
command -p grep "$@"
""")
        grep.chmod(0o755)

        newest = worker_artifacts(1)
        for name in ("nextest-worker-01-attempt-1", "nextest-worker-1-attempt-1-extra",
                     "prefix-nextest-worker-1-attempt-1"):
            newest[name] = newest["nextest-worker-1-attempt-1"]
        complete = worker_artifacts(7)
        complete.update(worker_artifacts(9, attempt="02", skip=set(range(WORKERS)) - {1}))
        complete["nextest-worker-1-attempt-1"]["junit.xml"] = junit({"m::t1": 7, "m::first_attempt": 5})
        rc, args, err, summary = self.run_script({
            "runs": [main_run(8), main_run(7)], "artifacts": {"8": newest, "7": complete},
            "expired": ["8/nextest-worker-1-attempt-1"],
        })
        self.assertEqual(rc, 0, err)
        self.assertIn("nextest timings: 13 JUnit reports from CI Main run 7", summary)
        self.assertEqual(args[0], "--timing-table")
        timings = nci.load_timing_table(args[1])
        self.assertEqual(timings[BIN, "m::first_attempt"], 5.0)
        self.assertEqual(timings[BIN, "m::t1"], 9.0)
        self.assertEqual(len(grep_log.read_text().splitlines()), 0)

    def test_successful_reuse_supplies_the_original_worker_timings(self):
        original = worker_artifacts(4)
        bundle = original.pop("nextest-baseline")
        bundle.update({f"{name}/junit.xml": files["junit.xml"] for name, files in original.items()})
        state = {"runs": [{**main_run(9), "conclusion": "failure"}, main_run(8), main_run(7)],
                 "artifacts": {"9": {"nextest-reused": bundle}, "8": {"nextest-reused": bundle},
                               "7": worker_artifacts(7)}}
        rc, args, err, summary = self.run_script(state)
        self.assertEqual(rc, 0, err)
        self.assertIn("12 JUnit reports from CI Main run 8", summary)
        self.assertEqual(args[0], "--timing-table")
        timings = nci.load_timing_table(args[1])
        self.assertEqual([timings[BIN, f"m::t{i}"] for i in range(WORKERS)], [4.0] * WORKERS)

    def test_validated_timings_streams_direct_cases_and_rejects_trailing_corruption(self):
        report = self.dir / "junit.xml"
        xml = """<testsuites>
            <testsuite name="first">
                <testcase name="same" time="2"><flakyFailure time="5"/></testcase>
                <testcase name="same" time="4"/>
                <properties><testcase name="nested" time="99"/></properties>
            </testsuite>
            <testsuite name="second"><testcase name="same" time="3"/></testsuite>
            <wrapper><testsuite name="other"><testcase name="nested" time="99"/></testsuite></wrapper>
        </testsuites>"""
        report.write_text(xml)
        with patch.object(nci.ET, "parse", side_effect=AssertionError("full JUnit tree")):
            self.assertEqual(nci.validated_timings([report]), {("first", "same"): 7.0, ("second", "same"): 3.0})
            report.write_text(xml + "<broken")
            with self.assertRaisesRegex(nci.PlanError, "cannot parse JUnit"):
                nci.validated_timings([report])

    def test_validated_table_plans_without_the_original_junit(self):
        artifacts = worker_artifacts(7)
        artifacts.update(worker_artifacts(9, attempt=2, skip=set(range(1, WORKERS))))
        artifacts["nextest-worker-3-attempt-1"]["junit.xml"] = junit({"m::slow": 1}).replace(
            "</testsuite>", f'<testcase name="m::t3" classname="{BIN}" time="2"><flakyFailure time="15"/></testcase>'
                            "</testsuite>")
        rc, args, err, _ = self.run_script({"runs": [main_run(7)], "artifacts": {"7": artifacts}})
        self.assertEqual(rc, 0, err)
        reports = sorted((self.dir / "timings").rglob("junit.xml"))
        self.assertEqual(len(reports), WORKERS + 1)
        _, expected = self.plan([x for report in reports for x in ("--timings", str(report))])
        for report in reports:
            report.unlink()
        _, plan = self.plan(args)
        self.assertEqual(expected["timing"], plan["timing"])
        self.assertEqual(expected["workers"], plan["workers"])
        self.assertEqual(plan["timing"]["known"], WORKERS + 1)
        self.assertEqual([[BIN, "m::slow"]], plan["workers"][0]["tests"])
        self.assertIn([BIN, "m::t3"], plan["workers"][1]["tests"])

    def test_any_gap_prints_no_argument_and_warns_without_failing(self):
        def run7(**changes):
            artifacts = worker_artifacts(7)
            for worker, files in changes.items():
                artifacts[f"nextest-worker-{worker[1:]}-attempt-1"] = files
            return {"runs": [main_run(7)], "artifacts": {"7": artifacts}}

        cases = {
            "cannot list CI Main runs": {**run7(), "fail": ["run list"]},
            "cannot list the artifacts of CI Main run 7": {**run7(), "fail": ["api repos/o/r/actions/runs/7/artifacts?per_page=100"]},
            "cannot download the baseline of CI Main run 7": {**run7(), "fail": ["run download nextest-baseline"]},
            "cannot download the worker artifacts of CI Main run 7": {**run7(), "fail": ["run download nextest-worker-*"]},
            "no CI Main push or dispatch run of the last 7 days": {"runs": [main_run(7, days_ago=8), main_run(5)],
                                                                    "artifacts": {"7": worker_artifacts(7),
                                                                                  "5": worker_artifacts(7, skip={5})}},
            "CI Main run 7 has no JUnit report for worker 5": run7(w5={"exit-code": "101\n"}),
            "cannot parse JUnit": run7(w4={"junit.xml": junit({"m::t4": 1})[:-20]}),
            "root is <testsuite>": run7(w2={"junit.xml": f'<testsuite name="{BIN}"/>'}),
            "has no timed testcase": run7(w3={"junit.xml": junit({})}),
            "has 2 testcases without a valid time": run7(w1={"junit.xml": junit({"m::t1": 5.0, "m::a": "nan", "m::b": -3})}),
        }
        for reason, state in cases.items():
            with self.subTest(reason):
                rc, args, err, summary = self.run_script(state)
                self.assertEqual((rc, args), (0, []), err)
                warning = [line for line in err.splitlines() if line.startswith("::warning title=nextest timing fallback::")]
                self.assertEqual(len(warning), 1, err)
                self.assertIn(reason, warning[0])
                self.assertIn("nextest timing fallback: ", summary)
                self.assertIn("the plan splits by test count", summary)
        line, _ = self.plan(args)
        self.assertIn("timing uniform, known 0", line)


if __name__ == "__main__":
    unittest.main()
