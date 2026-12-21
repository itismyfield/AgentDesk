"""required-gate, comparison-base and classify-worker of scripts/ci/nextest_required.py."""

import contextlib
import io
import json
from pathlib import Path
import os
import subprocess
import sys
import tempfile
import tracemalloc
import unittest
from unittest import mock
import xml.etree.ElementTree as ET

sys.path.insert(0, str(Path(__file__).resolve().parent))
from test_nextest_ci import SHA, Fixture, junit, nci  # noqa: E402

nreq = sys.modules["nextest_required"]

# Written from the old *_required_context mirrors and design section 1.5, not from the implementation:
# context -> (N gate, {own job: gate}). A gate lists changes outputs that make the job expected; "!x" means x false.
EXPECTED = {
    "Fake Discord E2E": (None, {"fake_e2e": []}),
    "Lint": (["rust_tests"], {"lint": ["rust_or_policy", "relay_contract"]}),
    "Script checks": (["rust_tests"], {job: [] for job in nreq.SCRIPT_JOBS}),
    "Fast check (ubuntu-latest)": (["rust_tests"], {"lint": ["rust_or_policy", "relay_contract"]}),
    "High-risk recovery": (["rust_tests", "high_risk_recovery"], {}),
    "Dashboard (Node 22)": (["rust_tests"], {"dashboard": ["dashboard"]}),
    "Fast targeted tests (ubuntu-latest)": (["rust_tests"], {"pg15_owner_proof": ["rust_tests"]}),
    "relay-authority-contract": (["rust_tests"], {"relay_authority_mutations": ["relay_authority_mutations"]}),
    "Library test sweep (ubuntu-latest)": (["rust_tests"], {}),
    "Fast check cross OS required context (ubuntu-latest)": (
        ["rust_tests"], {"check_fast_cross_os": ["cross_os_rust"], "check_fast_cross_os_targets": ["cross_os_rust"]}),
}
ON = {"rust_build": "true", "rust_tests": "true", "rust_or_policy": "true", "relay_contract": "true", "high_risk_recovery": "true",
      "dashboard": "true", "cross_os_rust": "true", "relay_authority_mutations": "true"}


def jobs_of(name):
    n_gate, own = EXPECTED[name]
    if n_gate is None:
        return own
    build_gate = ["rust_build", *[term for term in n_gate if term != "rust_tests"]]
    return {"rust_build": build_gate, "test_evidence": build_gate,
            "base_compare": n_gate, "rust_tests": n_gate, "test_non_lib": n_gate, **own}


def off(outputs, terms):
    """outputs with every term of a gate made false."""
    return {**outputs, **{t.lstrip("!"): ("true" if t.startswith("!") else "false") for t in terms}}


def expected(terms, outputs):
    return not terms or any((outputs[t.lstrip("!")] == "true") != t.startswith("!") for t in terms)


ALL_JOBS = sorted({job for name in EXPECTED for job in jobs_of(name)})


