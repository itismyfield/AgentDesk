import unittest

import yaml

from tests.test_fast_check_ci_wiring import MAIN_BUILD_WORKFLOW, MAIN_WORKFLOW, eval_step_if

BUILD = yaml.safe_load(MAIN_BUILD_WORKFLOW.read_text(encoding="utf-8"))

MAIN = yaml.safe_load(MAIN_WORKFLOW.read_text(encoding="utf-8"))
JOBS = MAIN["jobs"]


class MainWaitTests(unittest.TestCase):
    def test_merges_only_build_and_the_full_sweep_is_dispatched(self):
        self.assertEqual(set(MAIN[True]), {"workflow_dispatch"})
        self.assertEqual(set(BUILD[True]), {"push"})
        self.assertEqual(BUILD[True]["push"]["branches"], ["main"])
        self.assertNotEqual(BUILD["name"], MAIN["name"])
        self.assertEqual(set(BUILD["jobs"]), {"rust_build"})

    def test_build_only_job_is_the_full_sweep_build(self):
        full = {key: value for key, value in JOBS["rust_build"].items() if key not in ("needs", "if")}
        cold_or_sweep_only = {"Bypass compiler caches for the cold build", "Record cold build evidence",
                              "Upload nextest plan metadata"}
        full["steps"] = [step for step in full["steps"] if step.get("name") not in cold_or_sweep_only]
        full["env"] = {key: value for key, value in full["env"].items() if key != "ADK_CI_COLD_BUILD"}
        self.assertEqual(BUILD["jobs"]["rust_build"], full)
        uploads = {step["with"]["name"] for step in full["steps"]
                   if step.get("uses", "").startswith("actions/upload-artifact@")}
        self.assertLessEqual({"nextest-plan", "nextest-baseline"}, uploads)

    def test_dispatch_reuses_a_pr_sweep_except_for_reruns_and_cold_builds(self):
        base = {"github.event_name": "workflow_dispatch", "github.ref": "refs/heads/main",
                "github.run_attempt": 1, "inputs.cold_build": False}
        for change, expected in (({}, True), ({"github.run_attempt": 2}, False),
                                 ({"inputs.cold_build": True}, False), ({"github.ref": "refs/heads/topic"}, False)):
            with self.subTest(change=change):
                self.assertEqual(eval_step_if(JOBS["reuse_pr_sweep"]["if"], {**base, **change}), expected)

    def test_each_merge_gets_an_independent_run(self):
        for workflow in (MAIN, BUILD):
            concurrency = workflow["concurrency"]
            groups = {concurrency["group"].replace("${{ github.sha }}", sha) for sha in "abc"}
            self.assertEqual(len(groups), 3)
            self.assertIs(concurrency["cancel-in-progress"], False)

    def test_checkout_timeout_runs_full_sweep(self):
        reuse = JOBS["reuse_pr_sweep"]
        checkout, lookup = reuse["steps"][:2]
        self.assertEqual(checkout.get("timeout-minutes"), 2)
        self.assertIs(checkout["continue-on-error"], True)
        self.assertFalse(eval_step_if(lookup["if"], {f"steps.{checkout['id']}.outcome": "failure"}))
        reused = eval_step_if(reuse["outputs"]["reused"], {
            "steps.lookup.outputs.matched": "", "steps.publish.outcome": "skipped",
            "steps.publish.outputs.artifact-id": "",
        })
        self.assertFalse(reused)
        self.assertTrue(eval_step_if(JOBS["rust_build"]["if"], {
            "cancelled()": False, "needs.reuse_pr_sweep.outputs.reused": str(reused).lower(),
        }))

    def test_tool_timeout_continues_with_fallback(self):
        for job in ("rust_build", "lint", "scripts"):
            with self.subTest(job=job):
                steps = JOBS[job]["steps"]
                index = next(i for i, step in enumerate(steps)
                             if step.get("name", "").startswith("Setup sccache"))
                setup, fallback = steps[index:index + 2]
                self.assertEqual(setup.get("timeout-minutes"), 3)
                self.assertIs(setup["continue-on-error"], True)
                for outcome in ("failure", "success"):
                    context = {f"steps.{setup['id']}.outcome": outcome}
                    self.assertEqual(eval_step_if(fallback["if"], context), outcome == "failure")
                self.assertEqual(fallback["uses"], "./.github/actions/sccache-or-nothing")
                self.assertEqual(fallback["with"]["enabled"], "false")
