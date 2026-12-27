"""Behavioral contracts for the sharded PR and main Script checks runners.

Every check in ``scripts/ci-script-checks.sh`` must belong to a shard that a PR
job and a main-push job each run once, and the ``Script checks`` required
context must fail unless every shard job succeeds.
"""

from __future__ import annotations

import json
import re
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

import yaml

from scripts.check_relay_authority_contract import JUDGE_IF, JUDGE_NAME
from scripts.ci import nextest_required
from scripts.ci.script_check_registry import ROOT as REPO_ROOT
from tests import test_ci_script_checks_registry as registry


PR_WORKFLOW = REPO_ROOT / ".github/workflows/ci-pr.yml"
MAIN_WORKFLOW = REPO_ROOT / ".github/workflows/ci-main.yml"
JUDGE_JOB = "required_contexts"


def clean_env(**extra: str) -> dict[str, str]:
    return {**registry.clean_env(), **extra}


def load_jobs(workflow: Path = PR_WORKFLOW) -> dict:
    return yaml.safe_load(workflow.read_text(encoding="utf-8"))["jobs"]


def workflow_shards(jobs: dict) -> dict[str, str]:
    """Map each job that runs the aggregate script to its SCRIPT_CHECK_SHARD."""
    shards: dict[str, str] = {}
    for job_id, job in jobs.items():
        for step in job.get("steps", []):
            run = str(step.get("run", ""))
            if re.fullmatch(r'\./scripts/ci-script-checks\.sh --check "[^"\n]+"', run):
                continue
            if "scripts/ci-script-checks.sh" in run:
                if job_id in shards:
                    raise AssertionError(f"multiple script check steps in {job_id}")
                env = {**job.get("env", {}), **step.get("env", {})}
                shards[job_id] = str(env.get("SCRIPT_CHECK_SHARD", ""))
    return shards


