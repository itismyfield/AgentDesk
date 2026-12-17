"""scripts/ci/nextest-timings.sh against a fake gh: which CI Main run feeds the plan, and every gap stays uniform."""

import contextlib
import datetime
import importlib.util
import io
import json
import os
from pathlib import Path
import select
import signal
import socket
import subprocess
import sys
import tempfile
import time
import unittest
from unittest.mock import patch

import yaml


ROOT = Path(__file__).resolve().parents[1]
spec = importlib.util.spec_from_file_location("nextest_ci", ROOT / "scripts/ci/nextest_ci.py")
nci = importlib.util.module_from_spec(spec)
spec.loader.exec_module(nci)
BIN = "agentdesk"
WORKERS = 12
LEGACY_WORKERS = 6

# GitHub's run list, artifact list and download, filtered the way the real API filters; --jq runs through jq.
FAKE_GH = f"""#!{sys.executable}
import fnmatch, json, os, socket, subprocess, sys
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
    if address := os.environ.get("PREFETCH_TEST_SOCKET"):
        with (Path(os.environ["RUNNER_TEMP"]) / "fetches").open("a") as log:
            print("run list", file=log)
        with socket.socket(socket.AF_UNIX) as gate:
            gate.connect(address)
            gate.sendall(b"timings\\n")
            if gate.recv(1) != b"1":
                sys.exit(91)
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

    def test_pr_prefetch_orders_history_and_plan_defensively(self):
        workflow = yaml.safe_load((ROOT / ".github/workflows/ci-pr.yml").read_text())
        step = next(s for s in workflow["jobs"]["rust_build"]["steps"] if s.get("id") == "plan")
        runner_prefix = "${{ runner.environment == 'self-hosted' && 'ADK_CARGO_SLOT_HELD=1 ' || '' }}"
        self.assertEqual(step["run"].count(runner_prefix), 1)
        body = step["run"].replace(runner_prefix, "")
        product = ROOT / "scripts/ci/nextest-timing-prefetch.sh"
        timing_source = (ROOT / "scripts/ci/nextest-timings.sh").read_text()
        driver = f"""#!{sys.executable}
import json, os, socket, sys
from pathlib import Path
args = sys.argv[1:]
command = args[1] if args[:1] == ["scripts/ci/nextest_ci.py"] else Path(args[0]).stem
if command not in ("archive", "plan", "selector-audit", "check_relay_authority_contract", "rust_test_sources"):
    os.execv({sys.executable!r}, [{sys.executable!r}, *args])
base = Path(os.environ["RUNNER_TEMP"])
with (base / "calls").open("a") as trace:
    print(command, file=trace)
if command == "archive":
    with socket.socket(socket.AF_UNIX) as port:
        port.connect(os.environ["PREFETCH_TEST_SOCKET"])
        port.sendall(b"archive\\n")
        if port.recv(1) != b"1":
            sys.exit(91)
failure = os.environ["PREFETCH_CASE"]
errors = {{"archive-error": ("archive", 37), "relay-error": ("check_relay_authority_contract", 38),
           "compare-error": ("rust_test_sources", 39), "plan-error": ("plan", 40), "selector-error": ("selector-audit", 41)}}
if failure in errors and errors[failure][0] == command:
    sys.exit(errors[failure][1])
if command == "archive":
    out = Path(args[args.index("--output") + 1])
    if failure == "list-error":
        sys.exit(0)
    (out / "archive-args").write_text("--archive\\nroot.tar.zst\\n--archive\\nupper.tar.zst\\n")
    (out / "universe.json").write_text("unfiltered fixture")
elif command == "plan":
    table = args[args.index("--timing-table") + 1] if "--timing-table" in args else None
    if table:
        assert os.path.commonpath((table, base / "nextest")) != str(base / "nextest")
        assert Path(table).is_file()
        (base / "used-table.json").write_bytes(Path(table).read_bytes())
    (base / "plan-argv.json").write_text(json.dumps(args))