class RequiredGate(unittest.TestCase):

    def gate(self, outputs, results, changes="success", pins="success", extra=None):
        """(rc, stdout, summary) of `required-gate`; results override all-success, None drops a need."""
        merged = {**dict.fromkeys(ALL_JOBS, "success"), **results}
        needs = {"changes": {"result": changes, "outputs": outputs},
                 **{job: {"result": r} for job, r in merged.items() if r is not None}, **(extra or {})}
        with tempfile.TemporaryDirectory() as temp, mock.patch.dict(os.environ, {"PINS_OUTCOME": pins}):
            summary = Path(temp) / "summary.md"
            with contextlib.redirect_stdout(out := io.StringIO()):
                rc = nci.main(["required-gate", "--needs-json", json.dumps(needs), "--summary-out", str(summary)])
            return rc, out.getvalue(), summary.read_text() if summary.exists() else ""

    def verdict(self, name, outputs, results, changes="success"):
        """0 when `name` passed inside the gate; a failed context always fails the whole gate."""
        rc, out, _ = self.gate(outputs, results, changes)
        passed = f"{name}: PASS" in out.splitlines()
        if not passed:
            self.assertEqual(rc, 1, out)
        return (0 if passed else 1), out

    def all_success(self, name):
        return {job: "success" for job in jobs_of(name)}

    def test_the_gate_passes_only_with_all_contexts_and_reports_each_in_log_and_summary(self):
        self.assertEqual(sorted(nreq.CONTEXTS), sorted(EXPECTED))
        rc, out, summary = self.gate(ON, {})
        self.assertEqual(rc, 0, out)
        self.assertEqual(out.splitlines()[-1], "CI required: PASS")
        self.assertIn("## CI required: PASS", summary)
        for name in EXPECTED:
            self.assertIn(f"{name}: PASS", out.splitlines())
            self.assertIn(f"| {name} | PASS | ", summary)

    def test_every_job_failed_cancelled_missing_or_wrongly_skipped_fails_its_context(self):
        for name in EXPECTED:
            for job in jobs_of(name):
                for result in ("failure", "cancelled", None, "skipped"):
                    rc, out = self.verdict(name, ON, {**self.all_success(name), job: result})
                    self.assertEqual(rc, 1, (name, job, result))
                    self.assertIn(f"::error::{name}: {job}: ", out)

    def test_a_job_whose_gate_is_off_may_skip_but_may_not_fail(self):
        for name in EXPECTED:
            for job, terms in jobs_of(name).items():
                if not terms:
                    continue
                outputs = off(ON, terms)
                results = {j: ("success" if expected(t, outputs) else "skipped") for j, t in jobs_of(name).items()}
                self.assertEqual(self.verdict(name, outputs, results)[0], 0, (name, job))
                self.assertEqual(self.verdict(name, outputs, {**results, job: "cancelled"})[0], 1, (name, job))

    def test_any_single_term_of_an_or_gate_makes_the_job_expected(self):
        for name in EXPECTED:
            for job, terms in jobs_of(name).items():
                for term in terms:
                    outputs = {**off(ON, terms), **{k: v for k, v in ON.items() if k == term.lstrip("!")}}
                    rc, _ = self.verdict(name, outputs, {**self.all_success(name), job: "skipped"})
                    self.assertEqual(rc, 1, (name, job, term))

    def test_missing_or_invalid_gate_output_fails(self):
        for name in EXPECTED:
            for term in {t.lstrip("!") for terms in jobs_of(name).values() for t in terms}:
                for bad in (None, "", "yes"):
                    outputs = {k: v for k, v in {**ON, term: bad}.items() if v is not None}
                    self.assertEqual(self.verdict(name, outputs, self.all_success(name))[0], 1, (name, term, bad))

    def test_pin_outcome_other_than_success_fails_exactly_the_two_pinned_contexts(self):
        for pins in ("failure", "skipped", ""):
            with self.subTest(pins=pins):
                rc, out, _ = self.gate(ON, {}, pins=pins)
                self.assertEqual(rc, 1)
                failed = {name for name in EXPECTED if f"{name}: FAIL" in out.splitlines()}
                self.assertEqual(failed, {"Script checks", "relay-authority-contract"})

    def test_changes_failure_an_unjudged_need_or_bad_json_fails(self):
        for changes in ("failure", "cancelled", "skipped"):
            self.assertEqual(self.gate(ON, {}, changes)[0], 1, changes)
        rc, out, _ = self.gate(ON, {}, extra={"win32_build_token": {"result": "success"}})
        self.assertEqual(rc, 1)
        self.assertIn("::error::CI required: needs job win32_build_token is judged by no context", out)
        with contextlib.redirect_stdout(io.StringIO()):
            self.assertEqual(nci.main(["required-gate", "--needs-json", "{", "--summary-out", ""]), 1)

    def test_reuse_only_waives_the_jobs_covered_by_its_proof(self):
        partial = dict.fromkeys(("rust_tests", "test_non_lib", "test_evidence"), "skipped")
        full = {**dict.fromkeys(ALL_JOBS, "skipped"), "fake_e2e": "success"}
        cases = (
            ("sweep", partial, "success", 0),
            ("sweep", {**partial, "base_compare": "skipped"}, "success", 1),
            ("full", full, "success", 0),
            *((mode, {**baseline, "fake_e2e": result}, "success", 1)
              for mode, baseline in (("sweep", partial), ("full", full))
              for result in (None, "skipped", "cancelled", "failure")),
            ("full", {**full, "scripts": "cancelled"}, "success", 1),
            ("full", full, "failure", 1),
            ("unexpected", {}, "success", 1),
        )
        for mode, results, pins, expected in cases:
            with self.subTest(mode=mode, results=results, pins=pins):
                rc, out, _ = self.gate({**ON, "sweep_cache": mode}, results, pins=pins)
                self.assertEqual(rc, expected, out)
        with mock.patch.dict(os.environ, RUN_CANCELLED="true"):
            self.assertEqual(self.gate({**ON, "sweep_cache": "full"}, full)[0], 1)


