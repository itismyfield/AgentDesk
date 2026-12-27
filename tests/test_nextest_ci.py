"""Exercise the nextest CI helpers on fixture lists, JUnit reports and Rust trees, without nextest or cargo."""

import contextlib
import importlib.util
import io
import json
import ntpath
import os
from pathlib import Path
import posixpath
import random
import re
import sys
import hashlib
import tempfile
import tracemalloc
from types import SimpleNamespace
import unittest
from unittest import mock
from zipfile import ZipFile


ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT))
SCRIPT = ROOT / "scripts/ci/nextest_ci.py"
spec = importlib.util.spec_from_file_location("nextest_ci", SCRIPT)
nci = importlib.util.module_from_spec(spec)
spec.loader.exec_module(nci)
spec = importlib.util.spec_from_file_location("pg_test_classifier", ROOT / "scripts/ci/pg_test_classifier.py")
pgc = importlib.util.module_from_spec(spec)
sys.modules[spec.name] = pgc  # dataclasses resolve postponed annotations through sys.modules
spec.loader.exec_module(pgc)
spec = importlib.util.spec_from_file_location("rust_test_sources", ROOT / "scripts/ci/rust_test_sources.py")
rts = importlib.util.module_from_spec(spec)
spec.loader.exec_module(rts)
BASE_CONFIG = (ROOT / ".config/nextest.toml").read_text()
SHA = "a" * 40
BIN = "agentdesk"
FLAKY = "voice::flaky_test"


def nextest_list(names, ignored=(), order=None):
    cases = {n: {"ignored": False, "filter-match": {"status": "matches"}} for n in names}
    cases.update({n: {"ignored": True, "filter-match": {"status": "mismatch", "reason": "ignored"}}
                  for n in ignored})
    keys = list(cases)
    if order is not None:
        random.Random(order).shuffle(keys)
    return {"test-count": len(names), "rust-suites": {BIN: {
        "binary-id": BIN, "kind": "lib", "status": "listed",
        "testcases": {k: cases[k] for k in keys}}}}


def junit(cases):
    """cases: (name, body-xml, seconds) triples under one agentdesk testsuite."""
    rows = "".join(f'<testcase name="{n}" classname="{BIN}" time="{s}">{body}</testcase>'
                   for n, body, s in cases)
    return f'<testsuites name="nextest-run"><testsuite name="{BIN}">{rows}</testsuite></testsuites>'


BUILD = {"--rust-version": "1.94.1", "--nextest-version": "0.9.149", "--target": "x86_64-unknown-linux-gnu"}
POLICY = f"""version = 1
[[flaky]]
scope = "linux-lib"
binary-id = "{BIN}"
test = "{FLAKY}"
issue = "#1"
expires = 2026-12-31
reason = "fixture"
"""


def filter_shape_and_matches(expr, universe=()):
    """Parse the emitted subset independently, tracking left-associative operator depth and IDs."""
    values, operators = [], []
    matches = [{}, {}]
    for test_id in universe:
        for field in (0, 1):
            matches[field].setdefault(test_id[field], set()).add(test_id)
    precedence = {"|": 1, "&": 2}
    position = depth = max_depth = 0

    def reduce():
        right, right_depth = values.pop()
        left, left_depth = values.pop()
        op = operators.pop()
        values.append((left | right if op == "|" else left & right,
                       1 + max(left_depth, right_depth)))

    for match in re.finditer(r"(binary_id|test)\(=([^()]+)\)|[()&|]", expr):
        if expr[position:match.start()].strip():
            raise AssertionError(f"unparsed filter at {position}")
        position = match.end()
        token = match.group()
        if match.group(1):
            field = 0 if match.group(1) == "binary_id" else 1
            values.append((matches[field].get(match.group(2), set()), 0))
            max_depth = max(max_depth, depth + 1)
        elif token == "(":
            operators.append(token)
            depth += 1
            max_depth = max(max_depth, depth)
        elif token == ")":
            while operators[-1] != "(":
                reduce()
            operators.pop()
            depth -= 1
        else:
            while operators and operators[-1] != "(" and precedence[operators[-1]] >= precedence[token]:
                reduce()
            operators.append(token)
    if expr[position:].strip() or depth:
        raise AssertionError("incomplete filter")
    while operators:
        reduce()
    if len(values) != 1:
        raise AssertionError("filter did not reduce to one value")
    selected, operator_depth = values[0]
    return operator_depth, max_depth, selected


class FilterDepth(unittest.TestCase):
    def test_nightly_size_bounds_both_name_and_binary_operator_depth(self):
        for ids in ([(BIN, f"m::t{i}") for i in range(9135)],
                    [(f"bin{i}", "m::same") for i in range(9135)]):
            with self.subTest(binaries=len({b for b, _ in ids})):
                operator_depth, paren_depth, _ = filter_shape_and_matches(nci.default_filter(ids))
                self.assertLessEqual(operator_depth, 15)
                self.assertLessEqual(paren_depth, 17)

    def test_exact_ids_survive_grouping_and_input_reordering(self):
        ids = {(BIN, "m::a"), (BIN, "m::ab"), (BIN, "m::b"), (BIN, "m::c"),
               ("other", "m::b"), ("third", "m::c")}
        universe = {(b, n) for b in (BIN, "other", "third", "absent")
                    for n in ("m::a", "m::ab", "m::b", "m::c", "m::absent")}
        expr = nci.default_filter(sorted(ids))
        self.assertEqual(filter_shape_and_matches(expr, universe)[2], ids)
        self.assertEqual(nci.default_filter(reversed(sorted(ids))), expr)


class Fixture(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory(prefix="nextest-ci-")
        self.addCleanup(tmp.cleanup)
        self.dir = Path(tmp.name)
        self.archive = self.dir / "lib-tests.tar.zst"
        self.archive.write_bytes(b"archive-bytes")
        (self.dir / "base.toml").write_text(BASE_CONFIG)
        self.write("policy.toml", POLICY)
        self.write("empty.toml", "version = 1\n")

    def write(self, name, text):
        path = self.dir / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text if isinstance(text, str) else json.dumps(text))
        return path

    def run_cli(self, *argv):
        """rc and stderr; an uncaught exception is reported as rc "crash" so contracts fail by assertion."""
        err, self.out = io.StringIO(), io.StringIO()
        with contextlib.redirect_stderr(err), contextlib.redirect_stdout(self.out):
            try:
                rc = nci.main([str(a) for a in argv])
            except Exception as exc:  # noqa: BLE001
                return "crash", f"{err.getvalue()}{type(exc).__name__}: {exc}"
        return rc, err.getvalue()

    def plan(self, names, workers=2, ignored=(), timings=None, out="plan", policy=None,
             order=None, today="2026-10-24", base="base.toml", build=None, sha=SHA, mode=None,
             member=None, member_ignored=(), pr_scope=False):
        listing = nextest_list(names, ignored, order)
        if member is not None:
            suite = nextest_list(member, member_ignored)["rust-suites"][BIN]
            listing["rust-suites"]["adk-store"] = {**suite, "binary-id": "adk-store"}
        self.write("list.json", listing)
        policy = policy or ("policy.toml" if FLAKY in names else "empty.toml")
        argv = ["plan", "--universe", self.dir / "list.json", "--archive", self.archive,
                "--workers", workers, "--sha", sha, "--scope", "linux-lib", "--run-id", "7",
                "--base-config", self.dir / base, "--retry-policy", self.dir / policy,
                "--today", today, "--output", self.dir / out]
        argv += ["--retry-mode", mode] if mode else []
        if pr_scope:
            argv += ["--pr-scope", self.dir / "scope.env"]
        build = BUILD if build is None else build
        argv += [x for key, value in build.items() for x in ([key, value] if value is not None else [])]
        for n, path in enumerate(timings or []):
            argv += ["--timings", self.write(f"t{n}.xml", path)]
        rc, err = self.run_cli(*argv)
        if rc:
            return None, err
        return json.loads((self.dir / out / "plan.json").read_text()), err

    def plan_ok(self, *args, **kw):
        plan, err = self.plan(*args, **kw)
        self.assertIsNotNone(plan, err)
        return plan

    def worker_tests(self, plan, index):
        return [t[1] for t in plan["workers"][index]["tests"]]

    def worker_artifacts(self, plan, results="results", overrides=None):
        """Write passing artifacts for every planned worker; overrides[index] replaces the cases."""
        for w in plan["workers"]:
            i = w["index"]
            rc, err = self.run_cli("verify-archive", "--plan", self.dir / "plan/plan.json", "--worker", i,
                                   "--archive", self.archive, "--config", self.dir / f"plan/worker-{i}.toml",
                                   "--sha", SHA, "--run-id", "7", "--record", self.dir / results / f"worker-{i}")
            self.assertEqual(rc, 0, err)
            cases = (overrides or {}).get(i, [(t[1], "", 0.5) for t in w["tests"]])
            self.write(f"{results}/worker-{i}/exit-code", "0\n")
            self.write(f"{results}/worker-{i}/junit.xml", junit(cases))

    def audit(self, results="results"):
        rc, err = self.run_cli("audit", "--plan", self.dir / "plan/plan.json", "--results", self.dir / results,
                               "--json-out", self.dir / "verdict.json", "--summary-out", self.dir / "summary.md")
        if not (self.dir / "verdict.json").exists():
            return rc, None, err
        return rc, json.loads((self.dir / "verdict.json").read_text()), err

    def kinds(self, verdict):
        return {p["kind"] for p in verdict["problems"]}


class SweepReuse(Fixture):
    REPO = "owner/repo"
    HEAD = "b" * 40
    BASE = "c" * 40
    NEW_BASE = "d" * 40
    LANDED = "e" * 40
    TREE = "1" * 40
    BASE_TREE = "2" * 40
    HEAD_TREE = "3" * 40
    BRANCH = "feature"

    def setUp(self):
        super().setUp()
        import reuse_pr_sweep

        self.sweep = reuse_pr_sweep
        self.output = self.dir / "github-output"
        self.repo = {"full_name": self.REPO}
        self.pr = {"number": 10, "base": {"ref": "main", "sha": self.NEW_BASE, "repo": self.repo},
                   "head": {"sha": self.HEAD, "ref": self.BRANCH, "repo": self.repo},
                   "merged_at": "2026-12-07T00:00:00Z", "merge_commit_sha": self.LANDED}
        self.run = {"id": 7, "event": "pull_request", "path": ".github/workflows/ci-pr.yml",
                    "repository": self.repo, "head_repository": self.repo, "head_sha": self.HEAD,
                    "head_branch": self.BRANCH, "run_attempt": 1, "status": "completed", "conclusion": "success"}
        names = ["Rust tests build and plan", "Rust tests base comparison", "Rust tests evidence",
                 "Lint runner", "CI required", "fake_e2e / Fake Discord and hc", "Script checks runner",
                 *(f"Script checks runner ({shard})" for shard in ("guards", "contracts", "windows"))]
        self.jobs = [{"name": name, "status": "completed", "conclusion": "success"} for name in names]
        self.history = {}
        self.audit_job = self.jobs[2]
        self.audit_job["steps"] = [
            {"name": "Audit worker results", "conclusion": "success"},
            {"name": "Confirm reusable sweep publication", "conclusion": "success"},
        ]
        self.base_tree = self.BASE_TREE
        self.changed = ""

    def prepare_sweep(self, workers=12):
        with mock.patch.dict(os.environ, {"PR_FULL_SWEEP": "1", "GITHUB_RUN_ATTEMPT": str(self.run["run_attempt"]),
                                          "ADK_CI_PR_WORKERS": str(workers)}):
            self.plan_data = self.plan_ok([f"m::t{i}" for i in range(workers)], workers=12,
                                          mode="all-once", pr_scope=True)
            self.worker_artifacts(self.plan_data, results="nextest-results")
        self.jobs.extend({"name": f"Rust tests (worker {i})", "status": "completed", "conclusion": "success"}
                         for i in range(workers))

    def bundle(self, pr_number=10, script_checks="full", missing_worker=None):
        data = io.BytesIO()
        with ZipFile(data, "w") as zipfile:
            zipfile.write(self.dir / "plan/plan.json", "nextest/plan/plan.json")
            zipfile.writestr("nextest-results/sweep-context.json",
                             json.dumps({"pr": pr_number, "script_checks": script_checks}))
            for path in (self.dir / "nextest-results").glob("worker-*/*"):
                if path.parent.name != f"worker-{missing_worker}":
                    zipfile.write(path, path.relative_to(self.dir))
        return data.getvalue()

    def invoke(self, mode, *, bundle=None, rerun_during_verification=False):
        self.output.write_text("")
        data = self.bundle() if bundle is None else bundle
        name = "nextest-reuse-" + self.TREE
        artifact = {"id": 8, "name": name, "expired": False, "workflow_run": {"id": 7},
                    "size_in_bytes": len(data), "digest": "sha256:" + hashlib.sha256(data).hexdigest()}
        doc = self.write("event.json", {"pull_request": self.pr} if mode == "pr" else {"inputs": {"cold_build": "false"}})
        github = {
            f"actions/artifacts?name={name}&per_page=30": {"artifacts": [artifact]},
            "actions/runs/7": self.run,
            f"git/commits/{SHA}": {"sha": SHA, "tree": {"sha": self.TREE},
                                  "parents": [{"sha": self.BASE}, {"sha": self.HEAD}]},
            f"git/commits/{self.BASE}": {"sha": self.BASE, "tree": {"sha": self.base_tree}},
            f"git/commits/{self.HEAD}": {"tree": {"sha": self.HEAD_TREE}},
            f"compare/{self.BASE}...{self.HEAD}?per_page=1": {"merge_base_commit": {"sha": self.BASE}},
            f"commits/{self.LANDED}/pulls?per_page=100": [self.pr],
        }
        for attempt in range(1, self.run["run_attempt"] + 1):
            jobs = self.jobs if attempt == self.run["run_attempt"] else self.history.get(attempt, [])
            clock = f"2026-12-23T{attempt:02d}:"
            rows = [{"run_id": 7, "run_attempt": attempt, "head_sha": self.HEAD, "runner_id": 17,
                     "created_at": clock + "00:00Z", "started_at": clock + "00:01Z",
                     "completed_at": clock + "00:50Z", **job} for job in jobs]
            github[f"actions/runs/7/attempts/{attempt}/jobs?per_page=100"] = {
                "total_count": len(rows), "jobs": rows}
        local = {
            ("rev-list", "--parents", "-n1", "HEAD"): f"{SHA} {self.NEW_BASE} {self.HEAD}",
            ("rev-parse", "HEAD^{tree}", f"{self.NEW_BASE}^{{tree}}", f"{self.HEAD}^{{tree}}"):
                f"{self.TREE}\n{self.BASE_TREE}\n{self.HEAD_TREE}",
            ("merge-base", self.NEW_BASE, self.HEAD): self.NEW_BASE,
            ("rev-parse", "HEAD"): self.LANDED,
            ("rev-parse", "HEAD^{tree}", "HEAD^1^{tree}"): f"{self.TREE}\n{self.BASE_TREE}",
        }

        def git(*command):
            return self.changed if command[0] == "diff" else local[command]

        def github_bytes(repo, endpoint):
            self.assertEqual(repo, self.REPO)
            zips = {"actions/artifacts/8/zip": data}
            if rerun_during_verification and "/attempts/" in endpoint:
                github["actions/runs/7"] = {**self.run, "run_attempt": self.run["run_attempt"] + 1}
            return zips[endpoint] if endpoint in zips else json.dumps(github[endpoint]).encode()

        self.out = io.StringIO()
        with (mock.patch.object(self.sweep, "git", side_effect=git),
              mock.patch.object(self.sweep, "api_bytes", side_effect=github_bytes),
              mock.patch.dict(os.environ, GITHUB_REPOSITORY=self.REPO, GITHUB_EVENT_PATH=str(doc),
                              GITHUB_SHA=SHA if mode == "pr" else self.LANDED, GITHUB_OUTPUT=str(self.output),
                              GITHUB_STEP_SUMMARY=str(self.dir / "github-summary"), RUNNER_TEMP=str(self.dir),
                              GITHUB_RUN_ID="99"),
              contextlib.redirect_stdout(self.out)):
            self.sweep.main(mode)
        return self.output.read_text()

    def test_pr_reuse_requires_full_evidence_from_the_matching_base(self):
        self.prepare_sweep()
        self.assertEqual(self.invoke("pr"), "mode=full\n", self.out.getvalue())
        self.assertEqual(self.invoke("pr", bundle=self.bundle(pr_number=11)), "mode=sweep\n", self.out.getvalue())
        cases = (
            ("partial script proof", self.bundle(script_checks="partial"), None, None),
            ("non-lib failed", None, self.jobs[3], {"conclusion": "failure"}),
            ("publication skipped", None, self.audit_job["steps"][1], {"conclusion": "skipped"}),
            ("invalid attempt", None, self.run, {"run_attempt": 0}),
            ("fork", None, self.run, {"head_repository": {"full_name": "fork/repo"}}),
        )
        for label, bundle, target, patch in cases:
            with self.subTest(label=label):
                with mock.patch.dict(target if target is not None else {}, patch or {}):
                    self.assertEqual(self.invoke("pr", bundle=bundle), "", self.out.getvalue())
        self.base_tree = "4" * 40
        self.assertEqual(self.invoke("pr"), "", self.out.getvalue())

    def test_missing_windows_check_prevents_sweep_reuse(self):
        self.prepare_sweep()
        self.jobs = [job for job in self.jobs if job["name"] != "Script checks runner (windows)"]
        for mode in ("pr", "main"):
            with self.subTest(mode=mode):
                self.assertEqual(self.invoke(mode), "", self.out.getvalue())

    def failed_only_rerun(self):
        self.prepare_sweep()
        self.run["run_attempt"] = 2
        rerun = {"fake_e2e / Fake Discord and hc", "CI required"}
        self.history[1] = [{**job, "conclusion": "failure" if job["name"] in rerun else "success"}
                           for job in self.jobs]
        for job in self.jobs:
            if job["name"] not in rerun:
                job.update(started_at="2026-12-23T01:00:01Z", completed_at="2026-12-23T01:00:50Z")

    def test_pr_and_main_reuse_workers_carried_across_failed_jobs_rerun(self):
        self.failed_only_rerun()
        self.assertEqual(self.invoke("pr"), "mode=full\n", self.out.getvalue())
        self.assertEqual(self.invoke("main"), "matched=true\n", self.out.getvalue())

    def test_mixed_worker_rerun_needs_the_last_execution_of_each_worker(self):
        self.failed_only_rerun()
        worker = "Rust tests (worker 0)"
        self.jobs = [j for j in self.jobs if j["name"] in ("CI required", "fake_e2e / Fake Discord and hc", worker)]
        job = next(j for j in self.jobs if j["name"] == worker)
        del job["started_at"], job["completed_at"]
        self.history[1] = [{**j, "conclusion": "failure"} if j["name"] == worker else j for j in self.history[1]]
        self.assertEqual(self.invoke("pr"), "", self.out.getvalue())
        self.assertIn("worker evidence came from another attempt", self.out.getvalue())
        path = self.dir / "nextest-results/worker-0/worker.json"
        meta = json.loads(path.read_text())
        for patch in ({"run_attempt": "0"}, {"run_attempt": "3"}, {"run_attempt": 2},
                      {"run_attempt": "2", "run_id": "8"}, {"run_attempt": None}):
            with self.subTest(patch=patch):
                path.write_text(json.dumps({**meta, **patch}))
                self.assertEqual(self.invoke("main"), "", self.out.getvalue())
        path.write_text(json.dumps({**meta, "run_attempt": "2"}))
        self.assertEqual(self.invoke("main"), "matched=true\n", self.out.getvalue())

    def test_failed_duplicate_foreign_or_untraceable_job_is_not_reused(self):
        self.failed_only_rerun()
        worker = "Rust tests (worker 1)"
        job = next(j for j in self.jobs if j["name"] == worker)
        prior = next(j for j in self.history[1] if j["name"] == worker)
        for target, patch in ((job, {"conclusion": "failure"}), (job, {"status": "in_progress"}),
                              (prior, {"conclusion": "failure"}), (prior, {"run_id": 8}),
                              (prior, {"run_attempt": 2}), (prior, {"head_sha": self.BASE}),
                              (job, {"completed_at": "not-a-date"}), (job, {"runner_id": 18}),
                              (job, {"started_at": "2026-12-23T01:00:02Z"}),
                              (prior, {"created_at": "2026-12-23T01:00:20Z"})):
            with self.subTest(patch=patch), mock.patch.dict(target, patch):
                self.assertEqual(self.invoke("pr"), "", self.out.getvalue())
        for previous in ([j for j in self.history[1] if j is not prior], [*self.history[1], prior]):
            with mock.patch.dict(self.history, {1: previous}):
                self.assertEqual(self.invoke("pr"), "", self.out.getvalue())

    def test_main_reuses_complete_pr_rerun(self):
        self.run["run_attempt"] = 2
        self.prepare_sweep()
        self.assertEqual(self.invoke("main"), "matched=true\n", self.out.getvalue())

    def test_main_rejects_partial_pr_rerun(self):
        self.run["run_attempt"] = 3
        self.prepare_sweep()
        for missing in ("Rust tests (worker 0)", "CI required"):
            with self.subTest(missing=missing), mock.patch.object(
                    self, "jobs", [job for job in self.jobs if job["name"] != missing]):
                self.assertEqual(self.invoke("main"), "", self.out.getvalue())
                self.assertIn("required sweep jobs did not all succeed", self.out.getvalue())
        for step in self.audit_job["steps"]:
            remaining = [item for item in self.audit_job["steps"] if item != step]
            with self.subTest(missing=step["name"]), mock.patch.dict(self.audit_job, steps=remaining):
                self.assertEqual(self.invoke("main"), "", self.out.getvalue())
                self.assertIn("Actions did not report a successful audit and publication receipt", self.out.getvalue())
        self.run["run_attempt"] = 4
        self.assertEqual(self.invoke("main"), "", self.out.getvalue())
        self.assertIn("worker evidence came from another attempt", self.out.getvalue())

    def test_reuse_rejects_a_run_that_was_rerun_during_verification(self):
        self.failed_only_rerun()
        for mode, reused in (("pr", "mode=full\n"), ("main", "matched=true\n")):
            with self.subTest(mode=mode):
                self.assertEqual(self.invoke(mode, rerun_during_verification=True), "", self.out.getvalue())
                self.assertIn("source run changed during verification", self.out.getvalue())
                self.assertEqual(self.invoke(mode), reused, self.out.getvalue())

    def test_pr_reuses_a_complete_twenty_worker_sweep(self):
        self.prepare_sweep(workers=20)
        self.assertEqual(len(self.plan_data["workers"]), 20)
        self.assertEqual(self.invoke("pr"), "mode=full\n", self.out.getvalue())

    def test_pr_rejects_a_twenty_worker_sweep_without_the_last_workers_evidence(self):
        self.prepare_sweep(workers=20)
        self.assertEqual(self.invoke("pr", bundle=self.bundle(missing_worker=19)), "", self.out.getvalue())
        self.assertIn("nextest-results/worker-19/worker.json", self.out.getvalue())

    def test_main_publishes_landed_baseline_and_original_timings_for_every_worker(self):
        self.prepare_sweep()
        read = ZipFile.read

        def read_without_junit(bundle, name, *args):
            self.assertFalse(str(name).endswith("junit.xml"), name)
            return read(bundle, name, *args)

        with mock.patch.object(ZipFile, "read", read_without_junit):
            self.assertEqual(self.invoke("main"), "matched=true\n", self.out.getvalue())
        published = self.dir / "nextest-reused"
        plan = self.sweep.nextest.load_plan(published / "plan.json")
        self.assertEqual(plan["identity"]["sha"], self.LANDED)
        self.assertEqual(plan["reused_from"]["sha"], SHA)
        self.assertEqual(plan["reused_from"]["plan_digest"], self.plan_data["plan_digest"])
        for worker in range(12):
            original = self.dir / f"nextest-results/worker-{worker}/junit.xml"
            reused = published / f"nextest-worker-{worker}-attempt-1/junit.xml"
            self.assertEqual(reused.read_bytes(), original.read_bytes())


    def test_reuse_requires_the_source_run_to_have_passed_fake_e2e(self):
        self.prepare_sweep()
        fake = next(job for job in self.jobs if job["name"] == "fake_e2e / Fake Discord and hc")
        for conclusion in ("skipped", "failure"):
            for mode in ("main", "pr"):
                with self.subTest(conclusion=conclusion, mode=mode), mock.patch.dict(fake, conclusion=conclusion):
                    self.assertEqual(self.invoke(mode), "", self.out.getvalue())
                    self.assertIn("required sweep jobs did not all succeed", self.out.getvalue())
        self.assertEqual(self.invoke("main"), "matched=true\n", self.out.getvalue())

    def test_main_reuses_a_same_tree_landing_that_changes_ci_definitions(self):
        self.prepare_sweep()
        self.changed = ".github/workflows/ci-main.yml\nscripts/ci/reuse_pr_sweep.py"
        self.assertEqual(self.invoke("main"), "matched=true\n", self.out.getvalue())
        self.base_tree = "4" * 40
        self.assertEqual(self.invoke("main"), "", self.out.getvalue())