"""
        cargo = self.dir / "bin/cargo"
        cargo.write_text('#!/bin/bash\n[[ "$*" = "nextest --version" ]] || exit 93\necho "cargo-nextest 0.9.149"\n')
        cargo.chmod(0o755)
        python = self.dir / "bin/python3"
        python.write_text(driver)
        python.chmod(0o755)
        normal = worker_artifacts(4)
        reused = worker_artifacts(4)
        bundle = reused.pop("nextest-baseline")
        bundle.update({f"{name}/junit.xml": row["junit.xml"] for name, row in reused.items()})
        damaged = worker_artifacts(4)
        damaged["nextest-worker-5-attempt-1"]["junit.xml"] += "<broken"
        cases = (
            ("normal", normal, "", 0, True, ""),
            ("reused", {"nextest-reused": bundle}, "", 0, True, ""),
            ("empty", {}, "", 0, False, "kept all planned worker artifacts"),
            ("damaged", damaged, "", 0, False, "unusable JUnit"),
            ("partial", normal, "printf -- '--timing-table\\n'; exit 42", 0, False, "42"),
            ("missing-argv", normal, "printf -- '--timing-table\\n'", 0, False, "invalid timing arguments"),
            ("invalid-json", normal, 'printf broken >"$table"; printf -- \'--timing-table\\n%s\\n\' "$table"', 0, False, "invalid timing arguments"),
            ("archive-error", normal, "", 37, False, ""),
            ("list-error", normal, "", 1, False, ""),
            ("relay-error", normal, "", 38, False, ""),
            ("compare-error", normal, "", 39, False, ""),
            ("plan-error", normal, "", 40, False, ""),
            ("selector-error", normal, "", 41, False, ""),
            ("cancel-int", normal, "", 130, False, ""),
            ("cancel-term", normal, "", 143, False, ""),
            ("cancel-join", normal, "", 143, False, ""),
        )
        for name, artifacts, trailer, code, consumes, warning in cases:
            with self.subTest(name=name):
                work = self.dir / name
                scripts = work / "scripts/ci"
                scripts.mkdir(parents=True)
                if product.is_file():
                    (scripts / product.name).symlink_to(product)
                (scripts / "nextest_ci.py").symlink_to(ROOT / "scripts/ci/nextest_ci.py")
                source = timing_source.rsplit("printf --", 1)[0] + trailer + "\n" if trailer else timing_source
                (scripts / "nextest-timings.sh").write_text(source)
                state = {"runs": [main_run(7)], "artifacts": {"7": artifacts}}
                (work / "state.json").write_text(json.dumps(state))
                runner = work / "temp"
                runner.mkdir()
                stale = runner / "nextest-timings/timings.json"
                stale.parent.mkdir()
                stale.write_text("{}")
                address = str(work / "events")
                env = {**os.environ, "PATH": f"{self.dir / 'bin'}{os.pathsep}{os.environ['PATH']}",
                       "PREFETCH_TEST_SOCKET": address, "PREFETCH_CASE": name, "RUNNER_TEMP": str(runner),
                       "FAKE_GH_STATE": str(work / "state.json"), "GITHUB_REPOSITORY": "o/r",
                       "GITHUB_WORKSPACE": str(work), "GITHUB_SHA": "a" * 40, "GITHUB_OUTPUT": str(work / "output"),
                       "GITHUB_RUN_ID": "1", "GITHUB_RUN_ATTEMPT": "1", "GITHUB_STEP_SUMMARY": str(work / "summary")}
                with socket.socket(socket.AF_UNIX) as gates, contextlib.ExitStack() as stack:
                    gates.bind(address)
                    gates.listen(2)
                    gates.settimeout(5)
                    proc = subprocess.Popen(["bash", "-eo", "pipefail", "-c", body], env=env, cwd=work,
                                            stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True,
                                            start_new_session=True)
                    children = {}
                    try:
                        for _ in range(2):
                            try:
                                port, _ = gates.accept()
                            except TimeoutError:
                                self.fail("history fetch must start before archive can finish")
                            stack.enter_context(port)
                            port.settimeout(5)
                            with port.makefile("rb") as signal_file:
                                children[signal_file.readline().strip()] = port
                        self.assertEqual(set(children), {b"archive", b"timings"})
                        staging, = runner.glob("nextest-prefetch.*")
                        self.assertTrue((staging / "args").is_file())
                        self.assertTrue((staging / "work").is_dir())
                        self.assertFalse((staging / "work/args").exists())
                        self.assertFalse((runner / "plan-argv.json").exists())
                        if name in ("cancel-int", "cancel-term"):
                            proc.send_signal(signal.SIGINT if name == "cancel-int" else signal.SIGTERM)
                        else:
                            children[b"archive"].sendall(b"1")
                            if code == 0 or name in ("plan-error", "selector-error", "cancel-join"):
                                prefix = b""
                                until = time.monotonic() + 5
                                while b"nextest phase=timing-join start" not in prefix:
                                    self.assertTrue(select.select([proc.stderr], [], [], max(0, until - time.monotonic()))[0],
                                                    prefix.decode(errors="replace"))
                                    chunk = os.read(proc.stderr.fileno(), 16384)
                                    self.assertTrue(chunk, prefix.decode(errors="replace"))
                                    prefix += chunk
                                self.assertNotIn("plan", (runner / "calls").read_text().splitlines())
                                if name == "cancel-join":
                                    proc.send_signal(signal.SIGTERM)
                                else:
                                    children[b"timings"].sendall(b"1")
                        out, err = proc.communicate(timeout=15)
                        self.assertEqual(proc.returncode, code, out + err)
                        for port in children.values():
                            self.assertEqual(port.recv(1), b"", "an archive or history child is still live")
                    finally:
                        for port in children.values():
                            port.close()
                        if proc.poll() is None:
                            proc.terminate()
                            try:
                                proc.communicate(timeout=5)
                            except subprocess.TimeoutExpired:
                                os.killpg(proc.pid, signal.SIGKILL)
                                proc.communicate(timeout=5)
                        proc.stdout.close()
                        proc.stderr.close()
                self.assertTrue(stale.exists())
                self.assertFalse(list(runner.glob("nextest-prefetch.*")))
                self.assertEqual((runner / "fetches").read_text().splitlines(), ["run list"])
                calls = ["archive", "check_relay_authority_contract", "rust_test_sources", "plan", "selector-audit"]
                count = {1: 1, 37: 1, 38: 2, 39: 3, 40: 4, 41: 5, 130: 1, 143: 1}.get(code, 5)
                self.assertEqual((runner / "calls").read_text().splitlines(), calls[:3 if name == "cancel-join" else count])
                if code:
                    continue
                self.assertEqual((runner / "nextest/universe.json").read_text(), "unfiltered fixture")
                argv = json.loads((runner / "plan-argv.json").read_text())
                self.assertEqual([argv[i + 1] for i, arg in enumerate(argv) if arg == "--archive"], ["root.tar.zst", "upper.tar.zst"])
                self.assertEqual("--timing-table" in argv, consumes)
                if warning:
                    self.assertIn(warning, err)
                if consumes:
                    rc, reference_args, reference_err, _ = self.run_script(state)
                    self.assertEqual(rc, 0, reference_err)
                    self.assertEqual(reference_args[0], "--timing-table")
                reference_table = self.dir / "timings/timings.json"
                actual_table = runner / "used-table.json"
                _, expected = self.plan(["--timing-table", str(reference_table)] if consumes else [])
                _, selected = self.plan(["--timing-table", str(actual_table)] if consumes else [])
                self.assertEqual(expected["timing"], selected["timing"])
                self.assertEqual(expected["workers"], selected["workers"])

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