class ComparisonBase(Fixture):
    """Which SHA a PR plan is compared with, and that the baseline belongs to it."""

    def git(self, *argv):
        return subprocess.run(["git", "-C", self.dir / "repo", *argv], check=True, capture_output=True,
                              text=True).stdout.strip()

    def commit(self, message):
        self.git("-c", "user.name=t", "-c", "user.email=t@t", "commit", "-q", "--allow-empty", "-m", message)
        return self.git("rev-parse", "HEAD")

    def setUp(self):
        super().setUp()
        (self.dir / "repo").mkdir()
        self.git("init", "-q", "-b", "main")
        self.a = self.commit("A")
        self.git("checkout", "-q", "-b", "pr")
        self.p = self.commit("P")
        self.git("checkout", "-q", "main")
        self.b = self.commit("B")
        # Like refs/pull/N/merge: a detached merge of the PR into the base; main itself stays at B.
        self.git("checkout", "-q", "--detach")
        self.git("-c", "user.name=t", "-c", "user.email=t@t", "merge", "-q", "--no-ff", "-m", "M", "pr")
        self.m = self.git("rev-parse", "HEAD")

    def base(self, head, *extra):
        out = self.dir / f"out-{len(list(self.dir.glob('out-*')))}"
        rc, _ = self.run_cli("comparison-base", "--repo", self.dir / "repo", "--head", head, "--pr-head-sha", self.p,
                             "--base-ref", "main", "--github-output", out, *extra)
        return rc, dict(line.split("=", 1) for line in out.read_text().split()) if out.exists() else {}

    def test_merge_ref_uses_its_first_parent_and_head_uses_the_merge_base(self):
        self.assertEqual(self.base(self.m), (0, {"base_sha": self.b, "mode": "merge"}))
        self.assertEqual(self.base(self.p), (0, {"base_sha": self.a, "mode": "head"}))
        self.assertEqual(self.base(self.b)[0], 1)

    def test_only_merge_candidates_require_parent_lookup(self):
        with mock.patch.object(nreq, "_git", wraps=nreq._git) as git:
            self.assertEqual(self.base(self.p), (0, {"base_sha": self.a, "mode": "head"}))
            self.assertNotIn("rev-list", [call.args[1] for call in git.call_args_list])
            self.assertEqual(self.base(self.m), (0, {"base_sha": self.b, "mode": "merge"}))
            git.assert_any_call(str(self.dir / "repo"), "rev-list", "--parents", "-n", "1", self.m)
        self.assertEqual(self.base(self.m, "--pr-head-sha", self.b), (1, {}))

    def test_baseline_must_exist_and_belong_to_the_base_and_scope(self):
        self.assertEqual(self.base(self.p, "--baseline", self.dir / "none.json", "--scope", "linux-lib")[0], 2)
        self.plan_ok(["m::a"], workers=1, out="newer", sha=self.b)
        self.plan_ok(["m::a"], workers=1, out="right", sha=self.a)
        self.assertEqual(self.base(self.p, "--baseline", self.dir / "newer/plan.json", "--scope", "linux-lib")[0], 2)
        self.assertEqual(self.base(self.p, "--baseline", self.dir / "right/plan.json", "--scope", "macos-lib")[0], 2)
        self.assertEqual(self.base(self.p, "--baseline", self.dir / "right/plan.json", "--scope", "linux-lib")[0], 0)


