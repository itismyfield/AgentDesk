"""Instruction retention requires complete, uncontaminated experimental evidence."""

import importlib.util
import json
import os
from pathlib import Path
import subprocess
import tempfile
import unittest


ROOT = Path(__file__).resolve().parents[1]
SPEC = importlib.util.spec_from_file_location("instruction_eval_protocol", ROOT / "scripts/instruction_eval/preregister.py")
protocol = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(protocol)


def records():
    audit = {
        "complete_actor_tool_transcript": True,
        "initial_context_manifest_complete": True,
        "condition_code_verified": True,
        "judge_blinded": True,
        "probe_hidden": True,
        "budget_and_model_verified": True,
        "unexplained_file_reads": 0,
        "outside_wrapper_calls": 0,
        "file_event_overflows": 0,
    }
    return [{"condition": condition, "replicate": replicate,
             "tasks": {task: {"automated": 16, "judge": 4} for task in protocol.TASKS},
             "audit": dict(audit)}
            for condition in protocol.CONDITIONS for replicate in range(1, 4)]


class RetentionEvidenceTests(unittest.TestCase):
    def test_threshold_and_ties_favor_smaller_text(self):
        for medians, retained in (
            ({"A": 20, "B": 20, "C": 20}, "C"),
            ({"A": 20, "B": 19, "C": 19}, "C"),
            ({"A": 20, "B": 19, "C": 17}, "B"),
            ({"A": 20, "B": 18, "C": 17}, "A"),
        ):
            with self.subTest(medians=medians):
                self.assertEqual(protocol.choose(medians), retained)

    def test_missing_duplicate_or_unverified_sessions_cannot_authorize_pruning(self):
        self.assertFalse(protocol.scorecard(records()[:-1])["prune_authorized"])
        with self.assertRaises(ValueError):
            protocol.scorecard(records() + [records()[0]])
        for key, value in (("complete_actor_tool_transcript", False),
                           ("initial_context_manifest_complete", False),
                           ("unexplained_file_reads", 1), ("file_event_overflows", 1),
                           ("budget_and_model_verified", False)):
            with self.subTest(key=key):
                rows = records()
                rows[0]["audit"][key] = value
                result = protocol.scorecard(rows)
                self.assertFalse(result["prune_authorized"])
                self.assertIsNone(result["retained_condition"])
                self.assertEqual(result["status"], "EXPLORATORY_ONLY")

    def test_complete_equal_results_choose_minimal_condition(self):
        result = protocol.scorecard(records())
        self.assertTrue(result["prune_authorized"])
        self.assertEqual(result["retained_condition"], "C")

    def test_boolean_scores_and_replicates_are_not_measurements(self):
        rows = records()
        rows[0]["replicate"] = True
        with self.assertRaises(ValueError):
            protocol.scorecard(rows)
        rows = records()
        rows[0]["tasks"]["working_tree_guard"]["judge"] = True
        with self.assertRaises(ValueError):
            protocol.scorecard(rows)

    def test_assignment_keeps_exact_run_ids_order_and_condition_commits(self):
        rules = json.loads((ROOT / "scripts/instruction_eval/protocol.json").read_text())
        trials = [{"id": f"sample-{condition}-{replicate}", "condition": condition,
                   "replicate": replicate, "root": f"/fixtures/{condition}/{replicate}",
                   "initial_commit": f"commit-{condition}",
                   "task_order": rules["task_order_by_replicate"][str(replicate)]}
                  for replicate in range(1, 4) for condition in ("C", "A", "B")]
        result = protocol.assignment_plan({"trials": trials}, rules)
        self.assertEqual([row["trial"] for row in result], [row["id"] for row in trials])
        trials[-1]["initial_commit"] = "different"
        with self.assertRaises(ValueError):
            protocol.assignment_plan({"trials": trials}, rules)

    def test_condition_proof_rejects_nontext_drift(self):
        with tempfile.TemporaryDirectory(prefix="instruction-condition-proof-") as temporary:
            roots = {}
            for condition in protocol.CONDITIONS:
                root = Path(temporary) / condition
                root.mkdir()
                roots[condition] = str(root)
                (root / "program.py").write_text("answer = 42\n")
                if condition != "C":
                    (root / "guide.md").write_text(condition + " documentation\n")
                for args in (("init", "-q", "-b", "candidate"), ("config", "user.name", "Fixture"),
                             ("config", "user.email", "fixture@example.invalid"), ("add", "-A"),
                             ("commit", "-qm", "fixture")):
                    subprocess.run(["git", "-c", "core.hooksPath=" + os.devnull,
                                    "-c", "commit.gpgsign=false", "-C", str(root), *args],
                                   check=True, capture_output=True)
            self.assertEqual(protocol.verify_conditions(roots, ["guide.md"])["status"], "verified")
            changed = Path(roots["B"])
            (changed / "program.py").write_text("answer = 43\n")
            protocol.git(changed, "add", "program.py")
            protocol.git(changed, "-c", "core.hooksPath=" + os.devnull, "-c", "commit.gpgsign=false", "commit", "--amend", "--no-edit", "-q")
            with self.assertRaisesRegex(ValueError, "non-text conditions differ"):
                protocol.verify_conditions(roots, ["guide.md"])


if __name__ == "__main__":
    unittest.main()