class Plan(Fixture):
    NAMES = [f"m::t{i}" for i in range(9)] + [FLAKY]

    def test_same_input_gives_byte_identical_plan_and_configs(self):
        self.plan_ok(self.NAMES, workers=3, out="a", order=1)
        self.plan_ok(self.NAMES, workers=3, out="b", order=2)
        for name in ["plan.json", "worker-0.toml", "worker-1.toml", "worker-2.toml"]:
            self.assertEqual((self.dir / "a" / name).read_bytes(), (self.dir / "b" / name).read_bytes(), name)
        ids = [(BIN, f"m::t{i}") for i in range(9)]
        forward = nci.lpt({t: 1.0 for t in ids}, 3)
        self.assertEqual(nci.lpt({t: 1.0 for t in reversed(ids)}, 3), forward)

    def test_plan_configs_verify_with_windows_text_newlines(self):
        write_text = Path.write_text

        def windows_write_text(path, text, encoding=None, errors=None, newline=None):
            if newline is None:
                text = text.replace("\n", "\r\n")
                newline = ""
            return write_text(path, text, encoding=encoding, errors=errors, newline=newline)

        with mock.patch.object(Path, "write_text", windows_write_text):
            plan = self.plan_ok(self.NAMES, workers=2)
            self.assertIn(b"\r\n", (self.dir / "plan/plan.json").read_bytes())
            for worker in plan["workers"]:
                index = worker["index"]
                with self.subTest(worker=index):
                    rc, err = self.run_cli(
                        "verify-archive", "--plan", self.dir / "plan/plan.json", "--worker", index,
                        "--archive", self.archive, "--config", self.dir / f"plan/worker-{index}.toml",
                        "--sha", SHA, "--run-id", "7", "--record", self.dir / f"results/worker-{index}")
                    self.assertEqual(rc, 0, err)

    def test_slow_tests_are_spread_by_duration_not_count(self):
        times = {"m::slow": 100, "m::a": 30, "m::b": 30, "m::c": 30, "m::d": 1, "m::e": 1}
        plan = self.plan_ok(list(times), workers=2,
                            timings=[junit([(n, "", s) for n, s in times.items()])])
        self.assertEqual(self.worker_tests(plan, 0), ["m::slow"])
        self.assertEqual(sorted(self.worker_tests(plan, 1)), ["m::a", "m::b", "m::c", "m::d", "m::e"])
        self.assertEqual(plan["timing"]["mode"], "timed")

    def test_unknown_duration_uses_conservative_fallback_and_is_still_planned(self):
        known = {f"m::k{i}": float(i) for i in range(10)}
        plan = self.plan_ok(list(known) + ["m::new"], workers=2,
                            timings=[junit([(n, "", s) for n, s in known.items()])])
        self.assertEqual((plan["timing"]["known"], plan["timing"]["fallback"]), (10, 1))
        self.assertEqual(plan["timing"]["fallback_seconds"], 9.0)
        planned = {t[1] for w in plan["workers"] for t in w["tests"]}
        self.assertIn("m::new", planned)

    def test_no_timing_data_falls_back_to_uniform_weights(self):
        plan = self.plan_ok([f"m::t{i}" for i in range(6)], workers=3)
        self.assertEqual(plan["timing"]["mode"], "uniform")
        self.assertEqual([len(w["tests"]) for w in plan["workers"]], [2, 2, 2])

    def test_invalid_timing_records_are_ignored_not_trusted(self):
        plan = self.plan_ok(["m::a", "m::b"], workers=1,
                            timings=[junit([("m::a", "", "nan"), ("m::b", "", "-3")])])
        self.assertEqual((plan["timing"]["mode"], plan["timing"]["invalid_records"]), ("uniform", 2))

    def test_zero_durations_still_fill_every_worker(self):
        names = [f"m::z{i}" for i in range(7)]
        plan = self.plan_ok(names, workers=3, timings=[junit([(n, "", 0) for n in names])])
        self.assertEqual(sorted(len(w["tests"]) for w in plan["workers"]), [2, 2, 3])

    def test_single_worker_takes_every_test(self):
        one = self.plan_ok(self.NAMES, workers=1)
        self.assertEqual(len(one["workers"][0]["tests"]), len(self.NAMES))

    def test_ci_size_configs_verify_and_audit_on_native_nightly_and_main_workers(self):
        import tomllib
        names = [f"m::t{i}" for i in range(9134)] + [FLAKY]
        universe = {(BIN, n) for n in names}
        for workers, mode in ((1, "policy"), (6, "policy"), (12, "all-once")):
            with self.subTest(workers=workers, mode=mode):
                plan = self.plan_ok(names, workers=workers, mode=mode)
                selected = set()
                for worker in plan["workers"]:
                    cfg = tomllib.loads((self.dir / f"plan/worker-{worker['index']}.toml").read_text())
                    expr = cfg["profile"]["ci"]["default-filter"]
                    ids = {tuple(t) for t in worker["tests"]}
                    self.assertEqual(filter_shape_and_matches(expr, universe)[2], ids)
                    selected |= ids
                self.assertEqual(selected, universe)
                results = f"results-{workers}"
                self.worker_artifacts(plan, results=results)
                rc, verdict, err = self.audit(results=results)
                self.assertEqual((rc, verdict["verdict"], verdict["totals"]["executed"]),
                                 (0, "pass", len(names)), err)

    def test_worker_count_below_one_is_refused(self):
        for workers in (0, -1):
            plan, err = self.plan(self.NAMES, workers=workers)
            self.assertIsNone(plan)
            self.assertIn("between 1 and 32", err)

    def test_worker_count_above_cap_is_refused_even_with_enough_tests(self):
        names = [f"m::t{i}" for i in range(40)]
        self.assertIsNotNone(self.plan(names, workers=32)[0])
        plan, err = self.plan(names, workers=33)
        self.assertIsNone(plan)
        self.assertIn("between 1 and 32", err)

    def test_more_workers_than_tests_is_refused(self):
        plan, err = self.plan(self.NAMES, workers=11)
        self.assertIsNone(plan)
        self.assertIn("every worker needs a test", err)

    def test_build_identity_is_required_and_normalized(self):
        for missing in ("--rust-version", "--nextest-version", "--target"):
            with self.subTest(missing):
                plan, err = self.plan(self.NAMES, build={**BUILD, missing: ""})
                self.assertIsNone(plan)
                self.assertIn(f"needs {missing[2:].replace('-version', '')}", err)
        plan = self.plan_ok(self.NAMES, build={**BUILD, "--features": "b, a,b",
                                               "--build-option": "RUSTFLAGS="})
        self.assertEqual(plan["identity"]["build"], {
            "target": "x86_64-unknown-linux-gnu", "features": ["a", "b"], "cargo_profile": "test",
            "nextest_profile": "ci", "options": ["RUSTFLAGS="]})
        self.assertEqual((plan["identity"]["rust"], plan["identity"]["nextest"]), ("1.94.1", "0.9.149"))
        plan, err = self.plan(self.NAMES, build={**BUILD, "--build-option": "RUSTFLAGS=-C x"})
        self.assertIn("KEY=VALUE", err)
        plan, err = self.plan(self.NAMES, build={**BUILD, "--nextest-profile": "default"})
        self.assertIsNone(plan)
        self.assertIn("generated for profile ci", err)

    def test_empty_or_ignored_only_universe_is_rejected(self):
        plan, err = self.plan([], ignored=["m::manual"])
        self.assertIsNone(plan)
        self.assertIn("no runnable tests", err)

    def test_old_or_filtered_list_formats_are_rejected(self):
        self.write("list.json", {"rust-suites": {BIN: {"binary-id": BIN, "testcases": ["m::a"]}}})
        with self.assertRaisesRegex(nci.PlanError, "no testcases object"):
            nci.load_universe(self.dir / "list.json")
        self.write("list.json", {"rust-binaries": {}})
        with self.assertRaisesRegex(nci.PlanError, "no rust-suites"):
            nci.load_universe(self.dir / "list.json")
        doc = nextest_list(["m::a", "m::b"])
        doc["rust-suites"][BIN]["testcases"]["m::b"]["filter-match"] = {"status": "mismatch", "reason": "string"}
        self.write("list.json", doc)
        with self.assertRaisesRegex(nci.PlanError, "was filtered"):
            nci.load_universe(self.dir / "list.json")

    def test_worker_config_selects_exactly_its_tests_and_policy_retries(self):
        plan = self.plan_ok(self.NAMES, workers=2)
        import tomllib
        for w in plan["workers"]:
            ci = tomllib.loads((self.dir / f"plan/worker-{w['index']}.toml").read_text())["profile"]["ci"]
            selected = set(ci["default-filter"].split("test(=")[1:])
            self.assertEqual({s.split(")")[0] for s in selected}, {t[1] for t in w["tests"]})
            retry = [o for o in ci["overrides"] if "retries" in o]
            self.assertEqual(retry, [{"filter": f"binary_id(={BIN}) & (test(={FLAKY}))",
                                      "retries": 1, "flaky-result": "pass"}])
            self.assertEqual((ci["retries"], ci["test-threads"], ci["flaky-result"]), (0, 4, "fail"))
        self.assertEqual(plan["retry_mode"], "policy")

    def test_plan_parses_the_base_config_once_for_every_worker(self):
        import tomllib
        for mode, retry in (("policy", (0, "fail", 1)), ("all-once", (1, "pass", 0))):
            with self.subTest(mode), mock.patch.object(nci.tomllib, "loads", wraps=tomllib.loads) as loads:
                plan = self.plan_ok(self.NAMES, workers=3, mode=mode, out=f"plan-{mode}")
                self.assertEqual([c.args[0] for c in loads.call_args_list].count(BASE_CONFIG), 1)
            self.assertEqual(len(plan["workers"]), 3)
            for w in plan["workers"]:
                ci = tomllib.loads((self.dir / f"plan-{mode}/worker-{w['index']}.toml").read_text())["profile"]["ci"]
                self.assertEqual({s.split(")")[0] for s in ci["default-filter"].split("test(=")[1:]},
                                 {t[1] for t in w["tests"]})
                overrides = [o for o in ci["overrides"] if "retries" in o]
                self.assertEqual((ci["retries"], ci["flaky-result"], len(overrides)), retry)

    def test_all_once_config_retries_every_test_once_and_passes_flaky(self):
        plan = self.plan_ok(self.NAMES, workers=2, mode="all-once")
        self.assertEqual((plan["retry_mode"], len(plan["retry_policy"])), ("all-once", 1))
        import tomllib
        for w in plan["workers"]:
            cfg = tomllib.loads((self.dir / f"plan/worker-{w['index']}.toml").read_text())["profile"]
            ci = cfg["ci"]
            selected = {s.split(")")[0] for s in ci["default-filter"].split("test(=")[1:]}
            self.assertEqual(selected, {t[1] for t in w["tests"]})
            self.assertEqual((ci["retries"], ci["flaky-result"], ci["test-threads"]), (1, "pass", 4))
            self.assertEqual([o for o in ci["overrides"] if "retries" in o or "flaky-result" in o], [])
            self.assertEqual(cfg["default"]["retries"], 0)

    def test_worker_config_preserves_the_three_narrow_serial_groups(self):
        import tomllib

        base = tomllib.loads(BASE_CONFIG)
        groups = [o for o in base["profile"]["ci"]["overrides"] if "test-group" in o]
        names = ["serial-pg-a", "serial-pg-b", "serial-other"]
        self.assertEqual(base["test-groups"], {name: {"max-threads": 1} for name in names})
        self.assertEqual([o["test-group"] for o in groups], names)
        for override in groups:
            self.assertEqual(override.get("priority"), 1)
            self.assertNotEqual(override["filter"], "all()")
            self.assertIn("test(/_pg$/)", override["filter"])
        plan = self.plan_ok(self.NAMES, workers=2)
        for worker in plan["workers"]:
            cfg = tomllib.loads((self.dir / f"plan/worker-{worker['index']}.toml").read_text())
            self.assertEqual(cfg["test-groups"], base["test-groups"])
            self.assertEqual([o for o in cfg["profile"]["ci"]["overrides"] if "test-group" in o], groups)

    def test_base_config_splits_serial_pg_tests_by_module_and_keeps_parallel_tests_out(self):
        import tomllib

        from nextest_base_config import _filter_ids, base_config

        discord = "services::discord::"
        pg_a = {(BIN, f"{discord}{module}::tests::a_pg") for module in (
            "router", "commands", "dl_turn_presence_test_host", "dl_session_termination_test_host", "tui_prompt_relay")}
        pg_a |= {("adk-discord", name) for name in (f"{discord}turn_finalizer::b_pg", f"{discord}router::b_pg", "outside::case_pg")}
        pg_b = {(BIN, f"{discord}{module}::tests::b_pg") for module in (
            "runtime_bootstrap", "dl_turn_finalizer_unix_test_host", "dl_recovery_engine_unix_test_host")}
        pg_b |= {(BIN, "ke_assembly_test_host::slot_reset_host_pg_tests::b_pg"),
                 ("adk-engine", f"{discord}b_pg"), ("adk-runtime", "services::tmux::b_pg"),
                 ("adk-store", "db::tui_o::b_pg"), ("adk-store", "db::hosted::b_pg")}
        other = {(BIN, f"{discord}router::a"), (BIN, "voice::b_pg_shape"),
                 ("adk-discord", f"{discord}c"), ("adk-runtime", "services::tui_input::d")}
        parallel = {(BIN, "services::store::e_pg"), (BIN, f"{discord}router_ports::e_pg"), ("adk-store", "db::f_pg"),
                    ("adk-base", "domain::conversation::g"), ("adk-runtime", "utils::dag::g"),
                    ("adk-runtime", "services::task_completion_v1::h")}
        universe = pg_a | pg_b | other | parallel
        _, serial, _ = base_config(BASE_CONFIG, universe)
        self.assertEqual(list(serial), [pg_a, pg_b, other])
        filters = {o["test-group"]: o["filter"] for o in tomllib.loads(BASE_CONFIG)["profile"]["ci"]["overrides"]
                   if "test-group" in o}
        self.assertEqual(_filter_ids(filters["serial-pg-b"], universe), pg_a | pg_b)

    def test_plan_balances_each_serial_group_on_its_own(self):
        pg_a = {f"services::discord::router::p{i}_pg": 100 for i in range(2)}
        pg_b = {f"services::discord::runtime_bootstrap::p{i}_pg": 40 for i in range(4)}
        other = {f"services::discord::router::o{i}": 60 for i in range(4)}
        times = pg_a | pg_b | other
        plan = self.plan_ok(list(times), workers=2, timings=[junit([(n, "", s) for n, s in times.items()])])
        for group, seconds in ((pg_a, 100), (pg_b, 80), (other, 120)):
            self.assertEqual([sum(group.get(n, 0) for _, n in w["tests"]) for w in plan["workers"]], [seconds] * 2)
        expected = round(120 + 2 * nci.PER_TEST_OVERHEAD, 3)
        self.assertEqual([w["expected_seconds"] for w in plan["workers"]], [expected] * 2)

    def test_lpt_minimizes_the_longest_serial_group_instead_of_their_sum(self):
        pg = {(BIN, "p0"): 100.0, (BIN, "p1"): 40.0, (BIN, "p2"): 40.0}
        other = {(BIN, "o0"): 50.0, (BIN, "o1"): 50.0, (BIN, "o2"): 10.0}
        buckets, loads = nci.lpt(pg | other, 2, serial=(set(pg), set(other)), test_threads=4)
        self.assertEqual(buckets, [
            [(BIN, "o1"), (BIN, "p0")],
            [(BIN, "o0"), (BIN, "o2"), (BIN, "p1"), (BIN, "p2")],
        ])
        self.assertEqual(loads, [100.0, 80.0])

    def test_unknown_group_filter_warns_and_only_unassigned_tests_default_to_serial(self):
        base = BASE_CONFIG.split("[[profile.ci.overrides]]", 1)[0]
        self.write("future.toml", base +
                   "[test-groups.free]\nmax-threads = 4\n"
                   "[[profile.ci.overrides]]\nfilter = 'test(=long)'\ntest-group = 'free'\n"
                   "[[profile.ci.overrides]]\nfilter = 'package(=agentdesk)'\ntest-group = 'serial-other'\n")
        times = {"long": 60, "a": 20, "b": 20, "c": 20}
        report = junit([(n, "", s) for n, s in times.items()])
        plan, err = self.plan(list(times), workers=2, timings=[report], base="future.toml")
        self.assertIsNotNone(plan, err)
        self.assertRegex(err, r"\A::warning::[^\n]+\n\Z")
        serial = [sum(times[n] for _, n in w["tests"] if n != "long") for w in plan["workers"]]
        self.assertEqual(sorted(serial), [20, 40])

    def test_lpt_preserves_scalar_phase2_and_reports_wall_clock_bounds(self):
        serial_ids = {(BIN, "s0"), (BIN, "s1")}
        weights = {
            (BIN, "s0"): 100.0,
            (BIN, "s1"): 60.0,
            (BIN, "p0"): 30.0,
            (BIN, "p1"): 30.0,
            (BIN, "p2"): 30.0,
            (BIN, "p3"): 30.0,
        }
        buckets, loads = nci.lpt(weights, 2, serial=(serial_ids,), test_threads=4)
        self.assertEqual(buckets, [
            [(BIN, "p2"), (BIN, "s0")],
            [(BIN, "p0"), (BIN, "p1"), (BIN, "p3"), (BIN, "s1")],
        ])
        self.assertEqual(loads, [100.0, 60.0])

        parallel_floor_weights = {
            (BIN, "p_big"): 60.0,
            (BIN, "p0"): 5.0,
            (BIN, "p1"): 5.0,
            (BIN, "p2"): 5.0,
            (BIN, "p3"): 5.0,
        }
        _, floor_loads = nci.lpt(parallel_floor_weights, 1, serial=frozenset(), test_threads=4)
        self.assertEqual(floor_loads, [60.0])

        throughput_weights = {(BIN, f"p{i}"): 10.0 for i in range(12)}
        _, loads_4 = nci.lpt(throughput_weights, 2, serial=frozenset(), test_threads=4)
        _, loads_2 = nci.lpt(throughput_weights, 2, serial=frozenset(), test_threads=2)
        self.assertEqual(loads_4, [15.0, 15.0])
        self.assertEqual(loads_2, [30.0, 30.0])

        for bad in (0, -2, True):
            with self.assertRaisesRegex(nci.PlanError, "test_threads"):
                nci.lpt(weights, 2, serial=(serial_ids,), test_threads=bad)

    def test_lpt_mixed_serial_and_parallel_tie_breaking_is_deterministic(self):
        serial_ids = {(BIN, "s0"), (BIN, "s1")}
        weights = {
            (BIN, "s0"): 100.0,
            (BIN, "s1"): 100.0,
            (BIN, "p0"): 20.0,
            (BIN, "p1"): 20.0,
            (BIN, "p2"): 20.0,
            (BIN, "p3"): 20.0,
        }
        forward = nci.lpt(weights, 2, serial=(serial_ids,), test_threads=4)
        reverse = nci.lpt(dict(reversed(list(weights.items()))), 2, serial=(serial_ids,), test_threads=4)
        self.assertEqual(forward, reverse)
        buckets, loads = forward
        self.assertEqual(buckets, [
            [(BIN, "p0"), (BIN, "p2"), (BIN, "s0")],
            [(BIN, "p1"), (BIN, "p3"), (BIN, "s1")],
        ])
        self.assertEqual(loads, [100.0, 100.0])

    def test_plan_expected_seconds_plumbs_test_threads(self):
        base = BASE_CONFIG.split("[[profile.ci.overrides]]", 1)[0]
        self.write("parallel.toml", base)
        times = {f"p{i}": 10.0 for i in range(12)}
        report = junit([(n, "", s) for n, s in times.items()])
        per_test = 10.0 + nci.PER_TEST_OVERHEAD

        plan_4 = self.plan_ok(list(times), workers=2, timings=[report], base="parallel.toml", out="plan4")
        for worker in plan_4["workers"]:
            self.assertEqual(worker["expected_seconds"], round(6 * per_test / 4, 3))

        import nextest_base_config
        real_base_config = nextest_base_config.base_config

        def base_config_two_threads(text, universe):
            parsed_base, serial, threads = real_base_config(text, universe)
            self.assertEqual(threads, 4)
            return parsed_base, serial, 2

        with mock.patch.object(nextest_base_config, "base_config", side_effect=base_config_two_threads):
            plan_2 = self.plan_ok(list(times), workers=2, timings=[report], base="parallel.toml", out="plan2")
        for worker in plan_2["workers"]:
            self.assertEqual(worker["expected_seconds"], round(6 * per_test / 2, 3))

        args = SimpleNamespace(workers=2, sha=SHA)
        weights = {(BIN, name): per_test for name in times}
        with mock.patch.dict(os.environ, {"PR_FULL_SWEEP": "1"}, clear=False):
            _, pr_loads, _ = nci.pr_nextest.phase_layout(nci, args, weights, frozenset(), test_threads=2)
        self.assertEqual([round(x, 3) for x in pr_loads], [round(6 * per_test / 2, 3)] * 2)

    def test_base_config_may_not_carry_retries(self):
        self.write("bad.toml", BASE_CONFIG + '\n[[profile.ci.overrides]]\nfilter = "all()"\nretries = 2\n')
        plan, err = self.plan(self.NAMES, base="bad.toml")
        self.assertIsNone(plan)
        self.assertIn("may not set retries", err)
        self.write("bad.toml", BASE_CONFIG.replace('default-filter = "all()"\nretries = 0', 'default-filter = "all()"\nretries = 1'))
        self.assertNotEqual(BASE_CONFIG, (self.dir / "bad.toml").read_text())
        plan, err = self.plan(self.NAMES, base="bad.toml")
        self.assertIn("profile.ci.retries must be 0", err)

    def test_retry_policy_rejects_expired_stale_ignored_and_duplicate_entries(self):
        cases = [
            ("expired", POLICY, {"today": "2027-01-01"}, "expired on 2026-12-31"),
            ("stale", POLICY.replace(FLAKY, "m::gone"), {}, "absent in the linux-lib list"),
            ("ignored", POLICY.replace(FLAKY, "m::manual"), {"ignored": ["m::manual"]}, "is ignored"),
            ("dup", POLICY + POLICY.split("\n", 1)[1], {}, "twice"),
            ("prefix", POLICY.replace(FLAKY, "voice::*"), {}, "unsupported characters"),
            ("extra-key", POLICY + "retries = 3\n", {}, "keys must be exactly"),
        ]
        for label, text, kw, needle in cases:
            with self.subTest(label):
                self.write("p.toml", text)
                plan, err = self.plan(self.NAMES, policy="p.toml", **kw)
                self.assertIsNone(plan)
                self.assertIn(needle, err)

    def test_retry_policy_warns_once_within_seven_days_of_expiry(self):
        for today, days in (("2026-12-28", 3), ("2026-12-24", 7), ("2026-12-23", None)):
            with self.subTest(today):
                plan, err = self.plan(self.NAMES, today=today)
                self.assertIsNotNone(plan, err)
                self.assertEqual(len(plan["retry_policy"]), 1)
                warnings = [line for line in err.splitlines() if line.startswith("::warning::retry policy")]
                expected = [] if days is None else \
                    [f"::warning::retry policy entry {BIN} {FLAKY} expires on 2026-12-31 ({days} days)"]
                self.assertEqual(warnings, expected)

    def test_policy_entry_for_another_scope_is_not_applied(self):
        self.write("p.toml", POLICY.replace('"linux-lib"', '"windows-lib"').replace(FLAKY, "m::gone"))
        plan = self.plan_ok(self.NAMES, policy="p.toml")
        self.assertEqual(plan["retry_policy"], [])