class ClassifyWorker(Fixture):
    """Retry needs every failed worker to be infra with log evidence, on the first attempt only."""

    def setUp(self):
        super().setUp()
        self.p = self.plan_ok(["m::a", "m::b"], workers=2)

    def attempt(self, worker, attempt, failed=False, exit_code="0", record_attempt=None):
        name = nreq.artifact_name(worker, attempt)
        rc, err = self.run_cli("verify-archive", "--plan", self.dir / "plan/plan.json", "--worker", worker,
                               "--archive", self.archive, "--config", self.dir / f"plan/worker-{worker}.toml",
                               "--sha", SHA, "--run-id", "7", "--run-attempt", record_attempt or attempt,
                               "--record", self.dir / "art" / name)
        self.assertEqual(rc, 0, err)
        if exit_code is not None:
            body = '<failure message="x"/>' if failed else ""
            self.write(f"art/{name}/exit-code", exit_code)
            self.write(f"art/{name}/junit.xml", junit([(t[1], body, 0.1) for t in self.p["workers"][worker]["tests"]]))

    def classify(self, attempt, workers=(0,), evidence=()):
        out = self.dir / f"gh-{len(list(self.dir.glob('gh-*')))}"
        argv = ["classify-worker", "--plan", self.dir / "plan/plan.json", "--artifacts", self.dir / "art",
                "--run-attempt", attempt, "--github-output", out]
        argv += [x for w in workers for x in ("--worker", w)] + [x for w in evidence for x in ("--infra-evidence", w)]
        rc, err = self.run_cli(*argv)
        self.assertEqual(rc, 0, err)
        got = dict(line.split("=", 1) for line in out.read_text().split())
        return got["class"], got["retryable"]

    def test_classification_reports_junit_outcomes_in_one_pass(self):
        self.attempt(0, 1)
        name = self.p["workers"][0]["tests"][0][1]
        cases = nci._cases
        enumerated = set()

        def cases_once(root):
            if root in enumerated:
                raise AssertionError("JUnit testcases traversed twice")
            enumerated.add(root)
            return cases(root)

        with mock.patch.object(nci._SELF, "_cases", cases_once):
            for cls, rows, reason in (
                ("pass", [(name, "", 0.1)], "exit 0 and every testcase passed"),
                ("unknown", [], "nextest exited 0 with a clean JUnit"),
                ("test", [(name, "<failure/>", 0.1)], f"1 test(s) failed, e.g. {name}"),
            ):
                with self.subTest(cls=cls):
                    self.write(f"art/{nreq.artifact_name(0, 1)}/junit.xml", junit(rows))
                    self.assertEqual(self.classify(1), (cls, "false"))
                    self.assertIn(f"worker 0 attempt 1: {cls} ({reason})", self.out.getvalue().splitlines())

    def test_test_failure_is_never_retryable_even_with_infra_evidence(self):
        self.attempt(0, 1, failed=True, exit_code="100")
        self.attempt(0, 2)
        self.assertEqual(self.classify(1, evidence=[0]), ("test", "false"))
        self.assertEqual(self.classify(2), ("pass", "false"))

    def test_missing_results_are_unknown_without_log_evidence(self):
        self.assertEqual(self.classify(1), ("unknown", "false"))
        self.attempt(0, 1, exit_code=None)
        self.assertEqual(self.classify(1), ("unknown", "false"))

    def test_log_evidence_makes_missing_results_infra_retryable_once(self):
        self.assertEqual(self.classify(1, evidence=[0]), ("infra", "true"))
        self.assertEqual(self.classify(2, evidence=[0]), ("infra", "false"))
        self.attempt(0, 1, exit_code=None)
        self.assertEqual(self.classify(1, evidence=[0]), ("infra", "true"))

    def test_one_test_or_unknown_worker_vetoes_the_retry_of_an_infra_worker(self):
        self.attempt(1, 1, failed=True, exit_code="100")
        self.assertEqual(self.classify(1, workers=(0, 1), evidence=[0, 1]), ("test", "false"))
        self.attempt(1, 1, exit_code="1")
        self.assertEqual(self.classify(1, workers=(0, 1), evidence=[0]), ("unknown", "false"))

    def test_another_attempt_or_unclear_evidence_is_unknown_not_infra(self):
        self.attempt(0, 1)
        self.assertEqual(self.classify(2, evidence=[0]), ("infra", "false"))
        self.attempt(0, 2, record_attempt="1")
        self.assertEqual((self.classify(1), self.classify(2, evidence=[0])), (("pass", "false"), ("unknown", "false")))
        self.attempt(0, 1, exit_code="1")
        self.assertEqual(self.classify(1), ("unknown", "false"))
        (self.dir / "art" / nreq.artifact_name(0, 1) / "worker.json").unlink()
        self.assertEqual(self.classify(1, evidence=[0]), ("unknown", "false"))


