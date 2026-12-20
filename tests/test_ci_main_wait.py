import unittest

import yaml

from tests.test_fast_check_ci_wiring import MAIN_WORKFLOW, eval_step_if

MAIN = yaml.safe_load(MAIN_WORKFLOW.read_text(encoding="utf-8"))
JOBS = MAIN["jobs"]


class MainWaitTests(unittest.TestCase):
    def test_each_merge_gets_an_independent_run(self):
        concurrency = MAIN["concurrency"]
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
        for job in ("rust_build", "lint", "test_non_lib", "scripts", "rust_tests"):
            with self.subTest(job=job):
                steps = JOBS[job]["steps"]
                index = next(i for i, step in enumerate(steps)
                             if step.get("name", "").startswith(("Setup sccache", "Install ripgrep")))
                setup, fallback = steps[index:index + 2]
                self.assertEqual(setup.get("timeout-minutes"), 2 if job == "rust_tests" else 3)
                self.assertIs(setup["continue-on-error"], True)
                for outcome in ("failure", "success"):
                    context = {f"steps.{setup['id']}.outcome": outcome}
                    self.assertEqual(eval_step_if(fallback["if"], context), outcome == "failure")
                if job == "rust_tests":
                    self.assertIn("apt-get install -y ripgrep", fallback["run"])
                    self.assertEqual(steps[index + 2]["run"], "rg --version")
                else:
                    self.assertEqual(fallback["uses"], "./.github/actions/sccache-or-nothing")
                    self.assertEqual(fallback["with"]["enabled"], "false")
