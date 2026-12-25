"""Exercise PR phase planning and evidence through the nextest CI CLI."""

import json
import os
import sys
from pathlib import Path
from unittest import mock

sys.path.insert(0, str(Path(__file__).resolve().parent))
from test_nextest_ci import BIN, BUILD, SHA, Fixture, nextest_list, nci, source_losses  # noqa: E402
from nextest_scope import ScopeSelection  # noqa: E402


NAMES = ["m::core", "m::selected", "m::remainder1", "m::remainder2"]
CORE = {(BIN, NAMES[0])}
SCOPE = CORE | {(BIN, NAMES[1])}


class PrNextestTest(Fixture):
    def setUp(self):
        super().setUp()
        self.enterContext(mock.patch.dict(os.environ, {
            "GITHUB_HEAD_REF": "topic", "GITHUB_RUN_ID": "7", "GITHUB_RUN_ATTEMPT": "1",
            "PR_HEAD_SHA": SHA, "GITHUB_STEP_SUMMARY": str(self.dir / "job-summary.md"),
            "ADK_CI_PR_WORKERS": "", "ADK_CI_WORKER_MODE": "",
            "ADK_CI_HOSTED_WORKERS": "", "ADK_CI_WSL_WORKERS": "",
        }))
        self.base = self.enterContext(mock.patch(
            "nextest_required.comparison_base", return_value=("merge", SHA)))
        self.core = self.enterContext(mock.patch("pr_scope_core.select_core_ids", return_value=CORE))
        self.selector = self.enterContext(mock.patch(
            "nextest_scope.select_scope", return_value=ScopeSelection("scope", "fixture", frozenset(SCOPE))))

    def pr_plan(self, names=NAMES, workers=2):
        rc, err = self.run_cli(
            "plan", "--universe", self.write("list.json", nextest_list(names)), "--archive", self.archive,
            "--workers", workers, "--sha", SHA, "--scope", "linux-lib", "--base-config", self.dir / "base.toml",
            "--retry-policy", self.dir / "empty.toml", "--output", self.dir / "plan",
            "--pr-scope", self.dir / "matrix", *[value for pair in BUILD.items() for value in pair],
        )
        self.assertEqual(rc, 0, err)
        return nci.load_plan(self.dir / "plan/plan.json")

    def matrices(self):
        lines = (self.dir / "matrix").read_text().splitlines()
        return {key: json.loads(value) for key, value in (line.split("=", 1) for line in lines)}

    def observe(self, scope_result="success", full_result="failure"):
        report = self.dir / "scope-observation.json"
        rc, err = self.run_cli(
            "audit", "--plan", self.dir / "plan/plan.json", "--results", self.dir / "results",
            "--json-out", self.dir / "verdict.json", "--summary-out", self.dir / "summary.md",
            "--pr-scope-out", report, "--pr-scope-result", scope_result, "--pr-full-result", full_result,
        )
        self.assertTrue(report.is_file(), err)
        return rc, json.loads(report.read_text())

    def test_serial_time_is_balanced_before_long_parallel_tests_in_each_phase(self):
        from test_nextest_ci import junit

        def batch(tag):
            times = {f"services::discord::router::{tag}{i}_pg": 20 for i in range(6)}
            times.update({f"services::store::{tag}{i}_pg": 60 for i in range(2)})
            return times

        scope, rest = batch("changed"), batch("rest")
        ids = frozenset((BIN, name) for name in scope)
        self.core.return_value = ids
        self.selector.return_value = ScopeSelection("scope", "fixture", ids)
        for scoped, phases in ((False, [scope]), (True, [scope, rest])):
            with self.subTest(scoped=scoped):
                times = scope | rest if scoped else scope
                report = junit([(name, "", seconds) for name, seconds in times.items()])
                plan = self.plan_ok(list(times), workers=4, timings=[report], pr_scope=scoped)
                workers = plan["workers"]
                self.assertEqual(len(workers), 4 * len(phases))
                for i, phase in enumerate(phases):
                    wave = workers[4 * i:4 * i + 4]
                    self.assertCountEqual([name for w in wave for _, name in w["tests"]], phase.keys())
                    serial = [sum(phase[n] for _, n in w["tests"] if n.startswith("services::discord::router::"))
                              for w in wave]
                    self.assertLessEqual(max(serial) - min(serial), 20, serial)

    def test_scope_keeps_core_and_partition_covers_original_base_inventory(self):
        self.plan_ok(NAMES, out="base")
        plan = self.pr_plan()
        count = plan["pr_scope"]["scope_workers"]
        phase = [{tuple(t) for w in workers for t in w["tests"]}
                 for workers in (plan["workers"][:count], plan["workers"][count:])]
        self.assertEqual(phase, [SCOPE, {(BIN, name) for name in NAMES} - SCOPE])
        self.assertEqual(self.matrices(), {
            "scope_workers": [{"worker": 0, "runs_on": "ubuntu-latest"}, {"worker": 1, "runs_on": "adk-test"}],
            "full_workers": [{"worker": 2, "runs_on": "ubuntu-latest"}, {"worker": 3, "runs_on": "adk-test"}],
        })
        self.assertEqual(self.selector.call_args.kwargs["core_ids"], CORE)
        diff_args = (
            "base-diff", "--plan", self.dir / "plan/plan.json", "--baseline", self.dir / "base/plan.json",
            "--comparison-base-sha", SHA, "--head-sha", SHA, "--head-run-id", "7",
            "--justifications", self.write("justify.txt", ""),
            "--source-removed", self.write("removed.json", source_losses()), "--json-out", self.dir / "diff.json",
        )
        rc, err = self.run_cli(*diff_args, "--head-universe", self.dir / "list.json")
        self.assertEqual(rc, 0, err)
        self.assertEqual(json.loads((self.dir / "diff.json").read_text())["removed"], [])
        rc, err = self.run_cli(*diff_args, "--head-universe", self.write("partial.json", nextest_list(NAMES[:2])))
        self.assertEqual(rc, 1, err)
        self.assertIn("does not match the full plan", err)

    def test_landing_batch_bypasses_git_and_selector_and_gets_full_sweep(self):
        names = [f"m::t{i}" for i in range(24)]
        with mock.patch.dict(os.environ, {
            "GITHUB_HEAD_REF": "land/batch-example", "ADK_CI_PR_WORKERS": "100",
            "ADK_CI_HOSTED_WORKERS": "13", "ADK_CI_WSL_WORKERS": "2",
        }):
            plan = self.pr_plan(names, workers=12)
        self.assertEqual(plan["pr_scope"], {"mode": "full", "reason": "landing-batch", "scope_workers": 0})
        matrix = self.matrices()
        self.assertEqual(matrix["scope_workers"], [])
        full = matrix["full_workers"]
        self.assertEqual([row["worker"] for row in full], list(range(20)))
        self.assertEqual([row["runs_on"] for row in full], ["ubuntu-latest"] * 13 + ["adk-test"] * 5 + ["adk-wsl-test"] * 2)
        for ignored in (self.base, self.core, self.selector):
            ignored.assert_not_called()
        artifacts = self.dir / "artifacts"
        self.worker_artifacts(plan, results=artifacts.name)
        for i in (row["worker"] for row in full):
            (artifacts / f"worker-{i}").rename(artifacts / f"nextest-worker-{i}-attempt-1")
        rc, err = self.run_cli("collect-results", "--plan", self.dir / "plan/plan.json",
                               "--artifacts", artifacts, "--output", self.dir / "results")
        self.assertEqual(rc, 0, err)
        rc, record = self.observe("skipped", "success")
        self.assertEqual((rc, record["scope_state"], record["full_state"]), (0, "not_run", "complete"))
        self.assertEqual(json.loads((self.dir / "verdict.json").read_text())["totals"]["executed"], len(names))
        (self.dir / "results/worker-19").rename(self.dir / "missing-worker-19")
        rc, record = self.observe("skipped", "success")
        self.assertEqual((rc, record["full_state"]), (1, "incomplete"))

    def test_pr_worker_modes_select_only_supported_labels(self):
        names = [f"m::t{i}" for i in range(24)]
        for mode, labels in (
            ("hosted", ["ubuntu-latest"] * 12),
            ("self-hosted", ["adk-test"] * 12),
            ("wsl", ["adk-wsl-test"] * 12),
            ("unapproved-runner", ["ubuntu-latest"] * 6 + ["adk-test"] * 6),
        ):
            with self.subTest(mode=mode), mock.patch.dict(os.environ, {
                "GITHUB_HEAD_REF": "land/batch-example", "ADK_CI_WORKER_MODE": mode,
                "ADK_CI_PR_WORKERS": "invalid", "ADK_CI_HOSTED_WORKERS": "invalid",
            }):
                (self.dir / "matrix").unlink(missing_ok=True)
                self.pr_plan(names, workers=12)
                self.assertEqual([row["runs_on"] for row in self.matrices()["full_workers"]], labels)

    def test_pr_worker_mode_accepts_surrounding_whitespace(self):
        with mock.patch.dict(os.environ, {"ADK_CI_WORKER_MODE": " HOSTED "}):
            self.pr_plan()
        self.assertEqual({row["runs_on"] for rows in self.matrices().values() for row in rows},
                         {"ubuntu-latest"})

    def test_missing_scope_results_fail_the_scope_worker(self):
        plan = self.pr_plan()
        self.worker_artifacts(plan, overrides={0: []})
        rc, err = self.run_cli("audit-scope-worker", "--plan", self.dir / "plan/plan.json",
                               "--worker", 0, "--record", self.dir / "results/worker-0")
        self.assertEqual(rc, 1, err)
        self.assertIn("planned but not executed", self.out.getvalue())

    def test_scope_failure_censors_the_skipped_remainder(self):
        plan = self.pr_plan()
        failed = self.worker_tests(plan, 0)[0]
        self.worker_artifacts(plan, overrides={0: [(failed, "<failure/>", 0.5)]})
        self.write("results/worker-0/exit-code", "100\n")
        for worker in plan["workers"][plan["pr_scope"]["scope_workers"]:]:
            name = f"worker-{worker['index']}"
            (self.dir / "results" / name).rename(self.dir / name)
        rc, record = self.observe("failure", "skipped")
        self.assertEqual((rc, record["scope_state"], record["full_state"]), (1, "failed", "not_run"))
        self.assertEqual(record["scope_failure_ids"], [[BIN, failed]])
        self.assertEqual(record["full_failure_ids"], [])
        self.assertEqual(record["scope_miss_ids"], [])

    def test_unsuccessful_planned_scope_cannot_pass_with_complete_artifacts(self):
        self.worker_artifacts(self.pr_plan())
        for outcome in ("failure", "cancelled", "skipped"):
            with self.subTest(scope=outcome):
                rc, record = self.observe(outcome, "success")
                self.assertEqual((rc, record["scope_state"], record["full_state"]), (1, "incomplete", "incomplete"))
                self.assertEqual(json.loads((self.dir / "verdict.json").read_text())["verdict"], "fail")

    def test_full_final_failure_is_a_scope_miss_and_keeps_audit_red(self):
        plan = self.pr_plan()
        failed = self.worker_tests(plan, 2)[0]
        self.worker_artifacts(plan, overrides={2: [(failed, "<failure/>", 0.5)]})
        self.write("results/worker-2/exit-code", "100\n")
        self.write("results/worker-0/scope-time", "100 104\n")
        self.write("results/worker-1/scope-time", "102 106\n")
        rc, record = self.observe()
        self.assertEqual((rc, record["scope_state"], record["full_state"]), (1, "passed", "complete"))
        self.assertEqual(record["scope_miss_ids"], [[BIN, failed]])
        self.assertEqual(record["scope_seconds"], 6)
        self.assertIn("SCOPE_MISS=1", (self.dir / "job-summary.md").read_text())
        with mock.patch.dict(os.environ, {"GITHUB_RUN_ATTEMPT": "2"}):
            _, rerun = self.observe()
        self.assertIsNone(rerun["scope_seconds"])
        self.assertEqual(rerun["scope_miss_ids"], record["scope_miss_ids"])

    def test_audit_scans_problems_once_across_both_phases(self):
        plan = self.pr_plan()
        failed = self.worker_tests(plan, 2)[0]
        self.worker_artifacts(plan, overrides={2: [(failed, "<failure/>", 0.5)]})
        self.write("results/worker-2/exit-code", "100\n")
        audit_observation = nci.pr_nextest.audit_observation
        scans = 0

        class CountedProblems(list):
            def __iter__(self):
                nonlocal scans
                scans += 1
                return super().__iter__()

        def counted(ci, args, plan, verdict, cases, run_attempts):
            verdict = {**verdict, "problems": CountedProblems(verdict["problems"])}
            return audit_observation(ci, args, plan, verdict, cases, run_attempts)

        with mock.patch.object(nci.pr_nextest, "audit_observation", counted):
            rc, record = self.observe()
        self.assertEqual((rc, record["scope_state"], record["full_state"]), (1, "passed", "complete"))
        self.assertEqual(record["scope_miss_ids"], [[BIN, failed]])
        self.assertEqual(scans, 1)

    def test_audit_reads_each_worker_metadata_once_for_scope_seconds(self):
        plan = self.pr_plan()
        failed = self.worker_tests(plan, 2)[0]
        self.worker_artifacts(plan, overrides={2: [(failed, "<failure/>", 0.5)]})
        self.write("results/worker-2/exit-code", "100\n")
        self.write("results/worker-0/scope-time", "100 104\n")
        self.write("results/worker-1/scope-time", "102 106\n")
        read_text, opened = Path.read_text, []

        def counted(path, *args, **kwargs):
            if path.name == "worker.json":
                opened.append(path.parent.name)
            return read_text(path, *args, **kwargs)

        def observe_counted():
            opened.clear()
            with mock.patch.object(Path, "read_text", counted):
                rc, record = self.observe()
            self.assertEqual(sorted(opened), sorted(f"worker-{w['index']}" for w in plan["workers"]))
            return rc, record

        rc, record = observe_counted()
        self.assertEqual((rc, record["scope_seconds"], record["scope_miss_ids"]), (1, 6, [[BIN, failed]]))
        meta = self.dir / "results/worker-1/worker.json"
        meta.write_text(json.dumps({**json.loads(meta.read_text()), "run_attempt": "2"}))
        with mock.patch.dict(os.environ, {"GITHUB_RUN_ATTEMPT": "2"}):
            rerun_rc, rerun = observe_counted()
        self.assertEqual((rerun_rc, rerun["scope_seconds"], rerun["scope_miss_ids"]),
                         (1, None, record["scope_miss_ids"]))

    def test_exit_test_failure_without_failed_case_is_incomplete(self):
        plan = self.pr_plan()
        self.worker_artifacts(plan)
        self.write("results/worker-2/exit-code", "100\n")
        rc, record = self.observe()
        self.assertEqual((rc, record["full_state"], record["scope_miss_ids"]), (1, "incomplete", []))