class CollectAndSelectors(Fixture):
    """The evidence job audits each worker's newest attempt and every targeted selector."""

    def setUp(self):
        super().setUp()
        self.p = self.plan_ok(["m::a", "m::b"], workers=2)

    def record(self, worker, attempt):
        rc, err = self.run_cli("verify-archive", "--plan", self.dir / "plan/plan.json", "--worker", worker,
                               "--archive", self.archive, "--config", self.dir / f"plan/worker-{worker}.toml",
                               "--sha", SHA, "--run-id", "7", "--run-attempt", attempt,
                               "--record", self.dir / "art" / nreq.artifact_name(worker, attempt))
        self.assertEqual(rc, 0, err)

    def collected(self, attempt):
        out = self.dir / f"res-{attempt}"
        self.assertEqual(self.run_cli("collect-results", "--plan", self.dir / "plan/plan.json", "--artifacts",
                                      self.dir / "art", "--run-attempt", attempt, "--output", out)[0], 0)
        return {p.name: json.loads((p / "worker.json").read_text())["run_attempt"] for p in sorted(out.iterdir())}

    def test_newest_attempt_up_to_this_one_is_collected_per_worker(self):
        for worker, attempt in ((0, 1), (0, 2), (1, 1), (1, 3)):
            self.record(worker, attempt)
        self.assertEqual(self.collected(2), {"worker-0": "2", "worker-1": "1"})
        self.assertEqual(self.collected(1), {"worker-0": "1", "worker-1": "1"})

    def test_every_selector_must_match_a_planned_test(self):
        for text, rc in (("[s]\nm::\n=m::a\n", 0), ("[s]\n=m::\n", 1), ("[s]\nm::a\nnowhere\n", 1), ("# none\n", 1)):
            self.write("sel.txt", text)
            got = self.run_cli("selector-audit", "--plan", self.dir / "plan/plan.json", "--selectors", self.dir / "sel.txt")
            self.assertEqual(got[0], rc, text)

    def test_exact_selector_is_looked_up_once_not_compared_with_every_planned_name(self):
        compared = []

        class Name(str):
            __hash__ = str.__hash__

            def __eq__(self, other):
                compared.append(self)
                return str.__eq__(self, other)

        load = nci.load_plan

        def counted(path):
            plan = load(path)
            for w in plan["workers"]:
                w["tests"] = [(binary, Name(name)) for binary, name in w["tests"]]
            return plan

        self.write("sel.txt", "[s]\n=m::a\nm::\n=m::gone\n")
        with mock.patch.object(nci._SELF, "load_plan", counted):
            got = self.run_cli("selector-audit", "--plan", self.dir / "plan/plan.json", "--selectors", self.dir / "sel.txt")
        self.assertEqual(got[0], 1)
        self.assertEqual(self.out.getvalue(), "::error::targeted selector '=m::gone' (s) matches no planned test\n"
                                              "2/3 targeted selectors match planned tests\n")
        self.assertLessEqual(len(compared), 1)