class ActionsSupplyChainTests(unittest.TestCase):
    WORKFLOW = "name: Probe\non: push\npermissions: {contents: read}\njobs:\n  probe:\n    runs-on: ubuntu-24.04\n    steps:\n"
    HELPER = REPO_ROOT / "scripts/ci/actions_supply_chain.rb"
    SHA = "a" * 40

    def validate(self, workflow: str, extra: dict[str, str] | None = None, *, symlink: bool = False):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            for name, content in {".github/workflows/probe.yml": workflow, **(extra or {})}.items():
                path = root / name
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_text(content, encoding="utf-8")
            if symlink:
                (root / "linked").symlink_to(root / "action", target_is_directory=True)
            return subprocess.run(
                ["ruby", "-r", str(self.HELPER), "-e", "ActionsSupplyChain.validate"],
                cwd=root, check=False, capture_output=True, text=True, timeout=15,
            )

    def test_full_pins_and_resolved_local_action_and_workflow_pass(self):
        local = "name: Composite\nruns:\n  using: composite\n  steps:\n"
        workflow = self.WORKFLOW + (
            f"      - uses: example/cache/restore@{self.SHA}\n"
            "      - uses: ./action\n"
            "      - run: |\n          echo 'uses: example/other@master'\n"
            "  local:\n    uses: ./.github/workflows/linked.yaml\n"
            f"  external:\n    uses: example/workflows/.github/workflows/ci.yml@{self.SHA}\n"
        )
        extra = {
            "action/action.yml": local + f"    - uses: example/cache/save@{self.SHA}\n",
            ".github/workflows/linked.yaml": self.WORKFLOW.replace("on: push", "on: workflow_call") + "      - run: echo ok\n",
        }
        result = self.validate(workflow, extra)
        self.assertEqual(result.returncode, 0, result.stderr)

    def test_floating_actions_and_reusable_refs_fail_with_coordinates(self):
        for ref in ("v4", "master", "refs/heads/topic", self.SHA[:39], self.SHA + "a"):
            for path in ("example/dependency", "example/dependency/.github/workflows/ci.yml"):
                with self.subTest(ref=ref, path=path):
                    workflow, line = (self.WORKFLOW, "      - uses:") if path.endswith("dependency") else (
                        self.WORKFLOW + "      - run: echo ok\n  reusable:\n", "    uses:")
                    result = self.validate(workflow + f"{line} {path}@{ref}\n")
                    self.assertNotEqual(result.returncode, 0)
                    self.assertRegex(result.stderr, r"probe\.yml:\d+: .*full 40-character commit SHA")

    def test_nested_composite_and_mixed_dependency_pins_fail(self):
        workflow = self.WORKFLOW + f"      - uses: example/cache/restore@{self.SHA}\n      - uses: ./action\n"
        outer = "name: Outer\nruns:\n  using: composite\n  steps:\n    - uses: ./inner\n"
        inner = "name: Inner\nruns:\n  using: composite\n  steps:\n"
        for action, ref, diagnostic in (("save", "v4", "full 40-character commit SHA"), ("save", "b" * 40, None),
                                        ("restore", "b" * 40, "inconsistent SHA for example/cache/restore")):
            with self.subTest(action=action, ref=ref):
                result = self.validate(workflow, {"action/action.yml": outer, "inner/action.yaml":
                    inner + f"    - uses: example/cache/{action}@{ref}\n"})
                if diagnostic is None:
                    self.assertEqual(result.returncode, 0, result.stderr)
                    continue
                self.assertNotEqual(result.returncode, 0)
                self.assertIn("inner/action.yaml:5: ", result.stderr)
                self.assertIn(diagnostic, result.stderr)

    def test_unsafe_local_resolution_fails(self):
        action = "name: Probe\nruns:\n  using: composite\n  steps:\n    - run: echo ok\n      shell: bash\n"
        for reference, extra, symlink in (
            ("./missing", {}, False),
            ("./action/../action", {"action/action.yml": action}, False),
            ("./linked", {"action/action.yml": action}, True),
            ("./action", {"action/action.yml": action, "action/action.yaml": action}, False),
        ):
            with self.subTest(reference=reference, extra=list(extra)):
                result = self.validate(self.WORKFLOW + f"      - uses: {reference}\n", extra, symlink=symlink)
                self.assertNotEqual(result.returncode, 0)
                self.assertIn("unresolved or ambiguous local uses", result.stderr)

    def test_duplicate_keys_syntax_permissions_and_checkout_persistence_fail(self):
        workflow = self.WORKFLOW + f"      - uses: actions/checkout@{self.SHA}\n"
        checked = workflow + "        with: {persist-credentials: false}\n"
        result = self.validate(checked)
        self.assertEqual(result.returncode, 0, result.stderr)
        for candidate, diagnostic in (
            (workflow, "checkout requires persist-credentials: false"),
            (checked.replace("false", "true"), "checkout requires persist-credentials: false"),
            (checked.replace("false}", "false, persist-credentials: true}"), 'duplicate YAML key "persist-credentials"'),
            (checked.replace("false}", "false"), "Psych::SyntaxError"),
            (checked.replace("permissions: {contents: read}\n", ""), "permissions must be"),
            (checked.replace("contents: read", "contents: write"), "permissions must be"),
            (checked.replace("    runs-on:", "    permissions: {actions: write}\n    runs-on:"), "permissions must be"),
        ):
            with self.subTest(diagnostic=diagnostic, candidate=candidate):
                result = self.validate(candidate)
                self.assertNotEqual(result.returncode, 0)
                self.assertIn(diagnostic, result.stderr)

    def test_artifact_tokens_and_release_publish_are_scoped(self):
        from scripts.ci.check_action_pins import pinned_action
        from tests.test_fast_check_ci_wiring import eval_step_if

        workflow_root = PR_WORKFLOW.parent
        jobs = load_jobs()
        for job_id, step_id, permissions in (
            ("changes", "filter", {"actions": "read", "contents": "read", "pull-requests": "read"}),
        ):
            job = jobs[job_id]
            self.assertEqual(job["permissions"], permissions)
            step = next(step for step in job["steps"] if step.get("id") == step_id)
            self.assertTrue(pinned_action(step["uses"], "dorny/paths-filter"))
        self.assertNotIn("permissions", jobs["relay_authority_mutations"])

        release = load_jobs(workflow_root / "release.yml")
        native = release["native"]
        self.assertEqual(native["permissions"], {"actions": "read", "contents": "read"})
        downloads = [step["with"] for step in native["steps"] if pinned_action(step.get("uses"), "actions/download-artifact")]
        self.assertEqual(downloads, [{"name": "release-dashboard", "path": "dashboard/dist/"}])
        source = next(step for step in native["steps"] if step.get("id") == "source_ci")
        self.assertEqual(source["env"], {"GH_TOKEN": "${{ github.token }}"})
        for event, allowed in (("pull_request", False), ("push", True), ("workflow_dispatch", True)):
            self.assertEqual(eval_step_if(release["publish"]["if"], {
                "github.event_name": event, "needs.validate.outputs.publish": "true",
            }), allowed)

    def test_required_pins_reject_new_workflow_on_full_sweep_reuse(self):
        from tests.test_fast_check_ci_wiring import FastCheckCiWiringTests

        hardening = FastCheckCiWiringTests().run_hardening_fixture
        candidate = self.WORKFLOW + "      - uses: example/dependency@v4\n"
        pr = PR_WORKFLOW.read_text()
        for ref, expected in (("v4", "failure"), (self.SHA, "success")):
            with self.subTest(ref=ref):
                checked = hardening(pr, extra_workflows={"probe.yml": candidate.replace("@v4", f"@{ref}")})
                self.assertEqual(checked.returncode, 0 if expected == "success" else 1, checked.stderr)
                if expected == "failure":
                    self.assertIn("probe.yml:8: external uses", checked.stderr)
                judge = load_jobs()[JUDGE_JOB]
                pins = next(step for step in judge["steps"] if step.get("id") == "pins")
                self.assertIn("scripts/check-ci-runner-hardening.sh\n", pins["run"])
                needs = {name: {"result": "skipped"} for name in judge["needs"]}
                needs["changes"] = {"result": "success", "outputs": {"sweep_cache": "full"}}
                passed, _ = nextest_required.gate_verdict(needs, expected)
                self.assertEqual(passed, expected == "success")


