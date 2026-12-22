"""Contract tests for the e2e scenario lane wiring.

The expected Python module set is derived from the directory, not listed here,
so a new `scripts/e2e/tui_relay/test_*.py` that nobody wires fails this gate
instead of compiling in review and executing nowhere.
"""

from __future__ import annotations

import json
import sys
import tempfile
import unittest
from functools import cache
from pathlib import Path
from unittest import mock

import yaml
from scripts.check_relay_authority_contract import JUDGE_IF, JUDGE_NAME
from scripts.ci.script_check_registry import registry_text


REPO_ROOT = Path(__file__).resolve().parents[1]
CI_PR_WORKFLOW = REPO_ROOT / ".github/workflows/ci-pr.yml"
TUI_RELAY_TESTS = REPO_ROOT / "scripts/e2e/tui_relay"
CENSUS_TARGET = "services::discord::tui_prompt_relay::tests::scenario_census_e2e"
RELAY_MANIFEST = REPO_ROOT / "scripts/relay_authority_contract_targets.json"
# The census runs in the single nextest run; base_compare proves its floor on that run's list.
FLOOR_COMMAND = 'python3 scripts/check_relay_authority_contract.py --nextest-list "$NEXTEST_DIR/universe.json"'


def executable_lines(text: str) -> list[str]:
    lines = []
    for raw in text.splitlines():
        line = raw.strip()
        if line.startswith("#") or line.startswith("echo "):
            continue
        lines.append(line)
    return lines


def discovered_test_modules() -> set[str]:
    return {
        f"scripts.e2e.tui_relay.{path.stem}"
        for path in TUI_RELAY_TESTS.glob("test_*.py")
    }


@cache
def workflow_jobs(path: Path) -> dict:
    return yaml.safe_load(path.read_text(encoding="utf-8"))["jobs"]


class E2eScenarioLaneWiring(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        cls.addClassCleanup(workflow_jobs.cache_clear)

    def test_every_tui_relay_test_module_is_wired_into_ci_script_checks(self) -> None:
        modules = discovered_test_modules()
        self.assertGreaterEqual(len(modules), 9, "scenario test modules disappeared")
        body = "\n".join(executable_lines(registry_text(REPO_ROOT)))
        for module in sorted(modules):
            with self.subTest(module=module):
                self.assertIn(module, body, f"{module} is not executed by ci-script-checks.sh")

    def test_scenario_census_is_a_declared_relay_floor_checked_on_the_run(self) -> None:
        lanes = [lane for lane in json.loads(RELAY_MANIFEST.read_text(encoding="utf-8"))["lanes"]
                 if lane.get("status") == "active" and CENSUS_TARGET in lane.get("command", [])]
        self.assertEqual(len(lanes), 1, f"{CENSUS_TARGET} must be exactly one active relay lane")
        self.assertGreaterEqual(lanes[0]["minimum"], 1)
        self.assert_floor(CI_PR_WORKFLOW)

    def assert_floor(self, path: Path) -> None:
        jobs = workflow_jobs(path)
        floor_steps = [step for step in jobs["base_compare"]["steps"] if FLOOR_COMMAND in str(step.get("run", "")).splitlines()]
        self.assertEqual(len(floor_steps), 1)
        self.assertNotIn("if", floor_steps[0])
        self.assertNotIn("continue-on-error", floor_steps[0])

    def test_census_run_remains_required_by_the_always_judge(self) -> None:
        self.assert_required(CI_PR_WORKFLOW)

    def assert_required(self, path: Path) -> None:
        judge = workflow_jobs(path)["required_contexts"]
        self.assertEqual(judge["if"], JUDGE_IF)
        self.assertLessEqual({"rust_build", "base_compare", "rust_tests", "test_evidence"}, set(judge["needs"]))
        sys.path.insert(0, str(REPO_ROOT / "scripts/ci"))
        import nextest_required
        sys.path.pop(0)
        self.assertEqual(judge["name"], JUDGE_NAME)
        self.assertIn("relay-authority-contract", nextest_required.CONTEXTS)

    def test_shared_workflow_rejects_a_missing_census_dependency(self) -> None:
        jobs = {
            "base_compare": {"steps": [{"run": FLOOR_COMMAND}]},
            "required_contexts": {
                "name": JUDGE_NAME, "if": JUDGE_IF, "needs": ["rust_tests", "test_evidence"],
            },
        }
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "ci-pr.yml"
            path.write_text(json.dumps({"jobs": jobs}), encoding="utf-8")
            with mock.patch.object(yaml, "safe_load", wraps=yaml.safe_load) as parse:
                self.assert_floor(path)
                with self.assertRaisesRegex(AssertionError, "rust_build"):
                    self.assert_required(path)
                parse.assert_called_once()

    def test_commented_wiring_does_not_count(self) -> None:
        fixture = '# "$PYTHON" -m unittest scripts.e2e.tui_relay.test_fixtures'
        self.assertNotIn("test_fixtures", "\n".join(executable_lines(fixture)))


if __name__ == "__main__":
    unittest.main()