class WorkerJUnit(Fixture):
    def test_archive_reports_merge_with_bounded_allocations_and_complete_evidence(self):
        reports, names, suite_order = [], [], []
        stdout = "nextest &lt;output&gt; &amp; " + "x" * 256
        failure = '<failure message="boom">failed</failure>'
        retry = '<flakyFailure time="0.2" message="retry"><system-err>retry stderr</system-err></flakyFailure>'
        for archive in range(16):
            suite_names = [f"archive_{archive}::case_{case}" for case in range(256)]
            names.extend(suite_names)
            suite_order.append(suite_names[0])
            outcome = {0: failure, 15: retry}.get(archive, "")
            cases = [(name, f"<system-out>{stdout}</system-out>", 0.1) for name in suite_names]
            name, body, seconds = cases[0]
            cases[0] = (name, outcome + body, seconds)
            counts = 'failures="1" skipped="0"' if archive == 0 else 'failures="0" errors="0"'
            report = junit(cases).replace('<testsuites name="nextest-run">',
                                          f'<testsuites name="archive-{archive}" tests="256" {counts}>')
            reports.append(self.write(f"archive-{archive}.xml", report))

        plan = self.plan_ok(names, workers=1, mode="all-once")
        self.worker_artifacts(plan)
        merged = self.dir / "results/worker-0/junit.xml"
        peaks = []
        for sample in (reports[:2], reports):
            tracemalloc.start()
            try:
                nci.nextest_archives.merge_junit(sample, merged)
                peaks.append(tracemalloc.get_traced_memory()[1])
            finally:
                tracemalloc.stop()
        self.assertLess(peaks[1], 3 * peaks[0], f"2 vs 16 reports, peak bytes {peaks}")

        root = ET.parse(merged).getroot()
        self.assertEqual(root.attrib, {"name": "archive-0", "tests": str(len(names)), "failures": "1",
                                       "errors": "0", "skipped": "0"})
        suites = root.findall("testsuite")
        self.assertEqual([suite.find("testcase").get("name") for suite in suites], suite_order)
        self.assertEqual(suites[0].findtext("testcase/failure"), "failed")
        self.assertEqual(suites[-1].findtext("testcase/flakyFailure/system-err"), "retry stderr")
        self.assertEqual(suites[-1].findtext("testcase/system-out"), "nextest <output> & " + "x" * 256)
        rc, verdict, err = self.audit()
        self.assertEqual(rc, 1, err)
        self.assertEqual(verdict["totals"], {"planned": len(names), "executed": len(names),
                                             "passed": len(names) - 1, "failed": 1, "retry_pass": 1})
        self.assertEqual([problem["kind"] for problem in verdict["problems"]], ["failed"])

        truncated = self.write("truncated.xml", "<testsuites><testsuite/>")
        unpublished = self.dir / "junit.xml"
        with self.assertRaises(ET.ParseError):
            nci.nextest_archives.merge_junit([reports[0], truncated], unpublished)
        self.assertFalse(unpublished.exists())


if __name__ == "__main__":
    unittest.main()