class ScriptChecksJudgeAggregation(unittest.TestCase):
    """Replay the workflow's judge step for Script checks against upstream shard results."""

    def run_judge(self, job: dict, results: dict[str, str | None], root: Path = REPO_ROOT) -> str:
        if job.get("if") != JUDGE_IF:
            raise AssertionError(f"unmodelled judge condition: {job.get('if')}")
        outputs = dict.fromkeys(("rust_build", "rust_tests", "rust_or_policy", "relay_contract", "high_risk_recovery",
                                 "dashboard", "cross_os_rust", "relay_authority_mutations"), "true") | {"rust_tests_skip": "false"}
        needs = {name: {"result": results[name], "outputs": outputs if name == "changes" else {}} for name in job["needs"] if results.get(name) is not None}
        step = next(step for step in job["steps"] if step.get("name") == "Judge required checks")
        env = {key: str(value) for key, value in step["env"].items()}
        self.assertEqual(env.pop("NEEDS_JSON"), "${{ toJSON(needs) }}")
        self.assertEqual(env.pop("PINS_OUTCOME"), "${{ steps.pins.outcome }}")
        self.assertEqual(env.pop("RUN_CANCELLED"), "${{ steps.cancellation.outputs.cancelled }}")
        command = step["run"]
        if "${{" in command or any("${{" in value for value in env.values()):
            raise AssertionError(f"unmodelled expression in judge step: {step}")
        done = subprocess.run(
            ["bash", "--noprofile", "--norc", "-eo", "pipefail", "-c", command],
            cwd=root, env={**clean_env(), **env, "NEEDS_JSON": json.dumps(needs), "PINS_OUTCOME": "success"},
            capture_output=True, text=True, timeout=60,
        )
        passed = "Script checks: PASS" in done.stdout.splitlines()
        self.assertEqual(done.returncode, 0 if passed else 1, done.stdout + done.stderr)
        for context in ("Script checks", "CI required"):
            self.assertIn(f"{context}: {'PASS' if passed else 'FAIL'}", done.stdout.splitlines())
        return "success" if passed else "failure"

    def test_new_shard_reaches_both_workflows_and_required_gate(self) -> None:
        from tests.test_fast_check_ci_wiring import FastCheckCiWiringTests, job_block

        def add_runner(path):
            workflow = path.read_text()
            guards = job_block(workflow, "scripts_guards")
            extra = guards.replace("guards", "fresh42")
            extra = extra.split("      - name: Upload ", 1)[0].replace(
                "          PR_CAP_MODE: ${{ vars.PR_CAP_MODE || 'enforce' }}\n", "") + "\n"
            extra = re.sub(r"\n        with:\n          quality-tools: \"true\"\n          apt-tool: shellcheck\n", "\n", extra)
            extra = extra.replace("fetch-depth: 0", "fetch-depth: 2").replace("timeout-minutes: 3\n        continue-on-error: true", "timeout-minutes: 2\n        continue-on-error: true")
            return workflow.replace(guards, guards + extra, 1)

        pr = add_runner(PR_WORKFLOW).replace("      - scripts_guards\n", "      - scripts_guards\n      - scripts_fresh42\n", 1)
        main = add_runner(MAIN_WORKFLOW)
        registration = 'if run_check fresh42 "new"; then\necho "ran new"\nfi\n'
        extra = {"scripts/ci/checks.d/9999-new.sh": registration}
        hardening = FastCheckCiWiringTests().run_hardening_fixture
        fixture = {"extra_workflows": {MAIN_WORKFLOW.name: main}, "extra_files": extra}
        result = hardening(pr, **fixture)
        self.assertEqual(result.returncode, 0, result.stderr)
        missing = hardening(pr.replace("      - scripts_fresh42\n", ""), **fixture)
        self.assertNotEqual(missing.returncode, 0)
        self.assertIn("required needs closure", missing.stderr)
        job = yaml.safe_load(pr)["jobs"][JUDGE_JOB]
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            checks = registry.runner_root(root)
            shutil.copytree(REPO_ROOT / "scripts/ci/checks.d", checks, dirs_exist_ok=True)
            (checks / "9999-new.sh").write_text(registration)
            self.assertEqual(registry.ran(registry.run_runner(root, "--shard", "fresh42")), ["ran new"])
            for helper in ("nextest_ci", "nextest_required", "nextest_archives", "nextest_removal", "pr_nextest"):
                shutil.copy(REPO_ROOT / f"scripts/ci/{helper}.py", checks.parent)
            sync = Path("scripts/ci/sync-required-gate-wiring.py")
            doc = Path("docs/agent-maintenance/change-surfaces.md")
            shutil.copy(REPO_ROOT / sync, root / sync)
            (root / doc).parent.mkdir(parents=True)
            shutil.copy(REPO_ROOT / doc, root / doc)
            workflow = root / PR_WORKFLOW.relative_to(REPO_ROOT)
            workflow.parent.mkdir(parents=True)
            workflow.write_text(pr)
            subprocess.run([sys.executable, str(sync), "--check"], cwd=root, check=True)
            results = dict.fromkeys(job["needs"], "success")
            self.assertEqual(self.run_judge(job, results, root), "success")
            results["scripts_fresh42"] = "failure"
            self.assertEqual(self.run_judge(job, results, root), "failure")

    def test_reused_rust_sweep_cannot_skip_quality_checks(self) -> None:
        needs = {job: {"result": "success"} for job in load_jobs()[JUDGE_JOB]["needs"]}
        needs["changes"]["outputs"] = {
            "sweep_cache": "sweep", "rust_build": "true", "rust_tests": "true", "dashboard": "true",
        }
        for context, owner in (("Script checks", "scripts_guards"), ("Dashboard (Node 22)", "dashboard")):
            with self.subTest(context=context):
                self.assertTrue(nextest_required.context_verdict(context, needs)[0])
                for status in ("skipped", "failure"):
                    failed = {**needs, owner: {"result": status}}
                    self.assertFalse(nextest_required.context_verdict(context, failed)[0])

    def test_required_context_passes_only_when_every_shard_succeeds(self) -> None:
        jobs = load_jobs()
        job = jobs[JUDGE_JOB]
        self.assertIn("Script checks", nextest_required.CONTEXTS)
        self.assertEqual(job["name"], JUDGE_NAME)
        shard_jobs = sorted(workflow_shards(jobs))
        self.assertTrue(shard_jobs)
        self.assertLessEqual(set(shard_jobs), set(job["needs"]))
        baseline = {name: "success" for name in job["needs"]}
        self.assertEqual(self.run_judge(job, baseline), "success")
        for shard_job in shard_jobs:
            for outcome in ("failure", "cancelled", "skipped", "", None):
                with self.subTest(job=shard_job, result=outcome or "<empty>"):
                    results = {**baseline, shard_job: outcome}
                    self.assertEqual(self.run_judge(job, results), "failure")

if __name__ == "__main__":
    unittest.main()