class Audit(Fixture):
    NAMES = ["m::a", "m::b", "m::c", "m::d", FLAKY]

    def setUp(self):
        super().setUp()
        self.p = self.plan_ok(self.NAMES, workers=2)
        self.flaky_worker = next(w["index"] for w in self.p["workers"] if [BIN, FLAKY] in w["tests"])

    def cases_for(self, index, **replace):
        return [(t[1], replace.get(t[1], ""), 0.5) for t in self.p["workers"][index]["tests"]]

    def test_complete_green_run_passes(self):
        self.worker_artifacts(self.p)
        rc, verdict, _ = self.audit()
        self.assertEqual((rc, verdict["verdict"], verdict["totals"]["executed"]), (0, "pass", 5))

    def test_missing_worker_artifact_is_red(self):
        self.worker_artifacts(self.p)
        for f in (self.dir / "results/worker-1").iterdir():
            f.unlink()
        (self.dir / "results/worker-1").rmdir()
        rc, verdict, _ = self.audit()
        self.assertEqual(rc, 1)
        self.assertIn("missing-artifact", self.kinds(verdict))

    def test_empty_results_directory_is_red(self):
        rc, verdict, _ = self.audit(results="nothing")
        self.assertEqual(rc, 1)
        self.assertEqual(self.kinds(verdict), {"missing-artifact", "zero-tests"})

    def test_planned_but_not_executed_is_missing(self):
        dropped = self.p["workers"][0]["tests"][0][1]
        self.worker_artifacts(self.p, overrides={0: self.cases_for(0)[1:]})
        rc, verdict, _ = self.audit()
        self.assertEqual(rc, 1)
        self.assertIn({"worker": 0, "kind": "missing", "detail": "planned but not executed",
                       "id": f"{BIN} {dropped}"}, verdict["problems"])

    def test_executed_but_not_planned_is_extra(self):
        self.worker_artifacts(self.p, overrides={0: self.cases_for(0) + [("m::stray", "", 0.1)]})
        rc, verdict, _ = self.audit()
        self.assertEqual((rc, self.kinds(verdict)), (1, {"extra"}))

    def test_unexpected_skip_is_red(self):
        name = self.p["workers"][0]["tests"][0][1]
        self.worker_artifacts(self.p, overrides={0: self.cases_for(0, **{name: "<skipped/>"})})
        rc, verdict, _ = self.audit()
        self.assertEqual((rc, self.kinds(verdict)), (1, {"unexpected-skip", "missing"}))

    def test_zero_testcases_with_exit_zero_is_red(self):
        self.worker_artifacts(self.p, overrides={1: []})
        rc, verdict, _ = self.audit()
        self.assertEqual(rc, 1)
        self.assertIn("zero-tests", self.kinds(verdict))

    def test_nonzero_exit_with_clean_junit_is_red(self):
        self.worker_artifacts(self.p)
        self.write("results/worker-0/exit-code", "100\n")
        rc, verdict, _ = self.audit()
        self.assertEqual((rc, self.kinds(verdict)), (1, {"nonzero-exit"}))

    def test_missing_exit_code_or_junit_is_red(self):
        self.worker_artifacts(self.p)
        (self.dir / "results/worker-0/exit-code").unlink()
        (self.dir / "results/worker-1/junit.xml").unlink()
        rc, verdict, _ = self.audit()
        self.assertEqual((rc, self.kinds(verdict)), (1, {"missing-exit-code", "missing-junit"}))

    def test_libtest_style_junit_root_is_rejected(self):
        self.worker_artifacts(self.p)
        self.write("results/worker-0/junit.xml", f'<testsuite name="{BIN}"><testcase name="m::a"/></testsuite>')
        rc, verdict, _ = self.audit()
        self.assertEqual((rc, self.kinds(verdict)), (1, {"missing-junit"}))

    def test_large_mixed_evidence_is_audited_in_bounded_memory(self):
        self.p = self.plan_ok([f"m::t{i}" for i in range(400)], workers=2, mode="all-once")
        output = f"<system-out>{'line of output ' * 2000}</system-out>"
        flaky, failed = (self.p["workers"][0]["tests"][i][1] for i in (0, 1))
        bodies = {flaky: f'<flakyFailure time="0.25">{output}</flakyFailure>',
                  failed: f'<failure>boom</failure><rerunFailure time="0.25">{output}</rerunFailure>'}
        self.worker_artifacts(self.p, overrides={
            i: [(name, bodies.get(name, "") + output, seconds) for name, _, seconds in self.cases_for(i)] for i in (0, 1)})
        truncated = self.dir / "results/worker-1/junit.xml"
        truncated.write_text(truncated.read_text().removesuffix("</testsuites>"))
        tracemalloc.start()
        try:
            rc, verdict, err = self.audit()
            peak = tracemalloc.get_traced_memory()[1]
        finally:
            tracemalloc.stop()
        self.assertEqual(rc, 1, err)
        self.assertEqual([(p["worker"], p["kind"], p.get("id")) for p in verdict["problems"]],
                         [(0, "retry-exhausted", f"{BIN} {failed}"), (1, "missing-junit", None)])
        self.assertEqual([r["id"] for r in verdict["retry_pass"]], [f"{BIN} {flaky}"])
        self.assertEqual([(r["executed"], r["seconds"], r["total_attempt_seconds"]) for r in verdict["workers"]],
                         [(200, 100.0, 100.5), (0, 0.0, 0.0)])
        self.assertLess(peak, truncated.stat().st_size // 4)

    def test_failed_test_is_red(self):
        name = self.p["workers"][0]["tests"][0][1]
        self.worker_artifacts(self.p, overrides={0: self.cases_for(0, **{name: "<failure/>"})})
        rc, verdict, _ = self.audit()
        self.assertEqual((rc, self.kinds(verdict)), (1, {"failed"}))

    def test_duplicate_testcase_is_red(self):
        self.worker_artifacts(self.p, overrides={0: self.cases_for(0) + self.cases_for(0)[:1]})
        rc, verdict, _ = self.audit()
        self.assertEqual((rc, self.kinds(verdict)), (1, {"duplicate"}))

    def test_artifact_from_another_run_or_archive_is_red(self):
        self.worker_artifacts(self.p)
        meta = json.loads((self.dir / "results/worker-0/worker.json").read_text())
        self.write("results/worker-0/worker.json", {**meta, "run_id": "6", "archive_sha256": "0" * 64})
        self.write("results/worker-9/junit.xml", junit([]))
        rc, verdict, _ = self.audit()
        self.assertEqual((rc, self.kinds(verdict)), (1, {"bad-identity", "unplanned-artifact"}))
        details = " ".join(p["detail"] for p in verdict["problems"])
        self.assertIn("run_id='6'", details)
        self.assertIn("archive_sha256='000", details)

    def test_null_or_non_object_worker_identity_is_red(self):
        for text in ("null", "[]", '"worker"'):
            with self.subTest(text):
                self.worker_artifacts(self.p)
                self.write("results/worker-0/worker.json", text)
                rc, verdict, _ = self.audit()
                self.assertEqual((rc, self.kinds(verdict)), (1, {"bad-identity"}))

    def test_retry_time_is_summed_apart_from_wall_time(self):
        i = self.flaky_worker
        cases = [(n, '<flakyFailure time="120"/>' if n == FLAKY else "", 1 if n == FLAKY else 0.5)
                 for n in self.worker_tests(self.p, i)]
        self.worker_artifacts(self.p, overrides={i: cases})
        rc, verdict, _ = self.audit()
        self.assertEqual(rc, 0)
        self.assertEqual((verdict["retry_pass"][0]["seconds"], verdict["retry_pass"][0]["total_attempt_seconds"]),
                         (1.0, 121.0))
        row = verdict["workers"][i]
        self.assertEqual(row["total_attempt_seconds"] - row["seconds"], 120.0)
        timings, invalid = nci.load_timings([self.write("t.xml", junit(cases))])
        self.assertEqual((timings[(BIN, FLAKY)], invalid), (121.0, 0))

    def test_retries_under_different_tags_count_toward_one_limit(self):
        i = self.flaky_worker
        body = '<flakyFailure time="2"/><rerunError time="3"/>'
        self.worker_artifacts(self.p, overrides={i: self.cases_for(i, **{FLAKY: body})})
        rc, verdict, _ = self.audit()
        self.assertEqual((rc, self.kinds(verdict)), (1, {"retry-over-limit"}))
        flaky = [p for p in verdict["problems"] if p["kind"] == "retry-over-limit"]
        self.assertEqual(flaky[0]["detail"], "3 attempts; at most one retry is allowed")
        self.assertEqual(verdict["workers"][i]["total_attempt_seconds"] - verdict["workers"][i]["seconds"], 5.0)

    def test_unreadable_retry_time_is_red(self):
        i = self.flaky_worker
        cases = [(n, '<flakyFailure time="x"/>' if n == FLAKY else "", 0.5) for n in self.worker_tests(self.p, i)]
        self.worker_artifacts(self.p, overrides={i: cases})
        rc, verdict, _ = self.audit()
        self.assertEqual((rc, self.kinds(verdict)), (1, {"bad-time"}))

    def test_tampered_plan_is_rejected(self):
        plan_path = self.dir / "plan/plan.json"
        plan = json.loads(plan_path.read_text())
        plan["workers"][0]["tests"].pop()
        plan_path.write_text(json.dumps(plan))
        rc, verdict, err = self.audit()
        self.assertEqual((rc, verdict), (1, None))
        self.assertIn("plan digest", err)

    def test_allowlisted_retry_pass_is_green_and_named_in_summary(self):
        i = self.flaky_worker
        self.worker_artifacts(self.p, overrides={i: self.cases_for(i, **{FLAKY: '<flakyFailure time="0.1"/>'})})
        rc, verdict, _ = self.audit()
        self.assertEqual((rc, verdict["verdict"]), (0, "pass"))
        self.assertEqual(verdict["retry_pass"], [{"id": f"{BIN} {FLAKY}", "worker": i, "attempts": 2,
                                                  "seconds": 0.5, "total_attempt_seconds": 0.6,
                                                  "issue": "#1", "expires": "2026-12-31"}])
        self.assertIn(f"| `{BIN} {FLAKY}` | 2 | 0.5 | 0.6 | #1 |", (self.dir / "summary.md").read_text())
        self.assertIn(f"::warning title=FLAKY tests passed only on retry (1)::{BIN} {FLAKY}\n", self.out.getvalue())

    def test_exhausted_retry_is_red(self):
        i = self.flaky_worker
        body = '<failure/><rerunFailure time="0.1"/>'
        self.worker_artifacts(self.p, overrides={i: self.cases_for(i, **{FLAKY: body})})
        rc, verdict, _ = self.audit()
        self.assertEqual((rc, self.kinds(verdict)), (1, {"retry-exhausted"}))
        self.assertEqual(verdict["retry_pass"], [])

    def test_retry_outside_allowlist_is_red_even_when_it_passed(self):
        name = next(t[1] for t in self.p["workers"][0]["tests"] if t[1] != FLAKY)
        self.worker_artifacts(self.p, overrides={0: self.cases_for(0, **{name: '<flakyFailure time="0.1"/>'})})
        rc, verdict, _ = self.audit()
        self.assertEqual((rc, self.kinds(verdict)), (1, {"retry-not-allowed"}))

    def test_more_than_one_retry_is_red_even_when_allowlisted(self):
        i = self.flaky_worker
        body = '<flakyFailure time="0.1"/><flakyFailure time="0.1"/>'
        self.worker_artifacts(self.p, overrides={i: self.cases_for(i, **{FLAKY: body})})
        rc, verdict, _ = self.audit()
        self.assertEqual((rc, self.kinds(verdict)), (1, {"retry-over-limit"}))


class AuditAllOnce(Fixture):
    """PR and main plans: any test may pass on its one retry, and is named as FLAKY."""
    NAMES = ["m::a", "m::b", "m::c", "m::d", FLAKY]

    def setUp(self):
        super().setUp()
        self.p = self.plan_ok(self.NAMES, workers=2, mode="all-once")

    def with_bodies(self, **bodies):
        overrides = {w["index"]: [(t[1], bodies.get(t[1].replace("::", "_"), ""), 0.5) for t in w["tests"]]
                     for w in self.p["workers"]}
        self.worker_artifacts(self.p, overrides=overrides)
        return self.audit()

    def test_retry_pass_of_any_test_is_green_counted_once_and_annotated(self):
        rc, verdict, _ = self.with_bodies(m_a='<flakyFailure time="0.1"/>', m_c='<flakyFailure time="0.2"/>')
        self.assertEqual((rc, verdict["verdict"], verdict["retry_mode"]), (0, "pass", "all-once"))
        self.assertEqual((verdict["totals"]["executed"], verdict["totals"]["passed"]), (5, 5))
        self.assertEqual(verdict["totals"]["retry_pass"], 2)
        self.assertEqual([(r["id"], r["attempts"], r["issue"]) for r in verdict["retry_pass"]],
                         [(f"{BIN} m::a", 2, None), (f"{BIN} m::c", 2, None)])
        self.assertIn(f"| `{BIN} m::a` | 2 | 0.5 | 0.6 | - | - |", (self.dir / "summary.md").read_text())
        self.assertIn(f"::warning title=FLAKY tests passed only on retry (2)::{BIN} m::a%0A{BIN} m::c\n",
                      self.out.getvalue())

    def test_failure_on_both_attempts_is_still_red(self):
        rc, verdict, _ = self.with_bodies(m_a='<failure/><rerunFailure time="0.1"/>')
        self.assertEqual((rc, self.kinds(verdict), verdict["retry_pass"]), (1, {"retry-exhausted"}, []))
        self.assertNotIn("::warning", self.out.getvalue())

    def test_more_than_one_retry_is_still_red(self):
        rc, verdict, _ = self.with_bodies(m_a='<flakyFailure time="0.1"/><flakyFailure time="0.1"/>')
        self.assertEqual((rc, self.kinds(verdict)), (1, {"retry-over-limit"}))


class VerifyArchive(Fixture):
    def setUp(self):
        super().setUp()
        self.p = self.plan_ok(["m::a", "m::b"], workers=1)

    def verify(self, **kw):
        argv = {"--plan": self.dir / "plan/plan.json", "--worker": 0, "--archive": self.archive,
                "--config": self.dir / "plan/worker-0.toml", "--sha": SHA, "--run-id": "7",
                "--record": self.dir / "rec"}
        argv.update(kw)
        return self.run_cli("verify-archive", *[x for pair in argv.items() for x in pair])

    def test_matching_worker_records_its_identity(self):
        rc, err = self.verify()
        self.assertEqual(rc, 0, err)
        meta = json.loads((self.dir / "rec/worker.json").read_text())
        self.assertEqual((meta["sha"], meta["archive_sha256"]), (SHA, self.p["identity"]["archive_sha256"]))

    def test_mismatched_inputs_are_refused_without_a_record(self):
        other = self.write("other.toml", "x")
        cases = [({"--sha": "b" * 40}, "is not the planned"), ({"--run-id": "8"}, "run 8"),
                 ({"--config": other}, "not the planned worker-0.toml")]
        for kw, needle in cases:
            with self.subTest(needle):
                rc, err = self.verify(**kw)
                self.assertEqual(rc, 1)
                self.assertIn(needle, err)
        self.archive.write_bytes(b"rebuilt")
        rc, err = self.verify()
        self.assertIn("archive digest differs", err)
        self.assertFalse((self.dir / "rec/worker.json").exists())

    def test_cli_retry_override_in_environment_is_refused(self):
        for name in nci.FORBIDDEN_ENV:
            with self.subTest(name=name), mock.patch.dict(os.environ, {name: "3"}):
                rc, err = self.verify()
                self.assertEqual(rc, 1)
                self.assertIn(f"{name} is set", err)


def source_losses(removed=None, ignored=None, present=None):
    """rust_test_sources.py removed JSON: per-platform removed and runnable->ignored names."""
    empty = {"linux": [], "macos": [], "windows": []}
    doc = {"removed": {**empty, **(removed or {})}, "runnable_to_ignored": {**empty, **(ignored or {})}}
    if present is not None:
        doc["present_tests"] = {**empty, **present}
    return doc


class BaseDiff(Fixture):
    def diff(self, base_sha, baseline="base/plan.json", rows="", source=None, base_rows=""):
        self.write("justify.txt", rows)
        self.write("source-removed.json", source or source_losses())
        return self.run_cli("base-diff", "--plan", self.dir / "plan/plan.json", "--baseline", self.dir / baseline,
                            "--head-sha", SHA, "--head-run-id", "7", "--comparison-base-sha", base_sha, "--justifications", self.dir / "justify.txt",
                            "--base-justifications", self.write("base-justify.txt", base_rows),
                            "--source-removed", self.dir / "source-removed.json", "--json-out", self.dir / "diff.json")

    def test_baseline_from_another_sha_or_missing_is_refused(self):
        self.plan_ok(["m::a", "m::b"], workers=1, out="base")
        self.plan_ok(["m::a", "m::b"], workers=1)
        rc, err = self.diff("c" * 40)
        self.assertEqual(rc, 2)
        self.assertIn(f"need {'c' * 40} linux-lib", err)
        rc, err = self.diff(SHA, baseline="absent.json")
        self.assertEqual(rc, 2)
        self.assertIn("no baseline plan", err)

    def test_baseline_with_other_build_under_same_scope_is_refused(self):
        self.plan_ok(["m::a", "m::b"], workers=1, out="base", build={**BUILD, "--features": "default,extra"})
        self.plan_ok(["m::a", "m::b"], workers=1)
        rc, err = self.diff(SHA)
        self.assertEqual(rc, 2)
        self.assertIn("under the same scope", err)
        self.plan_ok(["m::a", "m::b"], workers=1, out="base", build={**BUILD, "--rust-version": "1.95.0"})
        self.assertEqual(self.diff(SHA)[0], 0)

    def test_removed_and_newly_ignored_tests_fail_without_rows(self):
        self.plan_ok(["m::a", "m::b", "m::c"], workers=1, out="base")
        self.plan_ok(["m::a", "m::new"], ignored=["m::b"], workers=1)
        rc, err = self.diff(SHA, source=source_losses(present={}))
        diff = json.loads((self.dir / "diff.json").read_text())
        self.assertEqual(rc, 1)
        self.assertEqual((diff["removed"], diff["runnable_to_ignored"], diff["added"]),
                         ([f"{BIN} m::c"], [f"{BIN} m::b"], [f"{BIN} m::new"]))
        self.assertEqual(diff["unjustified"], [f"{BIN} m::b | runnable->ignored", f"{BIN} m::c | removed"])
        self.assertIn(f"lost without a justification row: {BIN} m::c | removed", err)

    def test_equal_names_in_separate_libs_do_not_mask_a_removal(self):
        self.plan_ok(["m::same"], workers=1, out="base", member=["m::same", "m::retained"])
        self.plan_ok(["m::same"], workers=1, member=["m::retained"])
        source = {"by_binary": source_losses()}
        rc, err = self.diff(SHA, source=source)
        self.assertEqual(rc, 1, err)
        self.assertIn("lost without a justification row: adk-store m::same | removed", err)
        self.assertNotIn(f"{BIN} m::same | removed", err)

    def test_verified_source_relocation_keeps_linux_and_native_coverage(self):
        old, new = [BIN, "m::old"], ["adk-store", "m::new"]
        self.plan_ok(["m::old", "m::keep"], workers=1, out="base")
        self.plan_ok(["m::keep", "m::new"], workers=1, member=["m::new"])
        platforms = ("linux", "macos", "windows")
        source = {"by_binary": source_losses(
            removed={p: [old] for p in platforms}, present={p: [old, new] for p in platforms}),
            "relocated": {p: [[old, new]] for p in platforms}}
        rc, err = self.diff(SHA, source=source)
        self.assertEqual(rc, 0, err)
        result = json.loads((self.dir / "diff.json").read_text())
        self.assertEqual((result["removed"], result["added"], result["platform_losses"]),
                         ([], [f"{BIN} m::new"], {}))
        self.assertEqual(result["relocated"], source["relocated"])
        self.plan_ok(["m::keep", "m::new"], workers=1, member=[], member_ignored=["m::new"])
        rc, err = self.diff(SHA, source=source)
        self.assertEqual(rc, 1, err)
        self.assertIn("relocation disagrees with compiled plans", err)

    def test_landed_removals_warn_once_in_log_and_summary(self):
        self.same_plans()
        rows = (f"{BIN} m::landed | removed | merged into m::a\n"
                f"{BIN} m::typo | runnable->ignored | visibly misspelled row\n")
        summary = self.dir / "summary.md"
        with mock.patch.dict(os.environ, {"GITHUB_STEP_SUMMARY": str(summary)}):
            rc, err = self.diff(SHA, rows=rows, source=source_losses(present={}))
        self.assertEqual(rc, 0, err)
        self.assertEqual(err.splitlines(), ["WARN justification rows: 2 landed (tests absent from base and head)"])
        self.assertEqual([line for line in summary.read_text().splitlines() if "WARN" in line], [f"- {err.strip()}"])
        diff = json.loads((self.dir / "diff.json").read_text())
        self.assertEqual(diff["landed_justifications"],
                         [f"{BIN} m::landed | removed", f"{BIN} m::typo | runnable->ignored"])
        self.assertEqual(diff["stale_justifications"], diff["landed_justifications"])
        self.assertEqual(diff["unjustified"], [])

    def test_native_presence_or_incomplete_evidence_warns_without_classifying_rows_as_landed(self):
        self.plan_ok(["m::a"], workers=1, out="base")
        self.plan_ok(["m::a"], workers=1)
        sources = [source_losses(), source_losses(present={"macos": ["m::native"]}),
                   source_losses(present={"windows": ["m::native"]})]
        for evidence in ({"macos": []}, {"macos": [], "windows": None},
                         {"macos": [], "windows": [False]}):
            sources.append({**source_losses(), "present_tests": evidence})
        for source in sources:
            with self.subTest(source=source):
                rc, err = self.diff(SHA, rows=f"{BIN} m::native | removed | native row\n", source=source)
                self.assertEqual(rc, 0, err)
                self.assertIn(f"WARN justification row matches no loss against {SHA}: {BIN} m::native | removed", err)
                self.assertEqual(json.loads((self.dir / "diff.json").read_text())["landed_justifications"], [])

    def test_base_ignored_or_head_only_presence_warns_without_classifying_rows_as_landed(self):
        self.plan_ok(["m::a"], ignored=["m::ignored"], workers=1, out="base")
        self.plan_ok(["m::a", "m::new"], ignored=["m::ignored"], workers=1)
        for name in ("m::ignored", "m::new"):
            with self.subTest(name=name):
                rc, err = self.diff(SHA, rows=f"{BIN} {name} | removed | still here\n",
                                    source=source_losses(present={}))
                self.assertEqual(rc, 0, err)
                self.assertIn(f"WARN justification row matches no loss against {SHA}: {BIN} {name} | removed", err)

    def test_rows_matching_each_loss_exactly_pass(self):
        self.plan_ok(["m::a", "m::b", "m::c"], workers=1, out="base")
        self.plan_ok(["m::a"], ignored=["m::b"], workers=1)
        rows = f"# intended\n{BIN} m::c | removed | merged into m::a\n{BIN} m::b | runnable->ignored | needs a GPU\n"
        self.assertEqual(self.diff(SHA, rows=rows), (0, ""))

    def test_removal_prefix_covers_partial_losses_but_not_ignore_changes(self):
        self.plan_ok(["m::tests::gone_a", "m::tests::gone_b", "m::tests::kept", "m::tests_extra::gone"], workers=1, out="base")
        self.plan_ok(["m::tests_extra::gone"], ignored=["m::tests::kept"], workers=1)
        for prefix in ("m::*", "m::tests::*", "m::tests::gone_*"):
            rc, err = self.diff(SHA, rows=f"{BIN} {prefix} | removed | obsolete cases\n")
            self.assertEqual(rc, 1, err)
            diff = json.loads((self.dir / "diff.json").read_text())
            self.assertEqual(diff["unjustified"], [f"{BIN} m::tests::kept | runnable->ignored"])

    def test_landed_prefix_requires_a_new_reason_for_the_next_removal(self):
        self.plan_ok(["m::tests::next", "m::tests::keep"], workers=1, out="base")
        self.plan_ok(["m::tests::keep"], workers=1)
        for scope in ("", "[platform=linux] "):
            old = f"{BIN} m::tests::* | removed | {scope}first batch\n"
            rc, err = self.diff(SHA, rows=old, base_rows=old)
            self.assertEqual(rc, 1, err)
            self.assertIn(f"lost without a justification row: {BIN} m::tests::next | removed", err)
            for target in ("m::tests::next", "m::tests::*"):
                new = f"{BIN} {target} | removed | {scope}second batch\n"
                self.assertEqual(self.diff(SHA, rows=old + new, base_rows=old), (0, ""))

    def test_unmatched_rows_warn_on_every_platform(self):
        self.same_plans()
        rows = f"{BIN} m::a | removed | still runnable\n" + "".join(
            self.scoped_row(p) for p in ("linux", "macos", "windows"))
        rows += f"{BIN} m::gone::* | removed | no longer relevant\n"
        summary = self.dir / "summary.md"
        with mock.patch.dict(os.environ, {"GITHUB_STEP_SUMMARY": str(summary)}):
            rc, err = self.diff(SHA, rows=rows, source=source_losses(present={}))
        self.assertEqual(rc, 0, err)
        for output in (err, summary.read_text()):
            self.assertEqual(output.count("WARN justification row matches no loss"), 4)
            self.assertIn("1 landed", output)

    def test_module_prefix_and_overlapping_test_row_are_duplicates(self):
        prefix = f"{BIN} m::tests::* | removed | module retired\n"
        individual = f"{BIN} m::tests::nested::gone | removed | [platform=windows] old test\n"
        for rows in (prefix + individual, individual + prefix):
            with self.subTest(rows=rows), self.assertRaisesRegex(nci.PlanError, "is listed twice"):
                nci.load_justifications(self.write("justify.txt", rows))
        scoped = prefix.replace("module retired", "[platform=linux] module retired")
        self.assertEqual(len(nci.load_justifications(self.write("justify.txt", scoped + individual))), 2)

    def test_conflicting_removal_files_fail_base_diff(self):
        self.same_plans()
        for name in ("one", "two"):
            self.write(f"test-removals/{name}.txt", f"{BIN} m::a | removed | {name}\n")
        rc, err = self.diff(SHA)
        self.assertEqual(rc, 1, err)
        self.assertIn("two.txt:1: agentdesk m::a removed is listed twice", err)

    def test_stale_rows_warn_but_wrong_kind_leaves_the_loss_unjustified(self):
        self.plan_ok(["m::a", "m::b"], workers=1, out="base")
        self.plan_ok(["m::a"], workers=1)
        cases = ((f"{BIN} m::b | removed | gone\n{BIN} m::a | removed | still here\n", f"{BIN} m::a | removed", 0),
                 (f"{BIN} m::b | runnable->ignored | wrong kind\n", f"{BIN} m::b | runnable->ignored", 1))
        for rows, stale, status in cases:
            with self.subTest(rows=rows):
                rc, err = self.diff(SHA, rows=rows, source=source_losses(present={}))
                self.assertEqual(rc, status, err)
                self.assertIn(f"WARN justification row matches no loss against {SHA}: {stale}", err)
        for rows in ("m::b | removed | no binary\n", f"{BIN} m::b | deleted | bad kind\n", f"{BIN} m::b | removed |\n",
                     f"{BIN} m::b | removed | a\n{BIN} m::b | removed | b\n"):
            with self.subTest(rows=rows):
                self.assertEqual(self.diff(SHA, rows=rows)[0], 1)

    def test_tests_only_macos_or_windows_compiled_need_rows_too(self):
        self.plan_ok(["m::a"], workers=1, out="base")
        self.plan_ok(["m::a"], workers=1)
        source = source_losses(removed={"macos": ["m::mac"], "windows": ["m::win", "m::mac"]})
        rc, err = self.diff(SHA, source=source)
        self.assertEqual(rc, 1)
        self.assertEqual(json.loads((self.dir / "diff.json").read_text())["platform_losses"],
                         {f"{BIN} m::mac | removed": ["macos", "windows"], f"{BIN} m::win | removed": ["windows"]})
        rows = f"{BIN} m::mac | removed | macOS API retired\n{BIN} m::win | removed | Win32 path retired\n"
        self.assertEqual(self.diff(SHA, rows=rows, source=source), (0, ""))

    def test_native_only_tests_newly_ignored_need_a_runnable_to_ignored_row(self):
        self.plan_ok(["m::a"], workers=1, out="base")
        self.plan_ok(["m::a"], workers=1)
        source = source_losses(ignored={"windows": ["m::win"], "macos": ["m::mac"]})
        rc, err = self.diff(SHA, source=source)
        self.assertEqual(rc, 1)
        self.assertIn(f"lost without a justification row: {BIN} m::win | runnable->ignored", err)
        exact = f"{BIN} m::win | runnable->ignored | flaky on hosted Windows\n{BIN} m::mac | runnable->ignored | x\n"
        self.assertEqual(self.diff(SHA, rows=exact, source=source), (0, ""))
        wrong_kind = exact.replace("m::win | runnable->ignored", "m::win | removed")
        rc, err = self.diff(SHA, rows=wrong_kind, source=source)
        self.assertEqual(rc, 1)
        self.assertIn(f"{BIN} m::win | runnable->ignored", err)
        self.assertIn(f"matches no loss against {SHA}: {BIN} m::win | removed", err)
        rc, err = self.diff(SHA, rows=exact, source=source_losses())
        self.assertEqual(rc, 0, err)
        self.assertIn(f"WARN justification row matches no loss against {SHA}: {BIN} m::win | runnable->ignored", err)

    def test_pure_addition_passes(self):
        self.plan_ok(["m::a"], workers=1, out="base")
        self.plan_ok(["m::a", "m::b"], workers=1)
        self.assertEqual(self.diff(SHA)[0], 0)

    def scoped_row(self, platform="windows"):
        return f"{BIN} m::native | removed | [platform={platform}] Unix coverage retained\n"

    def same_plans(self):
        self.plan_ok(["m::a"], workers=1, out="base")
        self.plan_ok(["m::a"], workers=1)

    def test_platform_loss_requires_a_matching_platform_reason(self):
        self.same_plans()
        source = source_losses(removed={"windows": ["m::native"]}, present={"macos": ["m::native"]})
        for rows in ("", self.scoped_row("macos")):
            with self.subTest(rows=rows):
                self.assertEqual(self.diff(SHA, rows=rows, source=source)[0], 1)
        self.assertEqual(self.diff(SHA, rows=self.scoped_row(), source=source), (0, ""))
        source["removed"]["macos"] = ["m::native"]
        self.assertEqual(self.diff(SHA, rows=self.scoped_row(), source=source)[0], 1)
        self.assertEqual(self.diff(SHA, rows=self.scoped_row() + self.scoped_row("macos"), source=source)[0], 0)

    def test_landed_platform_reason_keeps_coverage_on_another_platform(self):
        self.same_plans()
        for target, other in (("windows", "macos"), ("macos", "windows"), ("linux", "macos")):
            with self.subTest(target=target):
                source = source_losses(present={other: ["m::native"]})
                source["present_tests"].setdefault("linux", [])
                rc, err = self.diff(SHA, rows=self.scoped_row(target), source=source)
                self.assertEqual(rc, 0, err)
                self.assertNotIn("WARN", err)
                diff = json.loads((self.dir / "diff.json").read_text())
                self.assertEqual(diff["stale_justifications"], [])
                self.assertEqual(diff["platform_justifications"], [f"{BIN} m::native | removed | platform={target}"])

    def test_platform_reason_is_stale_when_its_target_still_has_the_test(self):
        self.same_plans()
        for platform, other in (("linux", "macos"), ("macos", "windows"), ("windows", "macos")):
            with self.subTest(platform=platform):
                source = source_losses(present={platform: ["m::native"], other: ["m::native"]})
                rc, err = self.diff(SHA, rows=self.scoped_row(platform), source=source)
                self.assertEqual(rc, 0, err)
                self.assertIn(f"WARN justification row matches no loss against {SHA}", err)
        for source in (source_losses(present={"windows": ["m::native"], "macos": ["m::native"]}),
                       source_losses(), {**source_losses(present={}), "present_tests": {"macos": []}}):
            with self.subTest(source=source):
                rc, err = self.diff(SHA, rows=self.scoped_row(), source=source)
                self.assertEqual(rc, 0, err)
                self.assertIn("WARN justification row matches no loss", err)

    def test_platform_reason_is_stale_after_the_test_disappears_everywhere(self):
        self.same_plans()
        rc, err = self.diff(SHA, rows=self.scoped_row(), source=source_losses(present={}))
        self.assertEqual(rc, 0, err)
        self.assertIn("WARN justification row matches no loss", err)

    def test_platform_history_uses_current_coverage_not_the_removed_baseline(self):
        self.plan_ok(["m::a", "m::native"], workers=1, out="base")
        self.plan_ok(["m::a"], workers=1)
        source = source_losses(present={})
        source["present_tests"]["linux"] = ["m::native"]
        source["removed"]["linux"] = ["m::native"]
        rows = self.scoped_row("linux") + self.scoped_row("windows")
        rc, err = self.diff(SHA, rows=rows, source=source)
        self.assertEqual(rc, 0, err)
        self.assertIn("WARN justification row matches no loss", err)
        source["present_tests"]["macos"] = ["m::native"]
        self.assertEqual(self.diff(SHA, rows=rows, source=source), (0, ""))

    def test_platform_history_subtracts_native_losses_from_union_presence(self):
        self.same_plans()
        source = source_losses(removed={"macos": ["m::native"]}, present={"macos": ["m::native"]})
        rows = self.scoped_row("macos") + self.scoped_row("windows")
        rc, err = self.diff(SHA, rows=rows, source=source)
        self.assertEqual(rc, 0, err)
        self.assertIn("WARN justification row matches no loss", err)
        self.plan_ok(["m::a", "m::native"], workers=1)
        source["present_tests"]["linux"] = ["m::native"]
        self.assertEqual(self.diff(SHA, rows=rows, source=source), (0, ""))

    def test_unscoped_reason_still_covers_native_losses_and_warns_when_stale(self):
        self.same_plans()
        row = f"{BIN} m::native | removed | legacy reason\n"
        source = source_losses(removed={"windows": ["m::native"]})
        self.assertEqual(self.diff(SHA, rows=row, source=source), (0, ""))
        rc, err = self.diff(SHA, rows=row, source=source_losses(present={}))
        self.assertEqual(rc, 0, err)
        self.assertIn("1 landed", err)
        rc, err = self.diff(SHA, rows=row, source=source_losses(present={"macos": ["m::native"]}))
        self.assertEqual(rc, 0, err)
        self.assertIn("WARN justification row matches no loss", err)
        source = source_losses(present={})
        source["present_tests"]["linux"] = [False]
        self.assertEqual(self.diff(SHA, rows=row, source=source)[0], 0)

    def test_platform_scope_rejects_unknown_malformed_and_overlapping_rows(self):
        self.same_plans()
        source = source_losses(removed={"windows": ["m::native"]}, present={"macos": ["m::native"]})
        for rows in (self.scoped_row("windwos"), self.scoped_row("windows,macos"),
                     self.scoped_row().replace("platform=", "platform=="),
                     self.scoped_row().replace("] Unix coverage retained", "]"),
                     self.scoped_row() + self.scoped_row(),
                     self.scoped_row() + f"{BIN} m::native | removed | ambiguous legacy row\n",
                     self.scoped_row().replace(" | removed |", " | runnable->ignored |")):
            with self.subTest(rows=rows):
                self.assertEqual(self.diff(SHA, rows=rows, source=source)[0], 1)


class NativePlan(Fixture):
    def test_only_plans_the_non_pg_names(self):
        self.write("pg.json", {"non_pg": ["m::a", "m::ign"]})
        plan = self.plan_ok(["m::a", "m::pg"], ignored=["m::ign"], workers=1,
                            build={**BUILD, "--only": self.dir / "pg.json"})
        self.assertEqual((self.worker_tests(plan, 0), plan["ignored"]), (["m::a"], [[BIN, "m::ign"]]))
        self.write("pg.json", {"non_pg": ["m::a", "m::gone"]})
        self.assertIn("outside the listed universe", self.plan(["m::a"], workers=1,
                                                              build={**BUILD, "--only": self.dir / "pg.json"})[1])

    def test_only_uses_binary_qualified_names_in_a_workspace(self):
        args = {**BUILD, "--only": self.write("pg.json", {"non_pg_ids": [[BIN, "m::same"]]})}
        plan = self.plan_ok(["m::same"], member=["m::same"], workers=1, build=args)
        self.assertEqual(plan["workers"][0]["tests"], [[BIN, "m::same"]])
        self.write("pg.json", {"non_pg": ["m::same"]})
        _, err = self.plan(["m::same"], member=["m::same"], workers=1, build=args)
        self.assertIn("binary-qualified test ID", err)


class ScriptRepo(Fixture):
    """A git checkout holding the CI scripts, with gh and cargo stubbed by the subclass texts."""

    LIB = "#[test]\nfn a() {}\n#[cfg(windows)]\n#[test]\nfn w() {}\n"
    # Like gh: `run list` filters by workflow, commit, status or conclusion and limit before --jq runs on
    # the --json fields; `run download` fails without the artifact and never overwrites a file.
    GH = """#!/usr/bin/env python3
import json, os, shutil, subprocess, sys
args = sys.argv[1:]
if os.environ.get("GH_LOG"):
    with open(os.environ["GH_LOG"], "a") as log:
        log.write(" ".join(args) + "\\n")
opt = lambda name: args[args.index(name) + 1] if name in args else None
if args[:2] == ["run", "list"] and opt("--workflow") in ("ci-main.yml", "ci-main-build.yml"):
    runs = [r for r in json.loads(os.environ["GH_RUNS"]) if r["headSha"] == opt("--commit")
            and r["workflow"] == opt("--workflow")]
    runs = [r for r in runs if opt("--status") in (None, r["status"], r["conclusion"])][:int(opt("--limit") or 20)]
    doc = json.dumps([{f: r[f] for f in opt("--json").split(",")} for r in runs])
    sys.stdout.write(subprocess.run(["jq", "-r", opt("--jq")], input=doc, capture_output=True, text=True,
                                    check=True).stdout if opt("--jq") else doc)
elif args[:2] == ["run", "download"] and opt("--name") == "nextest-baseline":
    src, dest = os.path.join(os.environ["GH_ARTIFACTS"], args[2]), opt("--dir")
    if not os.path.isfile(os.path.join(src, "plan.json")):
        sys.exit("no valid artifacts found to download")
    os.makedirs(dest, exist_ok=True)
    if os.path.exists(os.path.join(dest, "plan.json")):
        sys.exit("plan.json: file exists")
    shutil.copy(os.path.join(src, "plan.json"), dest)
    sys.exit(1 if os.path.exists(os.path.join(src, "partial")) else 0)
else:
    sys.exit(9)
"""
    CARGO = """#!/bin/sh
echo "$*" >> "$CARGO_LOG"
[ "$2" = --version ] && { echo "cargo-nextest 0.9.149"; exit 0; }
if [ "$2" = archive ]; then while [ "$1" != --archive-file ]; do shift; done; echo bytes > "$2"; exit 0; fi
[ "$2" = list ] && cat "$BASE_LIST"
"""

    def setUp(self):
        super().setUp()
        import shutil
        import subprocess
        self.sp = subprocess
        self.repo = self.dir / "repo"
        for rel in ("scripts/ci/nextest_ci.py", "scripts/ci/nextest_required.py",
                    "scripts/ci/rust_test_sources.py", "scripts/ci/rust_test_relocations.py",
                    "scripts/ci/nextest_removal.py", "scripts/ci/pr_nextest.py", "scripts/ci/nextest_archives.py",
                    "scripts/ci/nextest-base-diff.sh", ".config/nextest.toml",
                    "scripts/ci/nextest-native.sh", "scripts/ci/pg_test_classifier.py", "scripts/ci/workspace_deps.py",
                    "scripts/ci/pg_self_exec.py", "scripts/ci/nextest_base_config.py",
                    "scripts/ci/nextest-retry-policy.toml"):
            (self.repo / rel).parent.mkdir(parents=True, exist_ok=True)
            shutil.copy(ROOT / rel, self.repo / rel)
        # Only the header: the rows a real change carries match no loss in this fixture.
        rows = (ROOT / "scripts/ci/test-removal-justifications.txt").read_text().splitlines(keepends=True)
        (self.repo / "scripts/ci/test-removal-justifications.txt").write_text("".join(r for r in rows if r.startswith("#")))
        (self.repo / "Cargo.toml").write_text('[package]\nname = "agentdesk"\n')
        (self.repo / "src").mkdir()
        self.base_sha = self.commit(self.LIB, "base")
        self.git("update-ref", "refs/remotes/origin/main", self.base_sha)
        self.bin = self.dir / "bin"
        self.bin.mkdir()
        for name, text in (("gh", self.GH), ("cargo", self.CARGO), ("cargo-nextest", self.CARGO)):
            (self.bin / name).write_text(text)
            (self.bin / name).chmod(0o755)
        self.write("base-list.json", nextest_list(["m::a"]))

    def git(self, *argv):
        return self.sp.run(["git", "-C", str(self.repo), *argv], check=True, capture_output=True, text=True).stdout.strip()

    def commit(self, lib, message):
        (self.repo / "src/lib.rs").write_text(lib)
        if not (self.repo / ".git").exists():
            self.git("init", "-q")
        self.git("add", "-A")
        self.git("-c", "user.name=t", "-c", "user.email=t@t", "commit", "-qm", message)
        return self.git("rev-parse", "HEAD")

    def head_plan(self, names, lib=None):
        head = self.commit(lib or self.LIB + "#[test]\nfn b() {}\n", "head")
        self.plan_ok(names, workers=1, out="nextest/plan", sha=head)
        return head

    def baseline(self, names, out="main", **kw):
        self.plan_ok(names, workers=1, out=out, sha=kw.pop("sha", self.base_sha), **kw)
        return self.dir / out / "plan.json"

    def main_runs(self, *runs, workflow="ci-main.yml"):
        """gh env for CI Main runs, newest first: (id, event, status, conclusion, baseline plan or None,
        download fails after writing the plan[, head SHA, default the base])."""
        import shutil
        rows = []
        for run_id, event, status, conclusion, plan, partial, *sha in runs:
            rows.append({"databaseId": int(run_id), "headSha": sha[0] if sha else self.base_sha, "event": event,
                         "status": status, "conclusion": conclusion, "workflow": workflow})
            if plan:
                (self.dir / "artifacts" / run_id).mkdir(parents=True, exist_ok=True)
                shutil.copy(plan, self.dir / "artifacts" / run_id / "plan.json")
                if partial:
                    (self.dir / "artifacts" / run_id / "partial").write_text("")
        return {"GH_RUNS": json.dumps(rows)}

    def main_success(self, plan):
        return self.main_runs(("5", "push", "completed", "success", plan, False))

    def run_script(self, head, cwd=None, **env):
        summary = self.dir / "summary.md"
        summary.write_text("")
        cwd = cwd or self.repo
        full = {**os.environ, "PATH": f"{self.bin}{os.pathsep}{os.environ['PATH']}", "PR_HEAD_SHA": head,
                "GITHUB_SHA": head, "GITHUB_RUN_ID": "7", "GITHUB_REPOSITORY": "o/r", "GITHUB_WORKSPACE": str(cwd), "GITHUB_STEP_SUMMARY": str(summary),
                "CARGO_LOG": str(self.dir / "cargo.log"), "BASE_LIST": str(self.dir / "base-list.json"),
                "GH_RUNS": "[]", "GH_ARTIFACTS": str(self.dir / "artifacts"), "GH_LOG": str(self.dir / "gh.log"),
                **env}
        full.pop("GITHUB_OUTPUT", None)
        done = self.sp.run(["bash", "scripts/ci/nextest-base-diff.sh", str(self.dir / "nextest")], cwd=cwd,
                           env=full, capture_output=True, text=True)
        cargo = (self.dir / "cargo.log").read_text() if (self.dir / "cargo.log").exists() else ""
        return done.returncode, done.stdout + done.stderr, summary.read_text(), cargo



class BaseDiffScript(ScriptRepo):
    from tests.test_nextest_timings import test_older_compatible_baseline_keeps_removal_failure

    def test_removal_files_and_legacy_list_share_the_comparison_base(self):
        directory = "repo/scripts/ci/test-removals"
        self.write(f"{directory}/old.txt", f"{BIN} m::* | removed | previous batch\n")
        self.base_sha = self.commit(self.LIB, "previous batch")
        self.git("update-ref", "refs/remotes/origin/main", self.base_sha)
        self.write("repo/scripts/ci/test-removal-justifications.txt", f"{BIN} m::b | removed | obsolete")
        shared = f"{BIN} m::shared | removed | duplicate"
        self.write(f"{directory}/one.txt", shared + f"\n{BIN} m::c | removed | redundant")
        self.write(f"{directory}/two.txt", shared + f"\n{BIN} m::d | removed | merged")
        head = self.head_plan(["m::a"])
        base = self.baseline(["m::a", "m::b", "m::c", "m::d", "m::e", "m::shared"])
        rc, out, _, _ = self.run_script(head, **self.main_success(base))
        self.assertEqual(rc, 1, out)
        diff = json.loads((self.dir / "nextest/base/diff.json").read_text())
        self.assertEqual(diff["unjustified"], [f"{BIN} m::e | removed"])
        self.assertIn(f"{BIN} m::* | removed", diff["landed_justifications"])

    def test_main_baseline_is_used_when_it_matches(self):
        head = self.head_plan(["m::a", "m::b"])
        row = f"{BIN} m::landed | removed | removed by the preceding PR"
        (self.repo / "scripts/ci/test-removal-justifications.txt").write_text(row + "\n")
        rc, out, summary, cargo = self.run_script(head, **self.main_success(self.baseline(["m::a"])))
        self.assertEqual(rc, 0, out)
        self.assertIn("1 landed", out)
        self.assertNotIn(row, out)
        self.assertIn("against CI Main's baseline", summary)
        self.assertNotIn("archive", cargo)

    def test_baseline_of_an_unfinished_or_later_failed_main_run_is_used(self):
        head = self.head_plan(["m::a", "m::b"])
        plan = self.baseline(["m::a"])
        for status, conclusion in (("in_progress", ""), ("completed", "cancelled"), ("completed", "failure")):
            with self.subTest(status=status, conclusion=conclusion):
                (self.dir / "cargo.log").unlink(missing_ok=True)
                self.sp.run(["rm", "-rf", str(self.dir / "nextest/base"), str(self.dir / "artifacts")], check=True)
                self.git("worktree", "prune")
                rc, out, summary, cargo = self.run_script(
                    head, **self.main_runs(("7", "push", status, conclusion, plan, False)))
                self.assertEqual(rc, 0, out)
                self.assertIn(f"from run 7 ({status}/{conclusion})", summary)
                self.assertIn("against CI Main's baseline", summary)
                self.assertNotIn("archive", cargo)

    def test_newer_runs_without_the_artifact_and_pull_request_runs_are_skipped(self):
        head = self.head_plan(["m::b"])
        stale = self.baseline(["m::b"], out="stale")
        lost = self.baseline(["m::a"])
        # A pull_request run's artifact would hide the loss; the cancelled run's partial file must not block run 8.
        rc, out, summary, cargo = self.run_script(head, **self.main_runs(
            ("10", "pull_request", "completed", "success", stale, False),
            ("9", "push", "completed", "cancelled", None, False),
            ("8", "workflow_dispatch", "completed", "failure", stale, True),
            ("7", "push", "in_progress", "", lost, False)))
        self.assertEqual(rc, 1, out)
        self.assertIn("from run 7 (in_progress/)", summary)
        self.assertIn(f"lost without a justification row: {BIN} m::a | removed", out)
        self.assertNotIn("archive", cargo)

    def test_missing_or_mismatched_baseline_fails_without_an_ancestor(self):
        head = self.head_plan(["m::a", "m::b"])
        cases = (None, self.baseline(["m::a"], out="wrong-sha", sha="c" * 40),
                 self.baseline(["m::a"], build={**BUILD, "--features": "x"}))
        for plan in cases:
            with self.subTest(plan=plan):
                self.sp.run(["rm", "-rf", str(self.dir / "nextest/base")], check=True)
                self.git("worktree", "prune")
                rc, out, summary, cargo = self.run_script(head, **self.main_success(plan))
                self.assertEqual(rc, 1, out)
                self.assertIn("::warning title=nextest baseline fallback::", out)
                self.assertIn("no comparable baseline was found within 30 first-parent ancestors", summary)
                self.assertNotIn("archive", cargo)

    def test_build_only_workflow_supplies_the_exact_baseline(self):
        head = self.head_plan(["m::b"])
        rc, out, summary, _ = self.run_script(head, **self.main_runs(
            ("5", "push", "completed", "success", self.baseline(["m::a"]), False), workflow="ci-main-build.yml"))
        self.assertEqual(rc, 1, out)
        self.assertIn("from run 5 (completed/success)", summary)
        self.assertIn(f"lost without a justification row: {BIN} m::a | removed", out)

    def test_loss_fails_on_an_exact_baseline(self):
        head = self.head_plan(["m::b"])
        rc, out, _, cargo = self.run_script(head, **self.main_success(self.baseline(["m::a"])))
        self.assertEqual(rc, 1, out)
        self.assertIn(f"lost without a justification row: {BIN} m::a | removed", out)
        self.assertNotIn("archive", cargo)

    def test_head_plan_of_another_sha_or_run_is_refused_without_a_rebuild(self):
        head = self.head_plan(["m::a", "m::b"])
        baseline = self.baseline(["m::a"])
        for env, needle in (({"GITHUB_SHA": "c" * 40}, f"expected {'c' * 40} run 7"),
                            ({"GITHUB_RUN_ID": "8"}, f"expected {head} run 8")):
            with self.subTest(env=env):
                (self.dir / "cargo.log").unlink(missing_ok=True)
                self.sp.run(["rm", "-rf", str(self.dir / "nextest/base")], check=True)
                self.git("worktree", "prune")
                rc, out, summary, cargo = self.run_script(head, **self.main_success(baseline), **env)
                self.assertEqual(rc, 1, out)
                self.assertIn(f"ERROR head plan is {head} run 7, {needle}", out)
                self.assertNotIn("archive", cargo)

    def test_windows_only_source_removal_needs_a_row(self):
        head = self.head_plan(["m::a"], lib="#[test]\nfn a() {}\n")
        rc, out, _, _ = self.run_script(head, **self.main_success(self.baseline(["m::a"])))
        self.assertEqual(rc, 1)
        self.assertIn(f"lost without a justification row: {BIN} w | removed", out)

    def test_windows_only_test_gaining_ignore_needs_its_exact_row(self):
        head = self.head_plan(["m::a"], lib=self.LIB.replace("fn w()", "#[ignore = \"temporarily disabled\"]\nfn w()"))
        baseline = self.baseline(["m::a"])
        rc, out, _, _ = self.run_script(head, **self.main_success(baseline))
        self.assertEqual(rc, 1)
        self.assertIn(f"lost without a justification row: {BIN} w | runnable->ignored", out)
        rows = self.repo / "scripts/ci/test-removal-justifications.txt"
        rows.write_text(f"{BIN} w | runnable->ignored | Win32 lock flaky on hosted runners\n")
        self.sp.run(["rm", "-rf", str(self.dir / "nextest/base")], check=True)
        self.git("worktree", "prune")
        rc, out, _, _ = self.run_script(head, **self.main_success(baseline))
        self.assertEqual(rc, 0, out)


class AncestorBaseDiffScript(ScriptRepo):
    LIB = "#[test]\nfn still_here() {}\n"
    BROKEN = LIB + "mod missing;\n"
    REPAIR = {"src/missing.rs": "pub fn repaired() {}\n"}

    def setUp(self):
        super().setUp()
        self.a_sha = self.base_sha

    def base(self, lib, files=None, parent=None):
        self.reset(parent or self.a_sha)
        self.base_sha = self.commit(lib, "base", files)
        self.git("update-ref", "refs/remotes/origin/main", self.base_sha)
        return self.base_sha

    def commit(self, lib, message, files=None):
        for rel, text in (files or {}).items():
            path = self.repo / rel
            if text is None:
                path.unlink()
            else:
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_text(text)
        return super().commit(lib, message)

    def head(self, lib, files=None, names=("still_here",), ignored=()):
        head = self.commit(lib, "head", files)
        self.plan_ok(list(names), workers=1, out="nextest/plan", sha=head, ignored=list(ignored))
        return head

    def reset(self, sha):
        for path in ("nextest", "artifacts", "gh.log", "cargo.log"):
            self.sp.run(["rm", "-rf", str(self.dir / path)], check=True)
        self.git("worktree", "prune")
        self.git("checkout", "-q", "--detach", sha)

    def runs(self, *rows):
        """Push runs, newest first: (id, head SHA, conclusion, baseline plan or None)."""
        return self.main_runs(*((run_id, "push", "completed", conclusion, plan, False, sha)
                                for run_id, sha, conclusion, plan in rows))

    def go(self, head, **env):
        rc, out, summary, cargo = self.run_script(head, **env)
        gh = (self.dir / "gh.log").read_text() if (self.dir / "gh.log").exists() else ""
        diff = self.dir / "nextest/base/diff.json"
        return rc, out, summary, cargo, gh, json.loads(diff.read_text()) if diff.exists() else None

    def test_missing_base_artifact_checks_linux_loss_since_ancestor_without_rebuilding(self):
        ancestor = self.baseline(["still_here"], sha=self.a_sha)
        base = self.base(self.LIB + '#[cfg(target_os = "linux")]\n#[test]\nfn added_on_base() {}\n')
        self.write("base-list.json", nextest_list(["still_here", "added_on_base"]))
        head = self.head(self.LIB)
        rc, out, summary, cargo, _, diff = self.go(head, **self.runs(
            ("9", base, "success", None), ("5", self.a_sha, "success", ancestor)))
        self.assertEqual(cargo.count("nextest archive"), 0, out)
        self.assertIn(f"nextest-baseline for {self.a_sha} from run 5", summary)
        self.assertIn(f"base_sha={base} run_id=5 recompiled=no", summary)
        self.assertEqual(rc, 1, out)
        loss = f"{BIN} added_on_base | removed"
        self.assertEqual(diff["platform_losses"], {loss: ["linux"]})
        self.assertIn(f"lost without a justification row: {loss}", out)

    def test_ancestor_excludes_landed_changes_but_keeps_head_losses(self):
        old = self.LIB + "mod old { #[test] fn moved() {} }\n#[test] fn retired() {}\n#[test] fn paused() {}\n"
        a = self.commit(old, "before main changes")
        plan = self.baseline(["still_here", "old::moved", "retired", "paused", "dyn_g"], sha=a)
        kept = self.LIB + "#[test] #[ignore] fn paused() {}\n"
        base = kept + "mod new { #[test] fn moved() {} }\n"
        for loses_tests in (False, True):
            with self.subTest(loses_tests=loses_tests):
                self.base(base, parent=a)
                names = ("still_here",) if loses_tests else ("still_here", "new::moved", "dyn_g")
                head = self.head(kept if loses_tests else base + "fn unrelated() {}\n", names=names, ignored=("paused",))
                rc, out, _, cargo, _, diff = self.go(head, **self.runs(("5", a, "success", plan)))
                self.assertEqual(rc, int(loses_tests), out)
                expected = [f"{BIN} {name} | removed" for name in ("dyn_g", "new::moved")] if loses_tests else []
                self.assertEqual(diff["unjustified"], expected)
                self.assertNotIn("archive", cargo)

    def test_broken_base_compares_with_the_nearest_ancestor_baseline_and_keeps_its_verdict(self):
        a0 = self.a_sha
        a0_plan = self.baseline(["still_here"], out="a0", sha=a0)
        a1 = self.commit(self.LIB + "// a1\n", "a1")
        self.a_sha = a1
        plans = {"nearest": self.baseline(["still_here"], out="a1", sha=a1),
                 "cargo-only test lost": self.baseline(["still_here", "dyn_g"], out="a1-lost", sha=a1),
                 "cargo-only test ignored": self.baseline(["still_here", "dyn_g"], out="a1-ignored", sha=a1),
                 "artifact of another SHA": self.baseline(["still_here"], out="a1-other", sha="c" * 40)}
        for label, a1_plan in plans.items():
            with self.subTest(label):
                b = self.base(self.BROKEN + "// a1\n", parent=a1)
                head = self.head(self.BROKEN + "// a1\n", self.REPAIR,
                                 ignored=("dyn_g",) if label == "cargo-only test ignored" else ())
                rc, out, summary, cargo, gh, doc = self.go(head, **self.runs(
                    ("9", b, "failure", None), ("6", a1, "success", a1_plan), ("5", a0, "success", a0_plan)))
                self.assertIn(f"nextest base sources at {b} lack module files (src/lib.rs:3 mod missing:", summary)
                self.assertNotIn("archive", cargo)
                self.assertIn(f"--commit {a1}", gh)
                self.assertNotIn(f"--commit {a0}", gh)
                if label == "nearest":
                    self.assertEqual(rc, 0, out)
                    self.assertIn(f"ancestor {a1} (1 first-parent commits below {b})", summary)
                    self.assertEqual((doc["comparison_base_sha"], doc["baseline_sha"]), (b, a1))
                elif label == "artifact of another SHA":
                    self.assertEqual(rc, 1, out)
                    self.assertIn(f"need {a1} linux-lib", out)
                    self.assertIn("no comparable baseline was found within 30 first-parent ancestors", summary)
                else:
                    kind = "removed" if label.endswith("lost") else "runnable->ignored"
                    self.assertEqual(rc, 1, out)
                    self.assertIn(f"lost without a justification row: {BIN} dyn_g | {kind}", out)

    def test_ancestor_comparison_counts_linux_tests_the_base_has_and_the_head_loses(self):
        a_plan = self.baseline(["still_here"], out="a", sha=self.a_sha)
        linux = '#[cfg(target_os = "linux")]\n#[test]\nfn linux_only() {}\n'
        for kind, lib in (("removed", self.BROKEN), ("runnable->ignored", self.BROKEN + linux.replace("#[test]", "#[test]\n#[ignore]"))):
            with self.subTest(kind):
                b = self.base(self.BROKEN + linux)
                head = self.head(lib, self.REPAIR)
                rc, out, *_ = self.go(head, **self.runs(("5", self.a_sha, "success", a_plan)))
                self.assertEqual(rc, 1, out)
                self.assertIn(f"against the ancestor baseline at {self.a_sha} for base {b}", self.dir.joinpath("summary.md").read_text())
                self.assertIn(f"lost without a justification row: {BIN} linux_only | {kind}", out)

    def test_unreadable_sources_or_stranded_test_files_fail_before_any_build(self):
        a_plan = self.baseline(["still_here"], out="a", sha=self.a_sha)
        guard = {"src/platform/tests.rs": "#[test]\nfn windows_guard() {}\n"}
        stranded = "missing modules leave test sources unreachable: src/platform/tests.rs"
        cases = (
            ("head lacks a module file", self.BROKEN, {}, self.BROKEN + "mod other;\n", self.REPAIR, "ERROR head sources:"),
            ("base cfg_attr path", self.LIB + '#[cfg_attr(unix, path = "y.rs")]\nmod y;\n', {}, self.LIB, {},
             "ERROR base sources: "),
            ("base unknown cfg", self.LIB + '#[cfg(foo = "bar")]\n#[test]\nfn u() {}\n', {}, self.LIB, {},
             "ERROR base sources: "),
            ("head deletes the stranded test file", self.LIB + "mod platform;\n", guard, self.LIB,
             {"src/platform/tests.rs": None}, stranded),
            ("head restores the parent with cfg(any())", self.LIB + "mod platform;\n", guard,
             self.LIB + "mod platform;\n", {"src/platform.rs": "#[cfg(any())]\nmod tests;\n"}, stranded),
        )
        for label, base_lib, base_files, head_lib, head_files, needle in cases:
            with self.subTest(label):
                self.base(base_lib, base_files)
                head = self.head(head_lib, head_files)
                rc, out, summary, cargo, gh, _ = self.go(head, **self.runs(("5", self.a_sha, "success", a_plan)))
                self.assertEqual(rc, 1, out)
                self.assertIn(needle, out)
                self.assertIn("nextest base comparison stopped in sources (exit 1)", summary)
                self.assertEqual((gh, cargo), ("", ""))

    def test_missing_ancestor_artifact_fails_the_comparison(self):
        b = self.base(self.BROKEN)
        head = self.head(self.BROKEN, self.REPAIR)
        rc, out, summary, cargo, gh, _ = self.go(head, **self.runs(("5", self.a_sha, "success", None)))
        self.assertEqual(rc, 1, out)
        self.assertIn(f"--commit {self.a_sha}", gh)
        self.assertIn(f"nextest comparison at {b} failed: no comparable baseline was found within 30 "
                      "first-parent ancestors", summary)
        self.assertIn("nextest base comparison stopped in ancestor-baseline (exit 1)", summary)
        self.assertNotIn("archive", cargo)

    def test_exact_baseline_takes_priority_unless_incompatible(self):
        ancestor = self.baseline(["still_here"], out="a", sha=self.a_sha)
        base_lib = self.LIB + "#[test]\nfn b() {}\n"
        for build in (BUILD, {**BUILD, "--features": "x"}):
            with self.subTest(build=build):
                b = self.base(base_lib)
                head = self.head(base_lib + "#[test]\nfn h() {}\n", names=("still_here", "b", "h"))
                exact = self.baseline(["still_here", "b"], out="b", sha=b, build=build)
                rc, out, summary, cargo, gh, doc = self.go(head, **self.runs(
                    ("9", b, "success", exact), ("5", self.a_sha, "success", ancestor)))
                self.assertEqual(rc, 0, out)
                self.assertNotIn("archive", cargo)
                self.assertEqual(doc["comparison_base_sha"], b)
                if build == BUILD:
                    self.assertNotIn(f"--commit {self.a_sha}", gh)
                    self.assertIn(f"against CI Main's baseline at {b}: exit 0", summary)
                    self.assertEqual((doc["removed"], doc["added"]), ([], [f"{BIN} h"]))
                    self.assertNotIn("baseline_sha", doc)
                else:
                    self.assertIn("from run 9 (completed/success) is incompatible", summary)
                    self.assertEqual(doc["baseline_sha"], self.a_sha)

    def test_shallow_merge_checkout_fetches_the_first_parent_line(self):
        a_plan = self.baseline(["still_here"], out="a", sha=self.a_sha)
        cancelled = self.commit(self.LIB + "// cancelled\n", "cancelled")
        b = self.base(self.BROKEN + "// cancelled\n", parent=cancelled)
        self.git("checkout", "-q", "-b", "pr")
        pr = self.commit(self.BROKEN + "// cancelled\n", "repair", self.REPAIR)
        self.git("checkout", "-q", "-b", "merge-ref", b)
        self.git("-c", "user.name=t", "-c", "user.email=t@t", "merge", "-q", "--no-ff", "-m", "merge", "pr")
        merge = self.git("rev-parse", "HEAD")
        clone = self.dir / "clone"
        self.sp.run(["git", "clone", "-q", "--depth", "2", "--branch", "merge-ref", f"file://{self.repo}", str(clone)],
                    check=True)
        self.assertEqual(self.sp.run(["git", "-C", str(clone), "rev-list", "--count", "HEAD"], check=True,
                                     capture_output=True, text=True).stdout.strip(), "3")
        self.plan_ok(["still_here"], workers=1, out="nextest/plan", sha=merge)
        rows = self.runs(("9", b, "failure", None), ("8", cancelled, "cancelled", None), ("5", self.a_sha, "success", a_plan))
        for label, url in (("fetch", f"file://{self.repo}"), ("fetch fails", f"file://{self.dir}/absent")):
            with self.subTest(label):
                self.sp.run(["rm", "-rf", str(self.dir / "nextest/base")], check=True)
                self.sp.run(["git", "-C", str(clone), "worktree", "prune"], check=True)
                self.sp.run(["git", "-C", str(clone), "remote", "set-url", "origin", url], check=True)
                rc, out, summary, *_ = self.run_script(merge, cwd=clone, PR_HEAD_SHA=pr, **rows)
                if label == "fetch":
                    self.assertEqual(rc, 0, out)
                    self.assertIn(f"ancestor {self.a_sha} (2 first-parent commits below {b})", summary)
                else:
                    self.assertEqual(rc, 1, out)
                    self.assertIn(f"nextest ancestor lookup failed: cannot fetch the first-parent line of {b}", summary)
                    self.assertNotIn("against the ancestor baseline", summary)


class NativeScript(ScriptRepo):
    """scripts/ci/nextest-native.sh with cargo stubbed: the plan, run record and audit decide, not the exit code."""

    LIB = "mod m {\n#[test]\nfn a() {}\n#[test]\nfn health_b() {}\n#[test]\nfn health_pg_c() {}\n}\n"
    CARGO = """#!/bin/sh
echo "$*" >> "$NATIVE_CARGO_LOG"
case "$2" in
  --version) echo "cargo-nextest 0.9.149" ;;
  archive) while [ "$1" != --archive-file ]; do shift; done; echo bytes > "$2" ;;
  list) cat "$NATIVE_LIST" ;;
  run) while [ "$1" != --extract-to ]; do shift; done; mkdir -p "$2/target/nextest/ci"
       cp "$NATIVE_JUNIT" "$2/target/nextest/ci/junit.xml"; exit "${NATIVE_EXIT:-0}" ;;
esac
"""

    def setUp(self):
        super().setUp()
        (self.bin / "rustc").write_text("#!/bin/sh\nprintf 'host: %s\\n' \"$NATIVE_TARGET\"\n")
        (self.bin / "rustc").chmod(0o755)
        self.write("native-list.json", nextest_list(["m::a", "m::health_b", "m::health_pg_c"]))
        # The real exemptions name repository tests; this tree has none of them.
        classifier = self.repo / "scripts/ci/pg_test_classifier.py"
        text = classifier.read_text()
        start = text.index("EXEMPT = {")
        classifier.write_text(text[:start] + "EXEMPT = {}\n_UNUSED_EXEMPT = {" + text[start + len("EXEMPT = {"):])

    def native(self, ran, exit_code=0, phase=None, reset=True, platform="macos", runner="github-hosted",
               runner_temp=None):
        import shutil
        self.write("junit.xml", junit([(n, "", 0.1) for n in ran]))
        temp = self.dir / "runner" if runner_temp is None else runner_temp
        if reset:
            shutil.rmtree(temp, ignore_errors=True)
            temp.mkdir()
        env = {**os.environ, "PATH": f"{self.bin}{os.pathsep}{os.environ['PATH']}", "RUNNER_TEMP": str(temp),
               "GITHUB_WORKSPACE": str(self.repo), "GITHUB_STEP_SUMMARY": str(self.dir / "summary.md"),
               "NATIVE_LIST": str(self.dir / "native-list.json"), "NATIVE_JUNIT": str(self.dir / "junit.xml"),
               "NATIVE_EXIT": str(exit_code), "GITHUB_RUN_ID": "9", "NATIVE_CARGO_LOG": str(temp / "cargo.log"),
               "RUNNER_ENVIRONMENT": runner,
               "NATIVE_TARGET": "x86_64-pc-windows-msvc" if platform == "windows" else "aarch64-apple-darwin"}
        command = ["bash", "scripts/ci/nextest-native.sh", platform, f"{platform}-lib", "pg-classifier"]
        if phase is not None:
            command.append(phase)
        done = self.sp.run(command,
                           cwd=self.repo, env=env, capture_output=True, text=True)
        plan = temp / "nextest/plan/plan.json"
        tests = [t[1] for t in json.loads(plan.read_text())["workers"][0]["tests"]] if plan.exists() else None
        return done.returncode, done.stdout + done.stderr, tests

    def test_pg_classifier_scope_plans_every_non_pg_test_and_passes_only_when_all_ran(self):
        for runner in ("github-hosted", "self-hosted"):
            with self.subTest(runner=runner):
                rc, out, tests = self.native(["m::a", "m::health_b", "m::health_pg_c"], runner=runner)
                self.assertEqual((rc, tests), (0, ["m::a", "m::health_b", "m::health_pg_c"]), out)
                self.assertIn("## nextest macos-lib: PASS", (self.dir / "summary.md").read_text())

    def test_a_planned_test_missing_from_the_run_fails_despite_exit_zero(self):
        for runner in ("github-hosted", "self-hosted"):
            with self.subTest(runner=runner):
                rc, out, tests = self.native(["m::a", "m::health_b"], runner=runner)
                self.assertEqual(rc, 1, out)
                self.assertEqual(tests, ["m::a", "m::health_b", "m::health_pg_c"])

    def test_a_source_test_missing_from_the_native_list_fails_before_running(self):
        self.write("native-list.json", nextest_list(["m::a", "m::health_b"]))
        rc, out, tests = self.native(["m::a", "m::health_b"])
        self.assertEqual((rc, tests), (1, None), out)
        self.assertIn("static_only 1", out)

    def test_a_nonzero_run_exit_fails_even_with_every_test_passing(self):
        rc, out, _ = self.native(["m::a", "m::health_b", "m::health_pg_c"], exit_code=100)
        self.assertEqual(rc, 1, out)
        self.assertIn("nextest exited 100", out)

    def test_prepare_then_run_uses_the_same_plan_on_both_native_platforms(self):
        for platform in ("macos", "windows"):
            with self.subTest(platform=platform):
                rc, out, tests = self.native(["m::a", "m::health_b", "m::health_pg_c"],
                                             phase="prepare", platform=platform)
                self.assertEqual(rc, 0, out)
                self.assertEqual(tests, ["m::a", "m::health_b", "m::health_pg_c"])
                directory = self.dir / "runner/nextest"
                files = ("plan/plan.json", "plan/worker-0.toml", "results/worker-0/worker.json")
                prepared = {name: (directory / name).read_bytes() for name in files}
                self.assertFalse((directory / "results/worker-0/exit-code").exists())
                self.assertFalse((directory / "verdict.json").exists())
                rc, out, _ = self.native(tests, phase="run", reset=False, platform=platform)
                self.assertEqual(rc, 0, out)
                self.assertEqual(prepared, {name: (directory / name).read_bytes() for name in files})
                verdict = json.loads((directory / "verdict.json").read_text())
                self.assertEqual((verdict["verdict"], verdict["totals"]["executed"]), ("pass", 3))
                calls = (self.dir / "runner/cargo.log").read_text().splitlines()
                for operation in ("archive", "list", "run"):
                    self.assertEqual(sum(line.startswith(f"nextest {operation} ") for line in calls), 1)

    def test_prepare_without_run_fails_execution_audit(self):
        rc, out, _ = self.native(["m::a", "m::health_b", "m::health_pg_c"], phase="prepare")
        self.assertEqual(rc, 0, out)
        directory = self.dir / "runner/nextest"
        verdict = nci.audit(nci.load_plan(directory / "plan/plan.json"), directory / "results")
        self.assertEqual((verdict["verdict"], verdict["totals"]["executed"]), ("fail", 0))
        self.assertLessEqual({"missing-exit-code", "missing-junit"}, {p["kind"] for p in verdict["problems"]})

    def test_run_without_prepared_plan_fails_before_starting_tests(self):
        rc, out, _ = self.native(["m::a", "m::health_b", "m::health_pg_c"], phase="run")
        self.assertNotEqual(rc, 0, out)
        self.assertFalse((self.dir / "runner/cargo.log").exists())

    def test_run_rechecks_the_archive_across_the_step_boundary(self):
        tests = ["m::a", "m::health_b", "m::health_pg_c"]
        rc, out, _ = self.native(tests, phase="prepare")
        self.assertEqual(rc, 0, out)
        (self.dir / "runner/nextest/lib-tests.tar.zst").write_bytes(b"changed between steps")
        rc, out, _ = self.native(tests, phase="run", reset=False)
        self.assertNotEqual(rc, 0, out)
        self.assertIn("archive digest differs", out)
        self.assertFalse(any(line.startswith("nextest run ")
                             for line in (self.dir / "runner/cargo.log").read_text().splitlines()))

    def test_split_run_still_fails_when_a_planned_test_did_not_run(self):
        rc, out, _ = self.native(["m::a", "m::health_b", "m::health_pg_c"], phase="prepare")
        self.assertEqual(rc, 0, out)
        rc, out, _ = self.native(["m::a", "m::health_b"], phase="run", reset=False)
        self.assertNotEqual(rc, 0, out)
        verdict = json.loads((self.dir / "runner/nextest/verdict.json").read_text())
        self.assertEqual((verdict["verdict"], verdict["totals"]["planned"], verdict["totals"]["executed"]),
                         ("fail", 3, 2))


class MultiArchiveNativeScript(NativeScript):
    """The root and an upper test package archive in separate Cargo calls; the plan, the worker
    preflight, the run and the audit must cover both archives or fail."""

    UPPER = "adk-upper-x"
    CARGO = """#!/bin/sh
echo "$*" >> "$NATIVE_CARGO_LOG"
archive_of() { while [ "$1" != --archive-file ]; do shift; done; echo "$2"; }
case "$2" in
  --version) echo "cargo-nextest 0.9.149" ;;
  archive) a="$(archive_of "$@")"; basename "$a" > "$a" ;;
  list) case "$(archive_of "$@")" in *adk-upper-x*) cat "$UPPER_LIST" ;; *) cat "$NATIVE_LIST" ;; esac ;;
  run) a="$(archive_of "$@")"; while [ "$1" != --extract-to ]; do shift; done; mkdir -p "$2/target/nextest/ci"
       case "$a" in *adk-upper-x*) j="$UPPER_JUNIT" ;; *) j="$NATIVE_JUNIT" ;; esac
       cp "$j" "$2/target/nextest/ci/junit.xml"; exit "${NATIVE_EXIT:-0}" ;;
esac
"""

    def setUp(self):
        super().setUp()
        (self.repo / "Cargo.toml").write_text(
            f'[package]\nname = "agentdesk"\n[workspace]\nmembers = ["crates/{self.UPPER}"]\n')
        (self.repo / f"crates/{self.UPPER}").mkdir(parents=True)
        (self.repo / f"crates/{self.UPPER}/Cargo.toml").write_text(
            f'[package]\nname = "{self.UPPER}"\n[lib]\npath = "../../src/upper_x_lib.rs"\n')
        (self.repo / "src/upper_x_lib.rs").write_text("#[cfg(test)]\nmod moved {\n#[test]\nfn up() {}\n}\n")
        self.commit(self.LIB, "upper package")
        upper = nextest_list(["moved::up"])
        upper["rust-suites"] = {self.UPPER: {**upper["rust-suites"][BIN], "binary-id": self.UPPER}}
        self.write("upper-list.json", upper)
        self.upper_ran(["moved::up"])

    def upper_ran(self, names):
        rows = "".join(f'<testcase name="{n}" classname="{self.UPPER}" time="0.1"></testcase>' for n in names)
        self.write("upper-junit.xml",
                   f'<testsuites name="nextest-run"><testsuite name="{self.UPPER}">{rows}</testsuite></testsuites>')

    def native(self, ran, **kw):
        os.environ.update(UPPER_LIST=str(self.dir / "upper-list.json"), UPPER_JUNIT=str(self.dir / "upper-junit.xml"))
        self.addCleanup(lambda: [os.environ.pop(k, None) for k in ("UPPER_LIST", "UPPER_JUNIT")])
        return super().native(ran, **kw)

    def test_both_archives_are_planned_verified_run_and_audited(self):
        for runner in ("github-hosted", "self-hosted"):
            with self.subTest(runner=runner):
                self.check_both_archives(runner)

    def test_windows_prepare_plans_both_archives_with_spaces_in_their_paths(self):
        # Emulate the Windows default newline in the archive CLI subprocess.
        sitecustomize = self.write("windows-python/sitecustomize.py", r"""
from pathlib import Path
import sys

if sys.argv[1:2] == ["archive"]:
    write_text = Path.write_text

    def windows_write_text(path, text, encoding=None, errors=None, newline=None):
        if newline is None:
            newline = "\r\n"
        return write_text(path, text, encoding=encoding, errors=errors, newline=newline)

    Path.write_text = windows_write_text
""")
        runner_temp = self.dir / "Windows runner"
        with mock.patch.dict(os.environ, PYTHONPATH=str(sitecustomize.parent)):
            rc, out, _ = self.native([], phase="prepare", platform="windows", runner_temp=runner_temp)
        self.assertEqual(rc, 0, out)
        plan = json.loads((runner_temp / "nextest/plan/plan.json").read_text())
        self.assertEqual([archive["file"] for archive in plan["identity"]["archives"]],
                         ["lib-tests.tar.zst", f"lib-tests-{self.UPPER}.tar.zst"])

    def test_warm_prepare_hashes_each_archive_once_for_the_plan(self):
        reads = self.dir / "archive-reads.log"
        sitecustomize = self.write("count-reads/sitecustomize.py", f"""
import builtins
import sys

real_open = builtins.open

def counting_open(file, mode="r", *args, **kwargs):
    if sys.argv[1:2] in (["archive"], ["plan"]) and mode == "rb" and str(file).endswith(".tar.zst"):
        with real_open({str(reads)!r}, "a") as log:
            log.write(str(file).rsplit("/", 1)[-1] + "\\n")
    return real_open(file, mode, *args, **kwargs)

builtins.open = counting_open
""")
        with mock.patch.dict(os.environ, PYTHONPATH=str(sitecustomize.parent)):
            rc, out, _ = self.native([], phase="prepare")
        self.assertEqual(rc, 0, out)
        upper_archive = f"lib-tests-{self.UPPER}.tar.zst"
        self.assertEqual(sorted(reads.read_text().splitlines()), sorted(["lib-tests.tar.zst", upper_archive]))
        directory = (self.dir / "runner/nextest").resolve()
        plan = json.loads((directory / "plan/plan.json").read_text())
        self.assertEqual(plan["identity"]["archives"],
                         [{"file": name, "sha256": hashlib.sha256(name.encode() + b"\n").hexdigest()}
                          for name in ("lib-tests.tar.zst", upper_archive)])

    def check_both_archives(self, runner):
        self.upper_ran(["moved::up"])
        root_tests = ["m::a", "m::health_b", "m::health_pg_c"]
        upper_archive = f"lib-tests-{self.UPPER}.tar.zst"
        rc, out, _ = self.native(root_tests, phase="prepare", runner=runner)
        self.assertEqual(rc, 0, out)
        directory = (self.dir / "runner/nextest").resolve()
        plan = json.loads((directory / "plan/plan.json").read_text())
        self.assertEqual([a["file"] for a in plan["identity"]["archives"]], ["lib-tests.tar.zst", upper_archive])
        self.assertIn([self.UPPER, "moved::up"], plan["workers"][0]["tests"])
        calls = (self.dir / "runner/cargo.log").read_text().splitlines()
        self.assertEqual([c for c in calls if c.startswith("nextest archive ")], [
            f"nextest archive --lib --workspace --exclude {self.UPPER} --archive-file {directory}/lib-tests.tar.zst",
            f"nextest archive --lib -p {self.UPPER} --archive-file {directory}/{upper_archive}"])
        evidence = json.loads((directory / "archives.json").read_text())
        self.assertEqual([(row["archive"], row["exit_code"]) for row in evidence],
                         [("lib-tests.tar.zst", 0), (upper_archive, 0)])

        with self.subTest("pass"):
            rc, out, _ = self.native(root_tests, phase="run", reset=False, runner=runner)
            self.assertEqual(rc, 0, out)
            verdict = json.loads((directory / "verdict.json").read_text())
            self.assertEqual((verdict["verdict"], verdict["totals"]["executed"]), ("pass", 4))
            runs = [c for c in (self.dir / "runner/cargo.log").read_text().splitlines() if c.startswith("nextest run ")]
            self.assertEqual(len(runs), 2)
            self.assertTrue(all("--no-tests pass" in run for run in runs))

        with self.subTest("an upper test that did not run fails the audit"):
            self.upper_ran([])
            rc, out, _ = self.native(root_tests, phase="run", reset=False, runner=runner)
            self.assertNotEqual(rc, 0, out)
            verdict = json.loads((directory / "verdict.json").read_text())
            self.assertEqual((verdict["verdict"], verdict["totals"]["planned"], verdict["totals"]["executed"]),
                             ("fail", 4, 3))
            self.upper_ran(["moved::up"])

        with self.subTest("a changed upper archive stops the worker before any run"):
            (directory / upper_archive).write_bytes(b"changed between steps")
            (self.dir / "runner/cargo.log").unlink()
            rc, out, _ = self.native(root_tests, phase="run", reset=False, runner=runner)
            self.assertNotEqual(rc, 0, out)
            self.assertIn(f"archive {upper_archive} digest differs from the plan", out)
            self.assertFalse((self.dir / "runner/cargo.log").exists())

    def test_archive_records_sccache_deltas_outside_build_window_and_unavailable_reasons(self):
        from datetime import datetime
        sccache = self.bin / "sccache"
        sccache.write_text(f"#!{sys.executable}\n" + """\
import datetime, json, os, sys
from pathlib import Path
with open(os.environ["FAKE_SCCACHE_LOG"], "a", encoding="utf-8") as log:
    log.write(json.dumps({"ts": datetime.datetime.now(datetime.timezone.utc).isoformat(), "argv": sys.argv[1:]}) + "\\n")
q = Path(os.environ["FAKE_SCCACHE_QUEUE"])
items = json.loads(q.read_text(encoding="utf-8"))
item = items.pop(0)
q.write_text(json.dumps(items), encoding="utf-8")
sys.stdout.write(item["stdout"])
sys.exit(item.get("rc", 0))
""")
        sccache.chmod(0o755)

        def stats(hits, misses, requests):
            return {"rc": 0, "stdout": json.dumps({"stats": {
                "cache_hits": {"counts": {"Rust": hits}}, "cache_misses": {"counts": {"Rust": misses}},
                "compile_requests": requests}})}

        def row(active, status, reason, mode, hits=None, misses=None, hit_rate=None):
            return {"active": active, "status": status, "reason": reason, "cache_mode": mode,
                    "hits": hits, "misses": misses, "hit_rate": hit_rate}

        cases = (
            ("pr_read_only", {"RUSTC_WRAPPER": "sccache", "SCCACHE_GHA_ENABLED": "true", "SCCACHE_GHA_RW_MODE": "READ_ONLY"},
             [stats(10, 2, 12), stats(16, 4, 20), stats(16, 4, 20), stats(17, 7, 24)],
             [row(True, "measured", None, "READ_ONLY", 6, 2, 0.75), row(True, "measured", None, "READ_ONLY", 1, 3, 0.25)]),
            ("main_read_write", {"RUSTC_WRAPPER": "sccache", "SCCACHE_GHA_ENABLED": "true", "SCCACHE_GHA_RW_MODE": "READ_WRITE"},
             [stats(0, 0, 0), stats(0, 4, 4), stats(0, 4, 4), stats(0, 4, 4)],
             [row(True, "measured", None, "READ_WRITE", 0, 4, 0.0), row(True, "measured", None, "READ_WRITE", 0, 0, None)]),
            ("inactive", {"RUSTC_WRAPPER": "", "SCCACHE_GHA_ENABLED": "", "SCCACHE_GHA_RW_MODE": "READ_ONLY"},
             [], [row(False, "unavailable", "inactive", None)] * 2),
            ("query_failed", {"RUSTC_WRAPPER": "sccache", "SCCACHE_GHA_ENABLED": "true", "SCCACHE_GHA_RW_MODE": "READ_ONLY"},
             [{"rc": 1, "stdout": ""}, stats(5, 1, 6), {"rc": 0, "stdout": "not-json"}],
             [row(True, "unavailable", "query_failed", "READ_ONLY")] * 2),
            ("counter_reset", {"RUSTC_WRAPPER": "sccache", "SCCACHE_GHA_ENABLED": "true", "SCCACHE_GHA_RW_MODE": "READ_ONLY"},
             [stats(10, 2, 12), stats(2, 3, 15), stats(5, 4, 9), stats(6, 1, 10)],
             [row(True, "unavailable", "counter_reset", "READ_ONLY")] * 2),
        )
        for label, extra_env, queue, expected in cases:
            with self.subTest(case=label):
                out, log = self.dir / f"sccache-{label}", self.dir / f"sccache-{label}.log"
                qfile = self.write(f"sccache-{label}.json", queue)
                env = {**os.environ, "PATH": f"{self.bin}{os.pathsep}{os.environ['PATH']}",
                       "RUSTC_WORKSPACE_WRAPPER": "", "NATIVE_CARGO_LOG": str(self.dir / f"cargo-{label}.log"),
                       "NATIVE_LIST": str(self.dir / "native-list.json"), "UPPER_LIST": str(self.dir / "upper-list.json"),
                       "FAKE_SCCACHE_QUEUE": str(qfile), "FAKE_SCCACHE_LOG": str(log), **extra_env}
                done = self.sp.run([sys.executable, str(self.repo / "scripts/ci/nextest_ci.py"), "archive",
                                    "--output", str(out), "--workspace-remap", str(self.repo)],
                                   cwd=self.repo, env=env, capture_output=True, text=True)
                self.assertEqual(done.returncode, 0, done.stdout + done.stderr)
                rows = json.loads((out / "archives.json").read_text())
                self.assertEqual([item.get("sccache") for item in rows], expected)
                self.assertEqual(json.loads(qfile.read_text()), [])
                if label == "inactive":
                    self.assertFalse(log.exists())
                if label == "pr_read_only":
                    calls = [json.loads(line) for line in log.read_text().splitlines()]
                    for idx, item in enumerate(rows):
                        self.assertLessEqual(datetime.fromisoformat(calls[idx * 2]["ts"]),
                                             datetime.fromisoformat(item["build_started_at"]))
                        self.assertLessEqual(datetime.fromisoformat(item["build_finished_at"]),
                                             datetime.fromisoformat(calls[idx * 2 + 1]["ts"]))

    # The single-archive cases are NativeScript's; this class only adds the two-archive contract.
    for _name in [n for n in vars(NativeScript) if n.startswith("test_")]:
        locals()[_name] = None
    del _name


class UpperArchiveFeatureParity(unittest.TestCase):
    """Each upper archive enables the root archive's features on every package it shares, so its Cargo
    call reuses the root build instead of recompiling the shared crates. Read from the manifests and
    Cargo.lock alone, since script-check runners carry no crate registry."""

    @staticmethod
    def deps(manifest, sections):
        tables = [manifest.get(section, {}) for section in sections]
        tables += [target.get(section, {}) for target in manifest.get("target", {}).values() for section in sections]
        return [(name, spec if isinstance(spec, dict) else {}) for table in tables for name, spec in table.items()]

    def features(self, members, roots):
        """Declared features per package, and the packages built, when Cargo builds the root members' tests."""
        import tomllib
        enabled, pending, reached = {}, [], set()

        def enable(name, flags):
            new = set(flags) - enabled.setdefault(name, set())
            enabled[name] |= new
            if name in members and (name not in reached or new):
                reached.add(name)
                pending.append(name)

        for name in roots:
            for dep, spec in self.deps(members[name], ("dependencies", "build-dependencies", "dev-dependencies")):
                enable(dep, spec.get("features", []))
        while pending:
            manifest = members[pending.pop()]
            flags, defs = set(enabled[manifest["package"]["name"]]), manifest.get("features", {})
            for flag in list(flags):
                flags |= set(defs.get(flag, []))
            active = {item.removeprefix("dep:").split("/")[0] for item in flags if "?" not in item}
            for dep, spec in self.deps(manifest, ("dependencies", "build-dependencies")):
                if not spec.get("optional") or dep in active:
                    enable(dep, spec.get("features", []))
            for item in flags:
                dep, _, flag = item.replace("?", "").partition("/")
                if flag and dep in enabled:
                    enable(dep, [flag])
        lock = {row["name"]: [dep.split()[0] for dep in row.get("dependencies", [])]
                for row in tomllib.loads((ROOT / "Cargo.lock").read_text())["package"]}
        built = set(enabled)
        frontier = [name for name in enabled if name not in members]
        while frontier:
            for dep in lock.get(frontier.pop(), []):
                if dep not in built:
                    built.add(dep)
                    frontier.append(dep)
        return {name: enabled.get(name, set()) for name in built}

    @staticmethod
    def manifests():
        import tomllib
        workspace = tomllib.loads((ROOT / "Cargo.toml").read_text())
        manifests = [workspace] + [tomllib.loads((ROOT / path / "Cargo.toml").read_text())
                                   for path in workspace["workspace"]["members"]]
        return {manifest["package"]["name"]: manifest for manifest in manifests}

    def test_upper_archives_share_the_root_feature_set(self):
        members = self.manifests()
        _, *uppers = nci.nextest_archives.archive_groups(ROOT)
        self.assertTrue(uppers)
        upper_names = {selection[-1] for _, selection in uppers}
        root = self.features(members, members.keys() - upper_names)
        for stem, selection in uppers:
            upper = self.features(members, [selection[-1]])
            with self.subTest(archive=stem):
                differing = {name: (sorted(root[name]), sorted(upper[name])) for name in root.keys() & upper.keys()
                             if root[name] != upper[name]}
                self.assertEqual(differing, {})

    def test_workspace_member_dev_deps_match_root_test_features(self):
        import tomllib
        members = self.manifests()
        needs = {row["name"]: [dep.split()[0] for dep in row.get("dependencies", [])]
                 for row in tomllib.loads((ROOT / "Cargo.lock").read_text())["package"]}
        needs |= {name: [dep for dep, _ in self.deps(manifest, ("dependencies", "build-dependencies"))]
                  for name, manifest in members.items()}
        root = self.features(members, ["agentdesk"])
        for name in sorted(members.keys() - {"agentdesk"}):
            built = self.features(members, [name])
            reused, pending = set(), [dep for dep in built if dep in members and dep != name]
            while pending:
                package = pending.pop()
                if package not in reused:
                    reused.add(package)
                    pending += [dep for dep in needs.get(package, []) if dep in built]
            with self.subTest(member=name):
                differing = {dep: (sorted(root[dep]), sorted(built[dep])) for dep in reused & root.keys()
                             if root[dep] != built[dep]}
                self.assertEqual(differing, {})


class RustSources(unittest.TestCase):
    """The source walker: what a crate root reaches and on which platform each test compiles."""

    def setUp(self):
        tmp = tempfile.TemporaryDirectory(prefix="rust-sources-")
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.tree({"Cargo.toml": '[package]\nname = "x"\n[features]\ndefault = ["voice"]\nvoice = []\nextra = []\n'})

    def tree(self, files):
        for rel, text in files.items():
            path = self.root / rel
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(text)

    def cli(self, *argv):
        err, out = io.StringIO(), io.StringIO()
        with contextlib.redirect_stderr(err), contextlib.redirect_stdout(out):
            try:
                rc = rts.main(["--repo-root", str(self.root), *map(str, argv)])
            except Exception as exc:  # noqa: BLE001
                return "crash", f"{type(exc).__name__}: {exc}"
        return rc, err.getvalue()

    def split(self, os_name):
        inv = rts.lib_inventory(self.root)
        return rts.platform_split(inv, os_name, rts.default_features(self.root))

    def test_mod_path_and_include_name_tests_by_their_module(self):
        self.tree({
            "src/lib.rs": "mod a;\n#[path = \"elsewhere/b_impl.rs\"]\nmod b;\n",
            "src/a.rs": "#[cfg(test)]\nmod tests {\n    #[test]\n    fn one() {}\n    include!(\"a/inc.rs\");\n}\n",
            "src/a/inc.rs": "#[tokio::test]\nasync fn included() {}\n",
            "src/elsewhere/b_impl.rs": "mod pinned {\n    include!(concat!(env!(\"CARGO_MANIFEST_DIR\"), \"/fixtures/up.rs\"));\n}\n",
            "fixtures/up.rs": "#[test]\nfn upstream() {}\n",
        })
        inv = rts.lib_inventory(self.root)
        self.assertEqual(sorted(inv.tests), ["a::tests::included", "a::tests::one", "b::pinned::upstream"])
        self.assertEqual((inv.errors, inv.unreadable), ([], []))

    def test_unreached_test_file_is_an_orphan(self):
        self.tree({"src/lib.rs": "mod used;\n", "src/used.rs": "#[test]\nfn ok() {}\n",
                   "src/forgotten.rs": "#[test]\nfn never_compiled() {}\n",
                   "src/forgotten_attr.rs": "#[cfg_attr(test, test)]\nfn lost() {}\n",
                   "src/forgotten_paren.rs": "#[cfg_attr(test, doc = \"(\", test)]\nfn lost() {}\n",
                   "src/plain.rs": "fn helper() {}\n",
                   "src/main.rs": "mod bin_only;\n", "src/bin_only.rs": "#[test]\nfn bin_test() {}\n"})
        rc, err = self.cli("check")
        self.assertEqual(rc, 1)
        self.assertIn("orphan test file: src/forgotten.rs", err)
        self.assertIn("orphan test file: src/forgotten_attr.rs", err)
        self.assertIn("orphan test file: src/forgotten_paren.rs", err)
        self.assertNotIn("plain.rs", err)
        self.assertNotIn("bin_only.rs", err)

    def test_missing_module_or_include_file_fails_the_check(self):
        self.tree({"src/lib.rs": "#[cfg(windows)]\nmod gone;\nmod t {\n    include!(\"nowhere.rs\");\n}\n"})
        rc, err = self.cli("check")
        self.assertEqual(rc, 1)
        self.assertIn("mod gone: no file at src/gone.rs, src/gone/mod.rs", err)
        self.assertIn("include! names missing file", err)

    def test_non_literal_include_and_gating_cfg_attr_are_unreadable(self):
        self.tree({"src/lib.rs": "mod t {\n    include!(concat!(env!(\"OUT_DIR\"), \"/gen.rs\"));\n}\n"
                                 "#[cfg_attr(unix, path = \"u.rs\")]\nmod u;\n"
                                 "#[cfg_attr(not(test), allow(dead_code))]\nfn quiet() {}\n"
                                 "#[cfg_attr(test, derive(Default))]\nstruct Probe;\n"
                                 "#[cfg_attr(test, cfg_attr(unix, test))]\nfn nested() {}\n"
                                 "#[cfg_attr(test, doc = \"(\", test)]\nfn paren() {}\n",
                   "src/u.rs": ""})
        rc, err = self.cli("check")
        self.assertEqual(rc, 1)
        self.assertIn("include! with a non-literal path", err)
        self.assertIn("src/lib.rs:4 cfg_attr can change compilation", err)
        self.assertNotIn("src/lib.rs:6", err)
        self.assertNotIn("src/lib.rs:8", err)
        self.assertIn("src/lib.rs:10 cfg_attr can change compilation", err)
        self.assertIn("src/lib.rs:12 cfg_attr can change compilation", err)

    def test_unreadable_source_under_main_or_bin_fails_the_check(self):
        self.tree({"src/lib.rs": "#[test]\nfn ok() {}\n",
                   "src/main.rs": "include!(concat!(env!(\"OUT_DIR\"), \"/gen.rs\"));\n",
                   "src/bin/tool.rs": "#[cfg_attr(unix, path = \"t.rs\")]\nmod t;\n", "src/bin/t.rs": ""})
        rc, err = self.cli("check")
        self.assertEqual(rc, 1)
        self.assertIn("src/main.rs:1 include! with a non-literal path", err)
        self.assertIn("src/bin/tool.rs:1 cfg_attr can change compilation", err)

    def test_path_inside_an_inline_module_resolves_under_that_module(self):
        self.tree({"src/lib.rs": "#[path = \"custom\"]\nmod outer {\n    mod inner;\n}\n"
                                 "mod other {\n    #[path = \"leaf.rs\"]\n    mod leaf;\n}\n",
                   "src/custom/inner.rs": "#[test]\nfn right() {}\n", "src/outer/inner.rs": "#[test]\nfn decoy() {}\n",
                   "src/other/leaf.rs": "#[test]\nfn right() {}\n", "src/leaf.rs": "#[test]\nfn decoy() {}\n"})
        inv = rts.lib_inventory(self.root)
        self.assertEqual(sorted(inv.tests), ["other::leaf::right", "outer::inner::right"])
        self.assertEqual((inv.errors, inv.unreadable), ([], []))

    def test_mod_inside_included_text_resolves_beside_the_included_file(self):
        self.tree({"src/lib.rs": "include!(\"generated/items.rs\");\n",
                   "src/generated/items.rs": "#[path = \"leaf.rs\"]\nmod leaf;\nmod plain;\n",
                   "src/generated/leaf.rs": "#[test]\nfn right() {}\n", "src/leaf.rs": "#[test]\nfn decoy() {}\n",
                   "src/generated/plain.rs": "#[test]\nfn right() {}\n", "src/plain.rs": "#[test]\nfn decoy() {}\n"})
        inv = rts.lib_inventory(self.root)
        self.assertEqual(sorted(inv.tests), ["leaf::right", "plain::right"])
        self.assertEqual((inv.errors, inv.unreadable), ([], []))

    def test_cfg_chain_decides_the_platform(self):
        self.tree({
            "src/lib.rs": "#[cfg(windows)]\nmod win;\nmod unixy;\nmod feat;\n",
            "src/win.rs": "#[test]\nfn w() {}\n",
            "src/unixy.rs": "#![cfg(unix)]\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn u() {}\n"
                            "    #[test]\n    #[cfg(target_os = \"macos\")]\n    fn mac() {}\n}\n",
            "src/feat.rs": "#[cfg(all(test, feature = \"voice\"))]\nmod on {\n    #[test]\n    fn v() {}\n}\n"
                           "#[cfg(any(feature = \"extra\", not(test)))]\nmod off {\n    #[test]\n    fn e() {}\n}\n",
        })
        self.assertEqual(self.split("linux")[0], {"unixy::tests::u", "feat::on::v"})
        self.assertEqual(self.split("macos")[0], {"unixy::tests::u", "unixy::tests::mac", "feat::on::v"})
        self.assertEqual(self.split("windows")[0], {"win::w", "feat::on::v"})

    def test_tail_expression_cfg_does_not_leak_into_the_next_item(self):
        self.tree({"src/lib.rs": "fn pick() -> u8 {\n    #[cfg(not(unix))]\n    1\n}\n"
                                 "#[cfg(test)]\nmod tests {\n    #[test]\n    fn runs() {}\n}\n"})
        self.assertEqual(self.split("linux")[0], {"tests::runs"})

    def test_unknown_cfg_is_reported_not_guessed(self):
        self.tree({"src/lib.rs": "#[cfg(target_arch = \"x86_64\")]\n#[test]\nfn arch() {}\n"})
        compiled, excluded, unknown = self.split("linux")
        self.assertEqual((compiled, excluded, list(unknown)), (set(), set(), ["arch"]))
        rc, err = self.cli("check")
        self.assertEqual(rc, 1)
        self.assertIn("cfg unknown on linux: arch", err)

    def test_cfg_disjoint_duplicates_compile_where_either_holds(self):
        self.tree({"src/lib.rs": "#[cfg(unix)]\n#[path = \"a.rs\"]\nmod imp;\n"
                                 "#[cfg(windows)]\n#[path = \"b.rs\"]\nmod imp;\n",
                   "src/a.rs": "#[test]\nfn same() {}\n", "src/b.rs": "#[test]\nfn same() {}\n"})
        for os_name in ("linux", "windows"):
            self.assertEqual(self.split(os_name)[0], {"imp::same"})

    def test_every_workflow_compare_step_runs_as_written(self):
        """Each compare command the workflows and the native helper run must parse and write its JSON."""
        import shlex
        import shutil
        import subprocess
        import yaml
        runs = [s["run"] for name in ("ci-pr.yml", "ci-main.yml", "ci-nightly.yml")
                for job in yaml.safe_load((ROOT / ".github/workflows" / name).read_text())["jobs"].values()
                for s in job.get("steps", []) if "rust_test_sources.py compare" in s.get("run", "")]
        self.assertEqual(len(runs), 4)
        native = (ROOT / "scripts/ci/nextest-native.sh").read_text().replace('"$dir', '"$NEXTEST_DIR')
        runs += [native.replace('"$platform"', platform) for platform in ("macos", "windows")]
        self.tree({"src/lib.rs": "#[test]\nfn a() {}\n#[cfg(windows)]\n#[test]\nfn w() {}\n"
                                 "#[cfg(unix)]\n#[test]\nfn u() {}\n"})
        (self.root / "scripts/ci").mkdir(parents=True)
        shutil.copy(ROOT / "scripts/ci/rust_test_sources.py", self.root / "scripts/ci")
        bin_dir, nextest_dir = self.root / "bin", self.root / "nextest"
        for d in (bin_dir, nextest_dir, self.root / "target"):
            d.mkdir()
        for name in ("python", "python3"):
            (bin_dir / name).write_text(f'#!/bin/sh\nexec "{sys.executable}" "$@"\n')
            (bin_dir / name).chmod(0o755)
        env = {**os.environ, "PATH": f"{bin_dir}{os.pathsep}{os.environ['PATH']}", "NEXTEST_DIR": str(nextest_dir)}
        for run in runs:
            line = next(l for l in run.replace("\\\n", " ").splitlines() if "rust_test_sources.py compare" in l)
            argv = [a.replace("$NEXTEST_DIR", str(nextest_dir)) for a in shlex.split(line)]
            platform = argv[argv.index("--platform") + 1]
            names = {"a": {"ignored": False}, ("w" if platform == "windows" else "u"): {"ignored": False}}
            (self.root / argv[argv.index("--list") + 1]).write_text(json.dumps(
                {"rust-suites": {"x": {"binary-id": "x", "kind": "lib", "testcases": names}}}))
            with self.subTest(platform=platform):
                (self.root / argv[argv.index("--json-out") + 1]).unlink(missing_ok=True)
                done = subprocess.run(["bash", "-c", line], cwd=self.root, env=env, capture_output=True, text=True)
                self.assertEqual(done.returncode, 0, done.stdout + done.stderr)
                self.assertIn("--json-out", argv)
                written = json.loads((self.root / argv[argv.index("--json-out") + 1]).read_text())
                self.assertEqual(written["static_only"], [])

    def test_removed_lists_what_each_platform_stops_compiling(self):
        lib = ("#[test]\nfn a() {}\n#[cfg(windows)]\n#[test]\nfn w() {}\n#[cfg(target_os = \"macos\")]\n#[test]\nfn m() {}\n"
               "#[test]\nfn gated() {}\n")
        base = self.root / "base"
        base.mkdir()
        (base / "Cargo.toml").write_text((self.root / "Cargo.toml").read_text())
        (base / "src").mkdir()
        (base / "src/lib.rs").write_text(lib)
        self.tree({"src/lib.rs": lib.replace("#[cfg(windows)]\n#[test]\nfn w() {}\n", "")
                   .replace("#[test]\nfn gated()", "#[cfg(unix)]\n#[test]\nfn gated()") + "#[test]\nfn new() {}\n"})
        rc, err = self.cli("removed", "--base-root", base, "--json-out", self.root / "removed.json")
        self.assertEqual(rc, 0, err)
        self.assertEqual(json.loads((self.root / "removed.json").read_text())["removed"],
                         {"linux": [], "macos": [], "windows": ["gated", "w"]})
        self.assertEqual(json.loads((self.root / "removed.json").read_text())["present_tests"],
                         {"linux": ["a", "gated", "new"], "macos": ["a", "gated", "m", "new"],
                          "windows": ["a", "gated", "new", "w"]})
        (base / "src/lib.rs").write_text("#[cfg(feature = \"unknown\" || x)]\n#[test]\nfn odd() {}\n")
        self.assertEqual(self.cli("removed", "--base-root", base, "--json-out", self.root / "removed.json")[0], 1)

    def test_removed_reports_tests_each_platform_newly_ignores(self):
        lib = ("#[cfg(windows)]\n#[test]\nfn w() {}\n#[cfg(target_os = \"macos\")]\n#[test]\nfn m() {}\n"
               "#[test]\nfn all() {}\n#[test]\n#[ignore]\nfn was_ignored() {}\n")
        base = self.root / "base"
        (base / "src").mkdir(parents=True)
        (base / "Cargo.toml").write_text((self.root / "Cargo.toml").read_text())
        (base / "src/lib.rs").write_text(lib)
        self.tree({"src/lib.rs": lib.replace("fn w()", "#[ignore = \"temporarily disabled\"]\nfn w()")
                   .replace("fn m()", "#[cfg_attr(target_os = \"macos\", ignore)]\nfn m()")
                   .replace("fn all()", "#[cfg_attr(windows, ignore)]\nfn all()")
                   .replace("#[ignore]\nfn was_ignored", "fn was_ignored")})
        rc, err = self.cli("removed", "--base-root", base, "--json-out", self.root / "removed.json")
        self.assertEqual(rc, 0, err)
        self.assertEqual(json.loads((self.root / "removed.json").read_text())["runnable_to_ignored"],
                         {"linux": [], "macos": ["m"], "windows": ["all", "w"]})
        self.assertIn("was_ignored", json.loads((self.root / "removed.json").read_text())["present_tests"]["windows"])
        self.tree({"src/lib.rs": lib.replace("fn w()", "#[cfg_attr(cfg_attr(windows, x), ignore)]\nfn w()")})
        self.assertEqual(self.cli("removed", "--base-root", base, "--json-out", self.root / "removed.json")[0], 1)

    def test_compare_fails_when_source_and_list_disagree_on_ignore(self):
        self.tree({"src/lib.rs": "#[test]\n#[ignore]\nfn a() {}\n#[test]\n#[cfg_attr(unix, ignore)]\nfn b() {}\n"})
        suite = {"binary-id": "x", "kind": "lib", "testcases": {"a": {"ignored": True}, "b": {"ignored": True}}}
        self.assertEqual(self.compare({"rust-suites": {"x": suite}}), (0, ""))
        self.assertEqual(self.compare({"rust-suites": {"x": suite}}, platform="windows")[0], 1)
        self.assertEqual(json.loads((self.root / "cmp.json").read_text())["ignore_mismatch"], ["b"])

    def compare(self, doc, platform="linux"):
        listed = self.root / "list.json"
        listed.write_text(json.dumps(doc))
        return self.cli("compare", "--platform", platform, "--list", listed, "--json-out", self.root / "cmp.json")

    def test_compare_fails_when_a_compiled_source_test_is_missing_from_the_list(self):
        self.tree({"src/lib.rs": "#[test]\nfn a() {}\n#[test]\nfn b() {}\n#[cfg(windows)]\n#[test]\nfn w() {}\n"})
        suite = {"binary-id": "x", "kind": "lib", "testcases": {"a": {"ignored": False}, "gen": {"ignored": True}}}
        rc, _ = self.compare({"rust-suites": {"x": suite}})
        result = json.loads((self.root / "cmp.json").read_text())
        self.assertEqual((rc, result["static_only"], result["cargo_only"]), (1, ["b"], ["gen"]))
        suite["testcases"]["b"] = {"ignored": False}
        self.assertEqual(self.compare({"rust-suites": {"x": suite}})[0], 0)

    def test_compare_rejects_lists_without_one_lib_suite(self):
        self.tree({"src/lib.rs": "#[test]\nfn a() {}\n"})
        for doc in ({"rust-binaries": {}}, {"rust-suites": {}},
                    {"rust-suites": {"x": {"kind": "lib", "testcases": {}}}}):
            with self.subTest(doc):
                rc, err = self.compare(doc)
                self.assertEqual(rc, 1)
                self.assertIn("ERROR", err)

    def test_workspace_compare_does_not_fold_identical_names(self):
        self.tree({
            "Cargo.toml": '[package]\nname = "x"\n[workspace]\nmembers = ["crates/adk-store"]\n',
            "src/lib.rs": "#[test]\nfn same() {}\n",
            "crates/adk-store/Cargo.toml": '[package]\nname = "adk-store"\n[lib]\npath = "../../src/store/seed.rs"\n',
            "src/store/seed.rs": 'include!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../src/store/contract.rs"));\n',
            "src/store/contract.rs": "#[test]\nfn same() {}\n",
        })
        suites = {"x": {"binary-id": "x", "kind": "lib", "testcases": {"same": {"ignored": False}}}}
        self.assertEqual(self.compare({"rust-suites": suites})[0], 1)
        suites["adk-store"] = {"binary-id": "adk-store", "kind": "lib", "testcases": {}}
        self.assertEqual(self.compare({"rust-suites": suites})[0], 1)
        self.assertEqual(json.loads((self.root / "cmp.json").read_text())["static_only"], [["adk-store", "same"]])
        suites["adk-store"]["testcases"]["same"] = {"ignored": False}
        self.assertEqual(self.compare({"rust-suites": suites})[0], 0)

    def test_workspace_move_keeps_exact_source_owner_and_runnable_status(self):
        cargo = '[package]\nname = "x"\n'
        files = {"Cargo.toml": cargo, "src/lib.rs": "mod db;\n", "src/db/mod.rs": "mod repository;\n",
                 "src/db/repository.rs": "#[test]\nfn keep() {}\n#[test]\nfn disable() {}\n"}
        for rel, contents in files.items():
            self.tree({f"base/{rel}": contents})
        self.tree({
            "Cargo.toml": cargo + '[workspace]\nmembers = ["src/db"]\n',
            "src/lib.rs": "#[test]\nfn parent() {}\n",
            "src/db/Cargo.toml": '[package]\nname = "adk-store"\n[lib]\npath = "lib.rs"\n',
            "src/db/lib.rs": "mod repository;\n",
            "src/db/repository.rs": "\n#[test]\nfn keep() {}\n#[test]\n#[ignore]\nfn disable() {}\n",
        })
        out = self.root / "removed.json"
        self.assertEqual(self.cli("removed", "--base-root", self.root / "base", "--json-out", out)[0], 0)
        doc = json.loads(out.read_text())
        for platform in rts.PLATFORMS:
            self.assertEqual(doc["relocated"][platform],
                             [[["x", "db::repository::keep"], ["adk-store", "repository::keep"]]])
            self.assertEqual(doc["removed"][platform], ["db::repository::disable"])
            self.assertEqual(doc["by_binary"]["removed"][platform],
                             [["x", "db::repository::disable"], ["x", "db::repository::keep"]])

    def test_same_binary_move_counts_only_when_file_name_cfg_and_test_attributes_match(self):
        base, test = self.root / "base", "#[test]\nfn moved() {}\n"
        for rel, text in {"Cargo.toml": '[package]\nname = "x"\n', "src/lib.rs": "mod krx;\nmod upper;\n",
                          "src/krx.rs": "#[cfg(test)]\n#[cfg(unix)]\nmod t;\n", "src/krx/t.rs": test}.items():
            (base / rel).parent.mkdir(parents=True, exist_ok=True)
            (base / rel).write_text(text)
        host = '#[cfg(unix)]\n#[cfg(test)]\n#[path = "{}.rs"]\nmod krx_t;\n'
        up, via_parent = host.format("krx/t"), "#[cfg(test)]\n" + host.format("../krx/t")
        # Reordered or repeated cfgs are the same conjunction; any other difference is a loss.
        cases = {"same": ({"src/upper.rs": "#[cfg(test)]\n" + up}, "upper::krx_t::moved"),
                 "same_via_parent": ({"src/upper.rs": "mod host;\n", "src/upper/host.rs": via_parent},
                                     "upper::host::krx_t::moved"),
                 "duplicate": ({"src/upper.rs": up + "mod host;\n", "src/upper/host.rs": via_parent}, None),
                 "deleted": ({"src/krx/t.rs": ""}, None),
                 "cfg": ({"src/upper.rs": up.replace("#[cfg(unix)]\n", "")}, None),
                 "file": ({"src/upper.rs": host.format("krx/t2"), "src/krx/t.rs": "", "src/krx/t2.rs": test}, None),
                 "name": ({"src/upper.rs": up, "src/krx/t.rs": test.replace("moved", "renamed")}, None),
                 "ignore": ({"src/upper.rs": up, "src/krx/t.rs": test.replace("fn", "#[cfg_attr(windows, ignore)]\nfn")},
                            None),
                 "should_panic": ({"src/upper.rs": up, "src/krx/t.rs": test.replace("fn", "#[should_panic]\nfn")},
                                  None)}
        for case, (files, new_id) in cases.items():
            with self.subTest(case):
                self.tree({"src/lib.rs": "mod krx;\nmod upper;\n", "src/krx.rs": "", "src/upper.rs": "",
                           "src/upper/host.rs": "", "src/krx/t.rs": test, "src/krx/t2.rs": "", **files})
                self.assertEqual(self.cli("removed", "--base-root", base, "--json-out", self.root / "r.json")[0], 0)
                doc = json.loads((self.root / "r.json").read_text())
                moved = [[["x", "krx::t::moved"], ["x", new_id]]] if new_id else []
                self.assertEqual((doc["relocated"]["linux"], doc["removed"]["linux"]),
                                 (moved, [] if moved else ["krx::t::moved"]))
                self.assertEqual([[r["from"], r["to"], r["key"][:2]] for r in doc["relocation_keys"]],
                                 [pair + [["src/krx/t.rs", "moved"]] for pair in moved])

    def test_file_changing_move_counts_only_through_a_matching_relocation_row(self):
        base, test = self.root / "base", "#[test]\nfn moved() {}\n"
        for rel, text in {"Cargo.toml": '[package]\nname = "x"\n', "src/lib.rs": "#[cfg(test)]\nmod krx;\n",
                          "src/krx.rs": test}.items():
            (base / rel).parent.mkdir(parents=True, exist_ok=True)
            (base / rel).write_text(text)
        row = "x src/krx.rs krx::moved x src/host/t.rs host::t::moved\n"
        rows = self.root / "scripts/ci/rust_test_relocations.txt"
        rows.parent.mkdir(parents=True, exist_ok=True)
        cases = {"listed": (row, test), "unlisted": ("", test), "deleted": (row, ""),
                 "ignored": (row, "#[ignore]\n" + test), "wrong file": (row.replace("host/t.rs", "host/u.rs"), test)}
        for case, (listed, moved) in cases.items():
            with self.subTest(case):
                rows.write_text(listed)
                self.tree({"src/lib.rs": "#[cfg(test)]\nmod host;\n", "src/host.rs": "mod t;\n", "src/host/t.rs": moved})
                self.assertEqual(self.cli("removed", "--base-root", base, "--json-out", self.root / "r.json")[0], 0)
                doc = json.loads((self.root / "r.json").read_text())
                accepted = [[["x", "krx::moved"], ["x", "host::t::moved"]]] if case == "listed" else []
                self.assertEqual((doc["relocated"]["linux"], doc["removed"]["linux"]),
                                 (accepted, [] if accepted else ["krx::moved"]))
        # A same-file move of another base test onto that head test leaves both origins lost.
        (base / "src/lib.rs").write_text('#[cfg(test)]\nmod krx;\n#[cfg(test)]\n#[path = "host/t.rs"]\nmod old;\n')
        (base / "src/host").mkdir()
        (base / "src/host/t.rs").write_text(test)
        rows.write_text(row)
        self.assertEqual(self.cli("removed", "--base-root", base, "--json-out", self.root / "r.json")[0], 0)
        doc = json.loads((self.root / "r.json").read_text())
        self.assertEqual((doc["relocated"]["linux"], doc["removed"]["linux"]), ([], ["krx::moved", "old::moved"]))

    def test_cfg_evaluator_operators(self):
        cases = [("( unix )", "linux", True), ("( not ( unix ) )", "linux", False),
                 ("( any ( windows target_os = macos ) )", "macos", True),
                 ("( all ( test target_family = unix ) )", "windows", False),
                 ("( feature = voice )", "linux", True), ("( any ( windows target_pointer_width = 64 ) )", "linux", None),
                 ("( all ( test sanitize ) )", "linux", None), ("( not ( unix windows ) )", "linux", None),
                 ("( all ( ) )", "linux", True), ("( any ( ) )", "linux", False), ("( not ( any ( ) ) )", "linux", True)]
        for text, os_name, want in cases:
            with self.subTest(text):
                self.assertIs(rts.cfg_holds(tuple(text.split()), os_name, frozenset({"voice"})), want)


class PgClassifier(unittest.TestCase):
    """Which lib tests need PostgreSQL, judged from source by scripts/ci/pg_test_classifier.py."""

    DB = """pub fn plain() {}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::support::fixtures::open as opener;
    fn make_db() -> u8 { TestPostgresDb::new(); 0 }
    fn wrapper() { make_db(); }
    #[test]
    fn direct() { let _db = TestPostgresDb::new(); }
    #[test]
    fn indirect_two_hops() { wrapper(); }
    #[test]
    fn via_use_alias() { opener(); }
    #[test]
    fn pure() { plain(); }
    #[test]
    fn nested_helper_does_not_taint() { fn unused() { TestPostgresDb::new(); } }
}
"""

    def setUp(self):
        tmp = tempfile.TemporaryDirectory(prefix="pg-classifier-")
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.tree({
            "Cargo.toml": '[package]\nname = "x"\n',
            "src/lib.rs": "mod db;\nmod support;\n#[path = \"store_impl.rs\"]\nmod store;\n#[cfg(test)]\nmod ext_tests;\n",
            "src/db.rs": self.DB,
            "src/support.rs": "#[cfg(test)]\npub mod fixtures {\n    pub fn open() { connect_test_pool(); }\n}\n",
            "src/store_impl.rs": "#[cfg(test)]\nmod tests {\n    #[test]\n    fn uses_pool() { connect_test_pool_for(); }\n}\n",
            "src/ext_tests.rs": "#[test]\nfn ext() { let _ = PgRecoveryTestDatabase::new(); }\n#[test]\nfn ext_pure() {}\n",
        })

    def tree(self, files):
        for rel, text in files.items():
            path = self.root / rel
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(text)

    def test_seed_reach_decides_pg_membership(self):
        pg, problems = pgc.classify(self.root, exempt={})
        self.assertEqual(problems, [])
        self.assertEqual(set(pg), {"db::tests::direct", "db::tests::indirect_two_hops", "db::tests::via_use_alias",
                                   "store::tests::uses_pool", "ext_tests::ext"})
        self.assertEqual(pg["store::tests::uses_pool"], "src/store_impl.rs")

    def test_exemption_removes_a_classified_test_and_a_stale_one_is_a_problem(self):
        pg, problems = pgc.classify(self.root, exempt={"db::tests::direct": "fixture"})
        self.assertNotIn("db::tests::direct", pg)
        self.assertEqual(problems, [])
        _, problems = pgc.classify(self.root, exempt={"db::tests::pure": "not PG at all"})
        self.assertEqual(problems, ["stale exemption: db::tests::pure is no longer classified as PG"])

    def test_call_chain_past_the_depth_limit_is_a_problem_not_non_pg(self):
        hops = "".join(f"    fn h{i}() {{ h{i + 1}(); }}\n" for i in range(18))
        self.tree({"src/db.rs": "#[cfg(test)]\nmod tests {\n" + hops
                   + "    fn h18() { TestPostgresDb::new(); }\n    #[test]\n    fn deep() { h0(); }\n}\n"})
        pg, problems = pgc.classify(self.root, exempt={})
        self.assertNotIn("db::tests::deep", pg)
        self.assertEqual(len(problems), 1)
        self.assertIn("pg-reach-depth-exhausted: db::tests::deep", problems[0])

    def test_unresolved_test_module_is_a_problem(self):
        self.tree({"src/lib.rs": "mod db;\nmod support;\n#[cfg(test)]\nmod gone_tests;\n"})
        _, problems = pgc.classify(self.root, exempt={})
        self.assertEqual(len(problems), 1)
        self.assertIn("unresolved-external-test-module: src/lib.rs:3", problems[0])

    def test_inline_path_overrides_resolve_nested_pg_tests(self):
        self.tree({
            "src/lib.rs": """mod services {
    #[cfg(test)]
    #[path = "."]
    mod moved {
        #[path = "fixtures"]
        mod nested {
            #[path = "../db_cases.rs"]
            mod cases;
            mod direct;
        }
    }
}
""",
            "src/services/db_cases.rs": "#[test]\nfn pg_case() { TestPostgresDb::new(); }\n",
            "src/services/fixtures/direct.rs": (
                "#[test]\nfn pg_direct() { TestPostgresDb::new(); }\n"
                "#[test]\nfn pure() {}\n"
            ),
        })
        pg, problems = pgc.classify(self.root, exempt={})
        self.assertEqual(problems, [])
        self.assertEqual(pg, {
            "services::moved::nested::cases::pg_case": "src/services/db_cases.rs",
            "services::moved::nested::direct::pg_direct": "src/services/fixtures/direct.rs",
        })

    def test_every_supported_test_attribute_is_classified(self):
        attrs = ("test", "tokio::test", "async_std::test", "actix_rt::test")
        body = "".join(f"    #[{a}]\n    async fn pg_{i}() {{ TestPostgresDb::new(); }}\n" for i, a in enumerate(attrs))
        self.tree({"src/lib.rs": "mod db;\nmod support;\nmod attrs;\n",
                   "src/attrs.rs": "#[cfg(test)]\nmod tests {\n" + body + "}\n"})
        names = [f"attrs::tests::pg_{i}" for i in range(len(attrs))]
        listed = {"rust-suites": {"x": {"binary-id": "x", "kind": "lib", "testcases": {
            name: {"ignored": False} for name in (*names, "db::tests::pure")}}}}
        (self.root / "list.json").write_text(json.dumps(listed))
        rc, err = self.cli("classify", "--json-out", self.root / "out.json", "--list", self.root / "list.json")
        self.assertEqual(rc, 0, err)
        out = json.loads((self.root / "out.json").read_text())
        self.assertLessEqual(set(names), set(out["pg"]))
        self.assertEqual(out["non_pg"], ["db::tests::pure"])

    def test_function_gated_tests_in_production_modules_are_split_by_pg_reach(self):
        module = "services::cluster::intake_worker::o_input"
        names = [f"{module}::{name}" for name in (
            "effects_cannot_acquire_late_before_effects_authority_pg",
            "scoped_reclaim_preserves_once_marker_across_process_tokens_pg",
        )]
        pure = f"{module}::pure_pg"
        self.tree({
            "Cargo.toml": f'[package]\nname = "{BIN}"\n',
            "src/lib.rs": "mod services; mod db;\n",
            "src/services.rs": "pub mod cluster { pub mod intake_worker { pub mod o_input; } }\n",
            "src/services/cluster/intake_worker/o_input.rs": """
pub fn production() {}
#[cfg(all(test, unix))]
#[tokio::test]
async fn effects_cannot_acquire_late_before_effects_authority_pg() {
    crate::db::auto_queue::test_support::TestPostgresDb::create().await;
}
#[cfg(all(test, unix))]
#[tokio::test]
async fn scoped_reclaim_preserves_once_marker_across_process_tokens_pg() {
    crate::db::auto_queue::test_support::open().await;
}
#[cfg(test)]
#[test]
fn pure_pg() { production(); }
""",
            "src/db.rs": "pub mod auto_queue { #[cfg(test)] pub mod test_support; }\n",
            "src/db/auto_queue/test_support.rs": """
pub struct TestPostgresDb;
impl TestPostgresDb {
    pub async fn create() -> Self { connect_test_pool(); Self }
}
pub async fn open() { TestPostgresDb::create().await; }
""",
        })
        self.assertEqual(set(rts.lib_inventory(self.root).tests), {*names, pure})
        (self.root / "universe.json").write_text(json.dumps(nextest_list([*names, pure])))
        rc, err = self.cli("classify", "--json-out", self.root / "selection.json",
                           "--list", self.root / "universe.json")
        self.assertEqual(rc, 0, err)
        out = json.loads((self.root / "selection.json").read_text())
        self.assertEqual(set(out["pg"]), set(names), out)
        self.assertEqual(out["non_pg"], [pure])

    def test_recognised_test_missing_from_the_inventory_fails_the_cli(self):
        bin_tests = "#[cfg(test)]\nmod tests {\n    #[test]\n    fn bin_only() {}\n}\n"
        self.tree({"src/main.rs": "mod cli;\n", "src/cli.rs": bin_tests})
        self.assertEqual(self.cli("classify", "--json-out", self.root / "out.json"), (0, ""))
        self.tree({"src/lib.rs": "mod db;\nmod support;\nmod attrs;\n",
                   "src/attrs.rs": "#[cfg(test)]\nmod tests {\n    #[async_std::test]\n    async fn pg() {}\n}\n"})
        with mock.patch.object(pgc.rust_test_sources, "TEST_ATTRS", {("test",), ("tokio", "test")}):
            rc, err = self.cli("classify", "--json-out", self.root / "out.json")
        self.assertEqual(rc, 1)
        self.assertIn("test-not-in-inventory: attrs::tests::pg", err)
        self.assertNotIn("bin_only", err)

    def test_unlinked_file_does_not_lend_a_helper_to_the_call_graph(self):
        self.tree({"src/lib.rs": "mod db;\nmod support;\n#[path = \"other.rs\"]\nmod unused;\n",
                   "src/other.rs": "#[cfg(test)]\nmod tests {\n    fn real_db() { TestPostgresDb::new(); }\n"
                                   "    fn helper() { real_db(); }\n    #[test]\n    fn t() { helper(); }\n}\n",
                   "src/unused.rs": "#[cfg(test)]\n#[path = \"zombie.rs\"]\nmod tests;\n",
                   "src/zombie.rs": "fn helper() {}\n"})
        pg, problems = pgc.classify(self.root, exempt={})
        self.assertEqual(problems, [])
        self.assertEqual(pg.get("unused::tests::t"), "src/other.rs")

    def test_a_file_reached_as_two_modules_is_classified_under_both(self):
        self.tree({"src/lib.rs": "mod db;\nmod support;\n#[path = \"shared.rs\"]\nmod a;\n#[path = \"shared.rs\"]\nmod b;\n",
                   "src/shared.rs": "#[cfg(test)]\nmod tests {\n    #[test]\n    fn pg() { TestPostgresDb::new(); }\n}\n"})
        pg, problems = pgc.classify(self.root, exempt={})
        self.assertEqual(problems, [])
        self.assertEqual((pg.get("a::tests::pg"), pg.get("b::tests::pg")), ("src/shared.rs", "src/shared.rs"))

    def test_child_of_a_path_loaded_file_keeps_its_real_module_name(self):
        self.tree({"src/lib.rs": "mod db;\nmod support;\n#[path = \"w/outer.rs\"]\nmod outer;\n",
                   "src/w/outer.rs": "mod inner;\n",
                   "src/w/inner.rs": "#[cfg(test)]\nmod tests {\n    #[test]\n    fn pg() { TestPostgresDb::new(); }\n}\n"})
        pg, problems = pgc.classify(self.root, exempt={})
        self.assertEqual(problems, [])
        self.assertEqual(pg.get("outer::inner::tests::pg"), "src/w/inner.rs")

    def test_path_loaded_file_inline_path_uses_its_owned_directory(self):
        self.tree({
            "src/lib.rs": '#[cfg(test)]\n#[path = "w/carried_tests.rs"]\nmod tests;\n',
            "src/w/carried_tests.rs": 'mod cases {\n    #[path = "ledger.rs"]\n    mod ledger;\n}\n',
            "src/w/cases/ledger.rs": '#[test]\nfn pg() { TestPostgresDb::new(); }\n',
        })
        inventory = pgc.rust_test_sources.lib_inventory(self.root)
        self.assertEqual(inventory.errors, [])
        pg, problems = pgc.classify(self.root, exempt={})
        self.assertEqual(problems, [])
        self.assertEqual(pg, {"tests::cases::ledger::pg": "src/w/cases/ledger.rs"})

    def test_plain_children_of_path_loaded_test_files_use_owned_directory(self):
        self.tree({
            "src/lib.rs": '#[cfg(test)]\n#[path = "w/carried_tests.rs"]\nmod tests;\n',
            "src/w/carried_tests.rs": 'mod child;\n',
            "src/w/child.rs": '#[test]\nfn pg() { TestPostgresDb::new(); }\n',
        })
        pg, problems = pgc.classify(self.root, exempt={})
        self.assertEqual(problems, [])
        self.assertEqual(pg, {"tests::child::pg": "src/w/child.rs"})

    def test_inline_paths_keep_lib_plain_and_mod_rs_directories(self):
        inline = '#[cfg(test)]\nmod cases {\n    #[path = "leaf.rs"]\n    mod leaf;\n}\n'
        leaf = '#[test]\nfn pg() { TestPostgresDb::new(); }\n'
        self.tree({
            "src/lib.rs": 'mod plain;\nmod folder;\n' + inline,
            "src/cases/leaf.rs": leaf,
            "src/plain.rs": inline,
            "src/plain/cases/leaf.rs": leaf,
            "src/folder/mod.rs": inline,
            "src/folder/cases/leaf.rs": leaf,
        })
        pg, problems = pgc.classify(self.root, exempt={})
        self.assertEqual(problems, [])
        self.assertEqual(pg, {
            "cases::leaf::pg": "src/cases/leaf.rs",
            "plain::cases::leaf::pg": "src/plain/cases/leaf.rs",
            "folder::cases::leaf::pg": "src/folder/cases/leaf.rs",
        })

    def test_a_fixture_two_globs_up_makes_the_grandchild_test_pg(self):
        self.tree({"src/lib.rs": "mod db;\nmod support;\nmod q;\n",
                   "src/q.rs": "#[cfg(test)]\nmod tests;\n",
                   "src/q/tests.rs": "struct Fixture;\nimpl Fixture {\n    fn new() -> Self { TestPostgresDb::new(); Fixture }\n}\n"
                                     "mod auto;\n",
                   "src/q/tests/auto.rs": "use super::*;\nmod mend;\n",
                   "src/q/tests/auto/mend.rs": "use super::*;\n#[test]\nfn grandchild() { let _f = Fixture::new(); }\n"
                                               "#[test]\nfn pure() {}\n"})
        pg, problems = pgc.classify(self.root, exempt={})
        self.assertEqual(problems, [])
        self.assertIn("q::tests::auto::mend::grandchild", pg)
        self.assertNotIn("q::tests::auto::mend::pure", pg)

    def rt_tree(self, reexport, dep="rt", cluster="services"):
        """A root crate whose `services` re-exports sibling crate `rt`; the cluster module lives under `rt::{cluster}`."""
        self.tree({"Cargo.toml": '[package]\nname = "x"\n[workspace]\nmembers = ["crates/rt"]\n'
                                 f'[dependencies]\n{dep} = {{ package = "rt", path = "crates/rt" }}\n',
                   "src/lib.rs": "mod db;\nmod support;\nmod services;\n#[cfg(test)]\nmod krx_tests;\n",
                   "src/services.rs": reexport,
                   "src/krx_tests.rs": "use crate::services::cluster::snapshot::tests::Fixture;\n"
                                       "#[test]\nfn reaches_fixture() { let _f = Fixture::new(); }\n#[test]\nfn pure() {}\n",
                   "crates/rt/Cargo.toml": '[package]\nname = "rt"\n[lib]\npath = "src/lib.rs"\n',
                   "crates/rt/src/lib.rs": "pub mod services;\npub mod implementation;\n",
                   "crates/rt/src/services.rs": "pub mod cluster;\n" if cluster == "services" else "",
                   "crates/rt/src/implementation.rs": "pub mod cluster;\n" if cluster == "implementation" else "",
                   f"crates/rt/src/{cluster}/cluster.rs": "pub mod snapshot;\n",
                   f"crates/rt/src/{cluster}/cluster/snapshot.rs":
                       'pub fn seal() {}\n#[cfg(any(test, feature = "test-support"))]\n#[path = "snapshot_tests.rs"]\npub mod tests;\n',
                   f"crates/rt/src/{cluster}/cluster/snapshot_tests.rs":
                       "use crate::db::TestPostgresDb;\npub struct Fixture { pub db: TestPostgresDb }\n"
                       "impl Fixture {\n    pub fn new() -> Self { Fixture { db: TestPostgresDb::create() } }\n}\n"
                       "pub enum Mode { Fast }\nfixture_fn!(open_fixture);\n"})

    def run_cli(self, unloaded=False):
        """(exit code, stderr) of `classify` with the real exemptions cleared; `unloaded` drops every dependency."""
        discover, err = pgc.discover_pg_inventory, io.StringIO()
        forced = lambda *args, **kwargs: discover(*args, **{**kwargs, "dependencies": {}})  # noqa: E731
        with mock.patch.object(pgc, "discover_pg_inventory", forced if unloaded else discover), \
                mock.patch.object(pgc, "EXEMPT", {}), contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(err):
            rc = pgc.main(["--repo-root", str(self.root), "classify", "--json-out", str(self.root / "out.json")])
        return rc, err.getvalue()

    def crate_reexport_case(self, reexport, dep="rt", cluster="services", rt_services=None):
        """#8528: root `services::cluster` reaches a sibling crate, whose test-support Fixture needs PG."""
        self.rt_tree(reexport, dep, cluster)
        if rt_services is not None:
            self.tree({"crates/rt/src/services.rs": rt_services})
        pg, problems = pgc.classify(self.root, exempt={})
        self.assertEqual(problems, [])
        self.assertIn("krx_tests::reaches_fixture", pg)
        self.assertNotIn("krx_tests::pure", pg)
        # Without the crate's items the reach is unknown: a problem that fails the check, not a silent non-PG.
        pg, problems = pgc.classify(self.root, exempt={}, dependencies={})
        self.assertNotIn("krx_tests::reaches_fixture", pg)
        self.assertNotIn("krx_tests::pure", pg)
        self.assertTrue(any(p.startswith(f"unloaded-workspace-crate: krx_tests::reaches_fixture: {dep}::services")
                            for p in problems), problems)
        rc, err = self.run_cli(unloaded=True)
        self.assertEqual(rc, 1)
        self.assertIn(f"ERROR x: unloaded-workspace-crate: krx_tests::reaches_fixture: {dep}::services", err)
        self.assertEqual(self.run_cli(), (0, ""))

    def test_a_fixture_re_exported_from_a_workspace_crate_makes_the_test_pg(self):
        self.crate_reexport_case("pub use rt::services::cluster;\n")

    def test_a_fixture_glob_re_exported_from_a_workspace_crate_makes_the_test_pg(self):
        self.crate_reexport_case("pub use rt::services::*;\n")

    def test_a_fixture_in_a_renamed_workspace_dependency_makes_the_test_pg(self):
        self.crate_reexport_case("pub use runtime_alias::services::cluster;\n", dep="runtime_alias")

    def test_a_fixture_through_a_glob_then_a_named_re_export_makes_the_test_pg(self):
        self.crate_reexport_case("pub use rt::services::*;\n", cluster="implementation",
                                 rt_services="pub use crate::implementation::cluster;\n")

    def test_a_fixture_through_a_named_then_a_glob_re_export_makes_the_test_pg(self):
        self.crate_reexport_case("pub use rt::services::cluster;\n", cluster="implementation",
                                 rt_services="pub use crate::implementation::*;\n")

    def test_an_unresolved_test_support_item_of_a_loaded_dependency_is_a_problem(self):
        self.rt_tree("pub use rt::services::cluster;\n")
        self.tree({"src/krx_tests.rs": "use crate::services::cluster::snapshot::{self, tests};\n"
                                       "#[test]\nfn opens_macro_fixture() { tests::open_fixture(); }\n"
                                       "#[test]\nfn production_and_enum() { snapshot::seal(); let _ = tests::Mode::Fast; }\n"
                                       "#[test]\nfn pure() {}\n"})
        pg, problems = pgc.classify(self.root, exempt={})
        self.assertEqual(problems, ["unresolved-test-support-item: krx_tests::opens_macro_fixture: "
                                    "rt::services::cluster::snapshot::tests::open_fixture: names a "
                                    "test-support item the classifier cannot resolve"])
        self.assertFalse({"krx_tests::production_and_enum", "krx_tests::pure"} & set(pg))
        rc, err = self.run_cli()
        self.assertEqual(rc, 1)
        self.assertIn("unresolved-test-support-item: krx_tests::opens_macro_fixture", err)
        self.tree({"src/krx_tests.rs": "use crate::services::cluster::snapshot::{self, tests};\n"
                                       "#[test]\nfn production_and_enum() { snapshot::seal(); let _ = tests::Mode::Fast; }\n"
                                       "#[test]\nfn pure() {}\n"})
        pg, problems = pgc.classify(self.root, exempt={})
        self.assertEqual((problems, set(pg) & {"krx_tests::production_and_enum", "krx_tests::pure"}), ([], set()))
        self.assertEqual(self.run_cli(), (0, ""))

    def test_one_cargo_key_naming_two_workspace_packages_fails_closed(self):
        self.rt_tree("pub use rt::services::cluster;\n")
        self.tree({"Cargo.toml": '[package]\nname = "x"\n[workspace]\nmembers = ["crates/rt", "crates/other"]\n'
                                 '[dependencies]\nrt = { path = "crates/rt" }\nshared = { package = "rt", path = "crates/rt" }\n',
                   "crates/rt/Cargo.toml": '[package]\nname = "rt"\n[lib]\npath = "src/lib.rs"\n'
                                           '[dependencies]\nshared = { package = "other", path = "../other" }\n',
                   "crates/other/Cargo.toml": '[package]\nname = "other"\n[lib]\npath = "src/lib.rs"\n',
                   "crates/other/src/lib.rs": ""})
        rc, err = self.run_cli()
        self.assertEqual(rc, 1)
        self.assertIn("dependency key shared names both", err)

    def test_a_use_of_a_child_module_is_relative_to_its_module(self):
        self.tree({"src/lib.rs": "mod db;\nmod support;\nmod h;\n",
                   "src/h.rs": "#[cfg(test)]\nmod tests {\n    mod service {\n        pub(super) struct Service;\n"
                               "        impl Service {\n            pub(super) fn start() -> Self { TestPostgresDb::new(); Service }\n"
                               "        }\n    }\n    use service::Service;\n    #[test]\n    fn via_child() { Service::start(); }\n}\n"})
        pg, problems = pgc.classify(self.root, exempt={})
        self.assertEqual(problems, [])
        self.assertIn("h::tests::via_child", pg)

    def test_a_fixture_named_in_a_nested_use_group_makes_the_test_pg(self):
        self.tree({"src/lib.rs": "mod db;\nmod support;\nmod out;\nmod relay;\n",
                   "src/out.rs": "pub fn seal() {}\n#[cfg(test)]\npub mod tests {\n"
                                 "    pub fn fixture() { TestPostgresDb::create(); }\n    pub fn revoke() {}\n}\n",
                   "src/relay.rs": "#[cfg(test)]\nmod tests {\n    #[test]\n    fn nested() {\n"
                                   "        use crate::out::{\n            self,\n            tests::{fixture, revoke},\n        };\n"
                                   "        fixture();\n        revoke();\n        out::seal();\n    }\n"
                                   "    #[test]\n    fn renamed() {\n        use crate::out::{tests::{fixture as open}};\n"
                                   "        open();\n    }\n"
                                   "    #[test]\n    fn module_self() {\n        use crate::out::{tests::{self as fx}};\n"
                                   "        fx::fixture();\n    }\n"
                                   "    #[test]\n    fn sibling_only() {\n        use crate::out::{self, tests::{revoke}};\n"
                                   "        revoke();\n        out::seal();\n    }\n}\n"})
        pg, problems = pgc.classify(self.root, exempt={})
        self.assertEqual(problems, [])
        self.assertLessEqual({"relay::tests::nested", "relay::tests::renamed", "relay::tests::module_self"}, set(pg))
        self.assertNotIn("relay::tests::sibling_only", pg)

    def scoped_import_tree(self, cases):
        self.tree({
            "src/lib.rs": """mod owner {
    pub mod plan { pub fn seal() {} }
    pub mod snapshot {
        #[cfg(test)]
        pub mod tests {
            pub struct Fixture;
            impl Fixture { pub fn new() -> Self { connect_test_pool(); Self } }
            fn connect_test_pool() {}
            pub fn plain() {}
            pub fn open_fixture() { connect_test_pool(); }
            macro_rules! fixture {
                ($name:ident, $open:ident) => {
                    pub struct $name;
                    impl $name { pub fn new() -> Self { connect_test_pool(); Self } }
                    pub fn $open() { connect_test_pool(); }
                };
            }
            fixture!(OpaqueFixture, open_opaque);
        }
    }
}
#[cfg(test)]
mod caller;
""",
            "src/caller.rs": "use crate::owner as record;\n" + cases,
        })

    def test_body_import_resolves_a_module_scope_alias(self):
        self.scoped_import_tree("""
#[test]
fn opens_fixture() {
    use record::{plan, snapshot as view};
    let _fixture = view::tests::Fixture::new();
    plan::seal();
}
#[test]
fn pure_pg() {
    use record::snapshot as view;
    view::tests::plain();
}
""")
        pg, problems = pgc.classify(self.root, exempt={})
        self.assertEqual(problems, [])
        self.assertEqual(pg, {"caller::opens_fixture": "src/caller.rs"})

    def test_a_sibling_fixture_module_behind_a_glob_is_pg_or_a_problem(self):
        source = """#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn imported() { use fence_tests::{create_pool, entry}; create_pool(); entry(); }
    #[test]
    fn direct() { fence_tests::create_pool(); }
    #[test]
    fn plain() { use fence_tests::entry; entry(); }
}
#[cfg(test)]
mod glob_tests {
    use super::*;
    use fence_tests::*;
    #[test]
    fn chained() { create_pool(); }
}
#[cfg(test)]
mod body_glob_tests {
    #[test]
    fn local() { use super::*; fence_tests::create_pool(); }
}
#[cfg(test)]
mod fence_tests {
    pub fn create_pool() { TestPostgresDb::create(); }
    pub fn entry() {}
}
"""
        self.tree({"src/lib.rs": "mod owner;\n", "src/owner.rs": source})
        pg, problems = pgc.classify(self.root, exempt={})
        self.assertEqual(problems, [])
        self.assertEqual(set(pg), {"owner::tests::imported", "owner::tests::direct",
                                   "owner::glob_tests::chained", "owner::body_glob_tests::local"})
        self.tree({"src/owner.rs": source.replace("    use super::*;\n", "", 1)})
        _, problems = pgc.classify(self.root, exempt={})
        self.assertTrue(any(problem.startswith("unresolved-test-support-item: owner::tests::")
                            for problem in problems), problems)

    def test_unresolved_receiver_from_a_body_import_blocks_native_selection(self):
        self.scoped_import_tree("""
#[test]
fn opens_opaque_fixture() {
    use record::{plan, snapshot as view};
    let _fixture = view::tests::OpaqueFixture::new();
    plan::seal();
}
#[test]
fn takes_opaque_function_value() {
    use record::snapshot::tests::open_opaque as hidden;
    let _callback = hidden;
}
#[test]
fn takes_resolved_function_value() {
    use record::snapshot::tests::open_fixture as open;
    let _callback = open;
}
""")
        listed = {"rust-suites": {"x": {"binary-id": "x", "kind": "lib", "testcases": {
            "caller::opens_opaque_fixture": {"ignored": False},
            "caller::takes_opaque_function_value": {"ignored": False},
            "caller::takes_resolved_function_value": {"ignored": False},
        }}}}
        (self.root / "list.json").write_text(json.dumps(listed))
        rc, err = self.cli("classify", "--list", self.root / "list.json", "--json-out", self.root / "out.json")
        self.assertEqual(rc, 1, err)
        result = json.loads((self.root / "out.json").read_text())
        self.assertEqual(result["pg"], {"caller::takes_resolved_function_value": "src/caller.rs"})
        self.assertEqual(len(result["problems"]), 2, result["problems"])
        problems = "\n".join(result["problems"])
        self.assertIn("unresolved-test-support-item: caller::opens_opaque_fixture: "
                      "owner::snapshot::tests::OpaqueFixture", problems)
        self.assertIn("unresolved-test-support-item: caller::takes_opaque_function_value: "
                      "owner::snapshot::tests::open_opaque", problems)
        self.assertFalse({"non_pg", "non_pg_ids"} & result.keys())

    def test_impl_helpers_follow_pg_references_and_preserve_local_item_boundaries(self):
        self.tree({"src/lib.rs": "#[cfg(test)]\nmod fixtures;\n",
                   "src/fixtures.rs": """fn open() { TestPostgresDb::new(); }
struct Rig;
impl Rig { fn new() -> Self { open(); Rig } }
struct Relaunched;
impl Relaunched { fn new() -> Self { Rig::new(); Relaunched } }
impl Relaunched { fn name() -> &'static str { "fixture" } }
fn plain() {}
struct Aliased;
impl Aliased {
    fn new() { use self::open as call; call(); }
    fn other() { use self::plain as call; call(); }
}
struct Pure;
impl Pure {
    fn new() -> Self {
        fn unused() { open(); }
        impl Nested { fn unused() { TestPostgresDb::new(); } }
        Pure
    }
}
#[test]
fn via_impl() { Relaunched::new(); }
#[test]
fn via_method_import() { Aliased::new(); }
#[test]
fn pure() { Pure::new(); }
"""})
        pg, problems = pgc.classify(self.root, exempt={})
        self.assertEqual(problems, [])
        self.assertEqual(set(pg), {"fixtures::via_impl", "fixtures::via_method_import"})

    def test_a_call_through_a_reexport_reaches_the_pg_helper(self):
        self.tree({"src/lib.rs": "mod db;\nmod support;\nmod r;\n",
                   "src/r.rs": "mod inner;\n#[cfg(test)]\npub(crate) use inner::exact_tests::shared_pg;\n"
                               "#[cfg(test)]\nmod tests {\n    #[test]\n    fn via_reexport() { crate::r::shared_pg(); }\n}\n",
                   "src/r/inner.rs": "#[cfg(test)]\npub(crate) mod exact_tests {\n"
                                     "    pub(crate) fn shared_pg() { TestPostgresDb::new(); }\n}\n"})
        pg, problems = pgc.classify(self.root, exempt={})
        self.assertEqual(problems, [])
        self.assertIn("r::tests::via_reexport", pg)

    def test_a_glob_import_of_a_reexport_reaches_the_pg_helper(self):
        self.tree({"src/lib.rs": "mod db;\nmod support;\nmod g;\n",
                   "src/g.rs": "mod inner;\n#[cfg(test)]\npub(crate) use inner::helpers::shared_pg;\n"
                               "#[cfg(test)]\nmod tests {\n    use super::*;\n    #[test]\n    fn via_glob_reexport() { shared_pg(); }\n"
                               "    #[test]\n    fn pure() {}\n}\n",
                   "src/g/inner.rs": "#[cfg(test)]\npub(crate) mod helpers {\n"
                                     "    pub(crate) fn shared_pg() { TestPostgresDb::new(); }\n}\n"})
        pg, problems = pgc.classify(self.root, exempt={})
        self.assertEqual(problems, [])
        self.assertIn("g::tests::via_glob_reexport", pg)
        self.assertNotIn("g::tests::pure", pg)

    SELF_EXEC = """#[cfg(test)]
mod tests {
    use std::process::Command;
    fn run(test: &str) { Command::new(std::env::current_exe().unwrap()).args(["--exact", test]).output().unwrap(); }
    #[test]
    fn parent() {
        for test in ["s::tests::child_a_pg", "s::tests::child_b_pg"] {
            let out = Command::new(std::env::current_exe().unwrap()).args(["--exact", test]).output().unwrap();
            assert!(out.status.success());
        }
    }
    #[test]
    fn pure_parent() { run("s::tests::child_pure"); }
    #[test]
    fn cycle_a() { run("t::tests::cycle_b"); }
    #[test]
    fn cycle_b() { run("t::tests::cycle_a"); run("s::tests::child_a_pg"); }
    #[test]
    fn reruns_itself() {
        let name = std::thread::current().name().unwrap().to_owned();
        Command::new(std::env::current_exe().unwrap()).args(["--exact", &name]).output().unwrap();
    }
}
"""

    def test_a_parent_that_reruns_pg_tests_with_exact_is_pg(self):
        self.tree({"src/lib.rs": "mod db;\nmod support;\nmod s;\nmod t;\n",
                   "src/s.rs": "#[cfg(test)]\nmod tests {\n    #[test]\n    fn child_a_pg() { TestPostgresDb::new(); }\n"
                               "    #[test]\n    fn child_b_pg() { TestPostgresDb::new(); }\n    #[test]\n    fn child_pure() {}\n}\n",
                   "src/t.rs": self.SELF_EXEC})
        names = ["t::tests::parent", "t::tests::pure_parent", "t::tests::cycle_a", "t::tests::cycle_b",
                 "t::tests::reruns_itself", "s::tests::child_pure"]
        listed = {"rust-suites": {"x": {"binary-id": "x", "kind": "lib", "testcases": {
            name: {"ignored": False} for name in names}}}}
        (self.root / "list.json").write_text(json.dumps(listed))
        rc, err = self.cli("classify", "--json-out", self.root / "out.json", "--list", self.root / "list.json")
        self.assertEqual(rc, 0, err)
        out = json.loads((self.root / "out.json").read_text())
        self.assertLessEqual({"t::tests::parent", "t::tests::cycle_a", "t::tests::cycle_b"}, set(out["pg"]))
        self.assertEqual(out["non_pg"], ["s::tests::child_pure", "t::tests::pure_parent", "t::tests::reruns_itself"])

    def test_self_exec_propagation_visits_each_pg_id_and_reverse_edge_once(self):
        runs = {"link_1": ["link_2"], "link_2": ["link_3"], "link_3": ["link_4"],
                "ring_a": ["ring_b"], "ring_b": ["ring_a", "link_1"],
                "loop_a": ["loop_b"], "loop_b": ["loop_a", "plain"]}
        calls = {name: " ".join(f'run("w::tests::{child}");' for child in children) for name, children in runs.items()}
        body = "".join(f"    #[test]\n    fn {name}() {{ {call} }}\n" for name, call in calls.items())
        self.tree({"src/lib.rs": "mod db;\nmod support;\nmod w;\n",
                   "src/w.rs": "#[cfg(test)]\nmod tests {\n    use std::process::Command;\n"
                               "    fn run(test: &str) { Command::new(std::env::current_exe().unwrap())"
                               ".args([\"--exact\", test]).output().unwrap(); }\n" + body
                               + "    #[test]\n    fn link_4() { TestPostgresDb::new(); }\n"
                               "    #[test]\n    fn plain() {}\n}\n"})
        findings = []
        pg = set(pgc.discover_pg_inventory(self.root, findings).tests)
        expected = {f"w::tests::{name}" for name in ("link_1", "link_2", "link_3", "link_4", "ring_a", "ring_b")}
        self.assertEqual({name for name in pg if name.startswith("w::")}, expected)
        counter = next(f.detail for f in findings if f.kind == "operation-counter")
        work = dict(re.findall(r"(self_exec_\w+)=(\d+)", counter))
        self.assertLessEqual(int(work.get("self_exec_visits", 10**9)), len(expected))
        self.assertLessEqual(int(work.get("self_exec_edges", 10**9)), sum(map(len, runs.values())))

    def test_a_self_exec_naming_no_resolvable_test_is_a_problem(self):
        text = ("#[cfg(test)]\nmod tests {\n    #[test]\n    fn opaque() {\n        let name = pick();\n"
                "        std::process::Command::new(std::env::current_exe().unwrap()).args([\"--exact\", &name]).output().unwrap();\n"
                "    }\n}\n")
        self.tree({"src/lib.rs": "mod db;\nmod support;\nmod u;\n", "src/u.rs": text})
        pg, problems = pgc.classify(self.root, exempt={})
        self.assertNotIn("u::tests::opaque", pg)
        self.assertEqual(len(problems), 1)
        self.assertIn("unresolved-self-exec: src/u.rs:4: u::tests::opaque", problems[0])

    def impl_self_exec_cases(self):
        run = ('fn run(test: &str) { std::process::Command::new(std::env::current_exe().unwrap())'
               '.args(["--exact", test]).output().unwrap(); }')
        label = 'fn label() -> &\'static str { "pure_child" }'
        calls = {
            "opaque": ("Runner::run(&pick());", False, 1),
            "known_pg": ('Runner::run("fixtures::pg_child");', True, 0),
            "known_and_opaque": ('Runner::run("fixtures::pure_child"); Runner::run(&pick());', False, 1),
            "value_receiver": ("let runner = Runner; runner.run(&pick());", False, 1),
        }
        for variant in ("absent", "before", "after", "same", "forwarded", "ufcs"):
            methods = f"impl Runner {{ {run} }}"
            if variant == "before":
                methods = f"impl Runner {{ {label} }}\n" + methods
            elif variant == "after":
                methods += f"\nimpl Runner {{ {label} }}"
            elif variant == "same":
                methods = f"impl Runner {{ {label} {run} }}"
            elif variant == "forwarded":
                methods = (f"impl Runner {{ {label} fn run(test: &str) {{ Self::dispatch(test); }} }}\n"
                           f"impl Runner {{ {run.replace('fn run(', 'fn dispatch(')} }}")
            elif variant == "ufcs":
                methods = f"trait Invoke {{ fn run(test: &str); }}\nimpl Invoke for Runner {{ {run} }}\nimpl Runner {{ {label} }}"
            cases = dict(calls)
            if variant != "absent":
                cases.update({"unrelated_label_call": ("Runner::label(); Runner::run(&pick());", False, 1),
                              "connected_label": ("Runner::run(Runner::label());", False, 0)})
            for case, (call, parent_pg, problems) in cases.items():
                if variant in ("forwarded", "ufcs") and case == "value_receiver":
                    continue
                if variant == "ufcs":
                    call = call.replace("Runner::run", "<Runner as Invoke>::run")
                fixture_methods = methods.replace("fn run(test:", "fn run(&self, test:") if case == "value_receiver" else methods
                self.tree({"src/lib.rs": "#[cfg(test)]\nmod fixtures;\n",
                           "src/fixtures.rs": "struct Runner;\n" + fixture_methods + "\n"
                           'fn pick() -> String { ["fixtures::pg_", "child"].concat() }\n'
                           "#[test]\nfn opaque() { " + call + " }\n"
                           "#[test]\nfn pg_child() { TestPostgresDb::new(); }\n"
                           "#[test]\nfn pure_child() {}\n"})
                yield f"{variant}/{case}", parent_pg, problems

    def test_impl_self_exec_requires_connected_child_evidence(self):
        for case, parent_pg, problem_count in self.impl_self_exec_cases():
            with self.subTest(case=case):
                pg, problems = pgc.classify(self.root, exempt={})
                self.assertEqual("fixtures::opaque" in pg, parent_pg)
                self.assertEqual(len(problems), problem_count)
                if problem_count:
                    self.assertIn("unresolved-self-exec:", problems[0])

    def test_impl_self_exec_cli_rejects_unresolved_child_with_a_list(self):
        listed = {"rust-suites": {"x": {"binary-id": "x", "kind": "lib", "testcases": {
            name: {"ignored": False} for name in ("fixtures::opaque", "fixtures::pg_child", "fixtures::pure_child")}}}}
        (self.root / "list.json").write_text(json.dumps(listed))
        for case, parent_pg, problem_count in self.impl_self_exec_cases():
            with self.subTest(case=case):
                rc, err = self.cli("classify", "--list", self.root / "list.json", "--json-out", self.root / "out.json")
                self.assertEqual(rc, 1 if problem_count else 0, err)
                result = json.loads((self.root / "out.json").read_text())
                self.assertEqual("fixtures::opaque" in result["pg"], parent_pg)
                self.assertEqual(len(result["problems"]), problem_count)

    def test_local_self_exec_ids_use_the_same_paths_on_every_host(self):
        self.tree({"src/lib.rs": "#[cfg(test)]\nmod local;\n#[cfg(test)]\nmod foreign;\n",
                   "src/local.rs": """fn run(test: &str) {
    std::process::Command::new(std::env::current_exe().unwrap()).args(["--exact", test]).output();
}
#[test]
fn literal_parent() { run("child"); }
#[test]
fn concat_parent() { run(concat!(module_path!(), "::child")); }
#[test]
fn format_parent() { run(&format!("{}::{}", module_path!(), "child")); }
#[test]
fn pure_parent() { run("pure_child"); }
#[test]
fn child() { TestPostgresDb::new(); }
#[test]
fn pure_child() {}
#[test]
fn opaque() { run(&pick()); }
""",
                   "src/foreign.rs": "#[test]\nfn child() {}\n#[test]\nfn pure_child() { TestPostgresDb::new(); }\n"})
        inventory = pgc.rust_test_sources.lib_inventory(self.root)
        expected = {"local::child", "local::literal_parent", "local::concat_parent",
                    "local::format_parent", "foreign::pure_child"}
        for normalizer in (posixpath.normpath, ntpath.normpath):
            for separator in ("/", "\\"):
                with self.subTest(host=normalizer.__module__, separator=separator):
                    sites = {name: [(site.replace("src/", "src/../src/").replace("/", separator), cfg)
                                    for site, cfg in declarations]
                             for name, declarations in inventory.tests.items()}
                    host_os = SimpleNamespace(path=SimpleNamespace(normpath=normalizer, relpath=os.path.relpath))
                    with mock.patch.object(pgc, "os", host_os), \
                            mock.patch.object(pgc.rust_test_sources, "lib_inventory",
                                              return_value=SimpleNamespace(tests=sites, modules=inventory.modules,
                                                                           module_dirs=inventory.module_dirs)):
                        pg, problems = pgc.classify(self.root, exempt={})
                    self.assertEqual(set(pg), expected)
                    self.assertEqual(len(problems), 1)
                    self.assertIn("unresolved-self-exec: src/local.rs:", problems[0])
                    self.assertIn("local::opaque re-runs", problems[0])

    def cli(self, *argv):
        err = io.StringIO()
        with contextlib.redirect_stderr(err), contextlib.redirect_stdout(io.StringIO()), \
                mock.patch.object(pgc, "EXEMPT", {}):
            try:
                rc = pgc.main(["--repo-root", str(self.root), *map(str, argv)])
            except Exception as exc:  # noqa: BLE001
                return "crash", f"{type(exc).__name__}: {exc}"
        return rc, err.getvalue()

    def test_list_split_gives_native_runs_the_non_pg_tests(self):
        listed = {"rust-suites": {"x": {"binary-id": "x", "kind": "lib", "testcases": {
            name: {"ignored": False} for name in ("db::tests::direct", "db::tests::pure", "ext_tests::ext_pure")}}}}
        (self.root / "list.json").write_text(json.dumps(listed))
        rc, err = self.cli("classify", "--json-out", self.root / "out.json", "--list", self.root / "list.json")
        self.assertEqual(rc, 0, err)
        out = json.loads((self.root / "out.json").read_text())
        self.assertEqual(out["non_pg"], ["db::tests::pure", "ext_tests::ext_pure"])

    def test_workspace_pg_classification_is_library_local(self):
        self.tree({
            "Cargo.toml": '[package]\nname = "x"\n[workspace]\nmembers = ["src/store"]\n',
            "src/lib.rs": "#[test]\nfn same() { TestPostgresDb::new(); }\n",
            "src/store/Cargo.toml": '[package]\nname = "adk-store"\n[lib]\npath = "lib.rs"\n',
            "src/store/lib.rs": "#[test]\nfn same() {}\n",
        })
        listed = {"rust-suites": {binary: {"binary-id": binary, "kind": "lib",
                                          "testcases": {"same": {"ignored": False}}}
                                  for binary in ("x", "adk-store")}}
        (self.root / "list.json").write_text(json.dumps(listed))
        rts_live = pgc.rust_test_sources
        with mock.patch.object(rts_live, "workspace_packages", wraps=rts_live.workspace_packages) as reads:
            rts_live.lib_tests_by_binary(self.root)
        discovery_reads = reads.call_count
        with mock.patch.object(rts_live, "workspace_packages", wraps=rts_live.workspace_packages) as reads, \
                mock.patch.object(rts_live, "lib_tests_by_binary", wraps=rts_live.lib_tests_by_binary) as discovery:
            rc, err = self.cli("classify", "--json-out", self.root / "out.json", "--list", self.root / "list.json")
        self.assertEqual(rc, 0, err)
        # Manifests are read by library discovery once and by the dependency table once, not per binary.
        self.assertEqual((discovery.call_count, reads.call_count - discovery_reads), (1, 1))
        out = json.loads((self.root / "out.json").read_text())
        self.assertEqual(out["pg_by_binary"], {"x": {"same": "src/lib.rs"}, "adk-store": {}})
        self.assertEqual(out["non_pg_ids"], [["adk-store", "same"]])

    def test_unreadable_list_or_problem_fails_the_cli(self):
        (self.root / "list.json").write_text(json.dumps({"rust-binaries": {}}))
        rc, err = self.cli("classify", "--json-out", self.root / "out.json", "--list", self.root / "list.json")
        self.assertEqual(rc, 1)
        self.assertIn("nextest list:", err)
        self.tree({"src/lib.rs": "mod db;\nmod support;\n#[cfg(test)]\nmod gone_tests;\n"})
        rc, err = self.cli("classify", "--json-out", self.root / "out.json")
        self.assertEqual(rc, 1)
        self.assertIn("unresolved-external-test-module", err)




if __name__ == "__main__":
    unittest.main()
