import copy
from pathlib import Path
import unittest
import json
import subprocess

ROOT = Path(__file__).resolve().parents[1]
STEP = "Run script checks"


def validate(document):
    job = document["jobs"]["scripts_census"]
    steps = job["steps"]
    runs = [s for s in steps if s.get("name") == STEP]
    if len(runs) != 1:
        return False
    run = runs[0]
    env = run.get("env", {})
    active = job.get("if") == "${{ !github.event.pull_request.draft && needs.changes.outputs.sweep_cache != 'full' && !cancelled() && needs.changes.result != 'skipped' }}"
    return (active and "continue-on-error" not in job and "if" not in run and "continue-on-error" not in run
            and run.get("run") == "./scripts/ci-script-checks.sh" and env.get("SCRIPT_CHECK_SHARD") == "census"
            and env.get("PR_CAP_MODE") == "${{ vars.PR_CAP_MODE || 'enforce' }}" and env.get("BASH_ENV") == "/dev/null"
            and steps.index(run) == next(i for i, s in enumerate(steps) if s.get("name") == "Setup script checks environment") + 1)


class CapWiringTest(unittest.TestCase):
    def setUp(self):
        self.document = json.loads(subprocess.check_output(["ruby", "-ryaml", "-rjson", "-e", "puts JSON.generate(YAML.load_file(ARGV[0]))", str(ROOT / ".github/workflows/ci-pr.yml")]))

    def test_clean_wiring(self):
        self.assertTrue(validate(self.document))
        cached = next(s for s in self.document["jobs"]["changes"]["steps"] if s.get("id") == "reused_cap")
        self.assertEqual(cached["run"], './scripts/ci-script-checks.sh --check "Production PR cap"')
        self.assertEqual((ROOT / "scripts/ci/checks.d/0970-production-pr-cap.sh").read_text().splitlines(), [
            'if run_check census "Production PR cap"; then',
            'if [[ ${GITHUB_EVENT_NAME:-} == pull_request ]]; then',
            '  PR_CAP_CI=1 bash scripts/pr_cap_check.sh', 'fi', 'fi',
        ])

    def test_deleted_conditional_muted_and_reordered_fail(self):
        for key, value in (("if", "false"), ("continue-on-error", True), ("run", "true"), ("env", {})):
            document = copy.deepcopy(self.document)
            step = next(s for s in document["jobs"]["scripts_census"]["steps"] if s.get("name") == STEP)
            step[key] = value
            self.assertFalse(validate(document))
        document = copy.deepcopy(self.document)
        steps = document["jobs"]["scripts_census"]["steps"]
        run = next(s for s in steps if s.get("name") == STEP)
        steps.remove(run)
        self.assertFalse(validate(document))
        steps.insert(0, run)
        self.assertFalse(validate(document))

    def test_interstitial_environment_writer_fails(self):
        document = copy.deepcopy(self.document)
        steps = document["jobs"]["scripts_census"]["steps"]
        steps.insert(next(i for i, s in enumerate(steps) if s.get("name") == STEP), {"run": 'echo PR_CAP_CI=0 >> "$GITHUB_ENV"'})
        self.assertFalse(validate(document))

    def test_unconditional_job_is_rejected(self):
        document = copy.deepcopy(self.document)
        document["jobs"]["scripts_census"].pop("if", None)
        self.assertFalse(validate(document))

    def test_other_job_conditions_fail(self):
        for condition in (
            False,
            None,
            "false",
            "${{ false }}",
            "needs.changes.outputs.scripts == 'true'",
            "${{ needs.changes.outputs.scripts == 'true' }}",
            "${{ always() && false }}",
            "${{ always() }}",
            "!cancelled()",
            "${{!cancelled()}}",
            "${{ !cancelled() && true }}",
        ):
            with self.subTest(condition=condition):
                document = copy.deepcopy(self.document)
                document["jobs"]["scripts_census"]["if"] = condition
                self.assertFalse(validate(document))

    def test_job_continue_on_error_fails(self):
        for value in (True, False, "${{ false }}"):
            with self.subTest(value=value):
                document = copy.deepcopy(self.document)
                document["jobs"]["scripts_census"]["continue-on-error"] = value
                self.assertFalse(validate(document))
