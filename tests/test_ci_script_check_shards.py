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

from scripts.ci import nextest_required
from scripts.ci.script_check_registry import ROOT as REPO_ROOT, RUNNER, check_files, registry_text, runner_prelude
from tests import test_ci_script_checks_registry as registry


SCRIPT = REPO_ROOT / RUNNER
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


def list_checks(script: Path, *args: str, **extra: str) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        ["bash", str(script), *args], cwd=REPO_ROOT, env=clean_env(SCRIPT_CHECK_LIST="1", **extra),
        capture_output=True, text=True, timeout=60,
    )


def listed(result: subprocess.CompletedProcess[str]) -> list[tuple[str, str]]:
    if result.returncode:
        raise AssertionError(result.stdout + result.stderr)
    return [tuple(line.split("\t", 1)) for line in result.stdout.splitlines()]


def contracts_blocks(test_file: str) -> dict[str, str]:
    module = f"tests.{Path(test_file).stem}"
    command = f'"$PYTHON" -m unittest {module}'
    blocks = {}
    for path in check_files():
        header, *body, _ = path.read_text(encoding="utf-8").splitlines()
        if match := re.fullmatch(r'if run_check contracts\d* "(.+)"; then', header):
            if command in body:
                body.remove(command)
            if any(re.search(rf"\b{re.escape(module)}\b", line) for line in body):
                raise AssertionError(f"recursive test invocation in {path}")
            blocks[match[1]] = "\n".join(body)
    return blocks


class ScriptCheckShardOwnership(unittest.TestCase):
    def test_every_check_is_owned_by_a_shard_that_a_pr_job_runs(self) -> None:
        self.assert_shards_cover_every_check_once(PR_WORKFLOW)

    def test_every_check_is_owned_by_a_shard_that_a_main_job_runs(self) -> None:
        self.assert_shards_cover_every_check_once(MAIN_WORKFLOW)
        self.assertEqual(workflow_shards(load_jobs()), workflow_shards(load_jobs(MAIN_WORKFLOW)))

    def test_pr_run_invokes_each_shared_gate_once(self) -> None:
        jobs = load_jobs()
        aggregate = registry_text(REPO_ROOT)
        owners = {
            "scripts/check-ci-runner-hardening.sh": JUDGE_JOB,
            "scripts/check_writer_gate_ci_wiring.py": JUDGE_JOB,
            "scripts/check_contract_symbol_refs.py": "aggregate",
            "policies/__tests__/timeouts.test.js": "lint",
        }
        for gate, owner in owners.items():
            with self.subTest(gate=gate):
                command = re.compile(
                    rf'^[ \t]*(?:\./|bash[ \t]+|python3[ \t]+|"\$PYTHON"[ \t]+|node[ \t]+--test[ \t]+)?{re.escape(gate)}(?=[ \t]|$)',
                    re.MULTILINE,
                )
                sites = [job_id for job_id, job in jobs.items() for step in job.get("steps", [])
                         for _ in command.findall(str(step.get("run", "")))]
                sites += ["aggregate"] * len(command.findall(aggregate))
                if owner == "lint":
                    self.assertEqual(sites, [])
                    self.assertIn({"name": "Policy JS unit tests", "run": "npm run test:policies"}, jobs["lint"]["steps"])
                else:
                    self.assertEqual(sites, [owner, "aggregate"] if owner == JUDGE_JOB else [owner])

    def assert_shards_cover_every_check_once(self, workflow: Path) -> None:
        shards = workflow_shards(load_jobs(workflow))
        self.assertNotIn("", shards.values(), shards)
        self.assertEqual(len(set(shards.values())), len(shards), shards)

        full = listed(list_checks(SCRIPT))
        self.assertTrue(full)
        titles = [title for _, title in full]
        self.assertEqual(len(titles), len(set(titles)), "duplicate check titles")
        # A shard with checks but no job here would silently drop its checks.
        self.assertEqual({shard for shard, _ in full}, set(shards.values()))

        selected_titles = []
        for job_id, shard in sorted(shards.items()):
            with self.subTest(job=job_id, shard=shard):
                selected = listed(list_checks(SCRIPT, "--shard", shard))
                self.assertEqual(selected, [row for row in full if row[0] == shard])
                selected_titles.extend(title for _, title in selected)
        self.assertCountEqual(selected_titles, [title for _, title in registry.SPLIT_INVENTORY])

    def test_cli_and_environment_select_the_same_shard(self) -> None:
        for shard in workflow_shards(load_jobs()).values():
            with self.subTest(shard=shard):
                result = list_checks(SCRIPT, SCRIPT_CHECK_SHARD=shard)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(result.stdout, list_checks(SCRIPT, "--shard", shard).stdout)
        for args in (["--shard"], ["--shard", ""], ["--shard", "nowhere"],
                     ["--shard", "census", "extra"], ["--unknown", "census"]):
            with self.subTest(args=args):
                result = list_checks(SCRIPT, *args)
                self.assertNotEqual(result.returncode, 0)
                self.assertNotIn("\t", result.stdout)

        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            checks = registry.runner_root(root)
            (checks / "0010-new.sh").write_text('if run_check fresh42 "new"; then\necho "ran new"\nfi\n')
            self.assertEqual(registry.listed(root), [("fresh42", "new")])
            self.assertIn("--shard <fresh42>", registry.run_runner(root, "--shard").stderr)
            self.assertEqual(registry.ran(registry.run_runner(root, "--shard", "fresh42")), ["ran new"])

    def test_heavy_censuses_run_only_in_census(self) -> None:
        census = listed(list_checks(SCRIPT, "--shard", "census"))
        guards = listed(list_checks(SCRIPT, "--shard", "guards"))
        expected = [row for path in check_files() if (row := registry.registration(path))[0] == "census"]
        self.assertTrue(expected)
        self.assertEqual(census, expected)
        self.assertTrue({title for _, title in expected}.isdisjoint(title for _, title in guards))

    def test_only_guards_install_python_source_quality_tools(self) -> None:
        lock = "scripts/ci/python-quality-requirements.txt"
        for path in (PR_WORKFLOW, MAIN_WORKFLOW):
            jobs = load_jobs(path)
            for job_id, shard in workflow_shards(jobs).items():
                steps = jobs[job_id]["steps"]
                with self.subTest(path=path, shard=shard):
                    if shard != "guards":
                        self.assertNotIn(lock, str(steps))
                        continue
                    self.assertEqual(steps[1]["with"], {
                        "python-version": "3.11", "cache": "pip", "cache-dependency-path": lock,
                    })
                    self.assertEqual(steps[2], {"name": "Install script-test Python deps",
                        "run": f"python3 -m pip install --disable-pip-version-check pyyaml -r {lock}"})
        pins = (REPO_ROOT / lock).read_text().splitlines()
        self.assertTrue(all(re.fullmatch(r"[a-z-]+==[0-9.]+", line) for line in pins))
        self.assertLessEqual({"mypy", "ruff", "types-pyyaml"}, {line.split("==")[0] for line in pins})

    def test_main_census_job_skips_shell_tool_setup(self) -> None:
        # #8464: census checks use only Python and Git; shellcheck runs in guards.
        jobs = load_jobs(MAIN_WORKFLOW)
        owners = {shard: job for job, shard in workflow_shards(jobs).items()}

        def shell_installs(job_id: str) -> list[str]:
            return [str(step.get("run", "")) for step in jobs[job_id].get("steps", [])
                    if re.search(r"apt-get install\b.*\b(shellcheck|zsh)\b", str(step.get("run", "")))]

        self.assertEqual(shell_installs(owners["census"]), [])
        self.assertTrue(any("shellcheck" in run for run in shell_installs(owners["guards"])))

    def test_sharded_run_rejects_a_check_without_a_shard(self) -> None:
        source = SCRIPT.read_text(encoding="utf-8")
        fixtures = {
            "bare banner": source + '\nbanner "unassigned fixture"\ntrue\n',
            "unknown shard": source
            + '\nif run_check nowhere "unassigned fixture"; then\ntrue\nfi\n',
            "unregistered command": source + '\necho "unassigned fixture"\n',
        }
        shards = sorted(set(workflow_shards(load_jobs()).values()))
        with tempfile.TemporaryDirectory(prefix="script-check-shards-") as tmp:
            for label, text in fixtures.items():
                script = Path(tmp) / "ci-script-checks.sh"
                script.write_text(text, encoding="utf-8")
                for shard in ["", *shards]:
                    with self.subTest(fixture=label, shard=shard or "all"):
                        result = list_checks(script, "--shard", shard) if shard else list_checks(script)
                        self.assertNotEqual(result.returncode, 0, result.stdout)
                        self.assertIn("unassigned fixture", result.stderr)
                        self.assertNotIn("unassigned fixture", result.stdout.splitlines())

    def test_executed_checks_each_report_one_timing_row(self) -> None:
        prelude = runner_prelude(REPO_ROOT)
        checks = "".join(
            f'\nif run_check {shard} "{title}"; then\n{body}\nfi\n'
            for shard, title, body in [("guards", "timing ok", "true"),
                                       ("census", "timing other shard", "true"),
                                       ("guards", "timing fail", "false")]
        )
        env = clean_env()
        with tempfile.TemporaryDirectory(prefix="script-check-timing-") as tmp:
            script = Path(tmp) / "ci-script-checks.sh"
            script.write_text(prelude + checks, encoding="utf-8")
            result = subprocess.run(
                ["bash", str(script), "--shard", "guards"], cwd=REPO_ROOT, env=env,
                capture_output=True, text=True, timeout=120,
            )
            # A passing-only runner in a root with every helper except timing.
            (Path(tmp) / "scripts/ci").mkdir(parents=True)
            inputs = "scripts/ci/script_check_inputs.py"
            (Path(tmp) / inputs).write_bytes((REPO_ROOT / inputs).read_bytes())
            script.write_text(prelude + checks.split("\nif run_check census")[0], encoding="utf-8")
            missing = subprocess.run(
                ["bash", str(script), "--shard", "guards"], cwd=tmp, env=env,
                capture_output=True, text=True, timeout=120,
            )
        # Without the timing helper the runner must fail, never pass untimed.
        self.assertNotEqual(missing.returncode, 0, missing.stdout)
        self.assertIn("script_check_timing.sh", missing.stderr)
        self.assertNotIn("=== timing ok ===", missing.stdout)
        self.assertEqual(result.returncode, 1, result.stderr)
        self.assertIn("::error title=timing fail::FAIL: timing fail", result.stdout)
        rows = [line.split("\t") for line in result.stdout.splitlines()
                if line.startswith("SCRIPT_CHECK_TIME\t")]
        self.assertEqual([(r[1], r[2], r[4]) for r in rows],
                         [("guards", "ok", "timing ok"), ("guards", "fail rc=1", "timing fail")])
        for row in rows:
            self.assertRegex(row[3], r"^\d+\.\d{3}$")

    def test_timing_summary_reads_gh_run_log_prefixes(self) -> None:
        log = ("Script checks runner (guards)\tRun checks\t2026-12-10T22:28:40Z "
               "SCRIPT_CHECK_TIME\tguards\tok\t1.500\ta\n"
               "SCRIPT_CHECK_TIME\tguards\tfail rc=1\t2.250\tb\n")
        result = subprocess.run(
            ["bash", "scripts/ci/script_check_timing.sh", "summarize"], cwd=REPO_ROOT,
            input=log, capture_output=True, text=True, timeout=30,
        )
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("shard\tguards\t3.750\t2 checks", result.stdout.splitlines())


class ScriptChecksJudgeAggregation(unittest.TestCase):
    """Replay the workflow's judge step for Script checks against upstream shard results."""

    def run_judge(self, job: dict, results: dict[str, str | None], root: Path = REPO_ROOT) -> str:
        if job.get("if") != "${{ always() }}":
            raise AssertionError(f"unmodelled judge condition: {job.get('if')}")
        outputs = dict.fromkeys(("rust_build", "rust_tests", "rust_or_policy", "relay_contract", "high_risk_recovery",
                                 "dashboard", "cross_os_rust"), "true") | {"rust_tests_skip": "false"}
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
            extra = guards.replace("guards", "fresh42").replace(" -r scripts/ci/python-quality-requirements.txt", "")
            extra = re.sub(r"^          cache(?:-dependency-path)?: .*\n", "", extra, flags=re.M)
            return workflow.replace(guards, guards + extra, 1)

        pr = add_runner(PR_WORKFLOW).replace("      - scripts_guards\n", "      - scripts_guards\n      - scripts_fresh42\n", 1)
        main = add_runner(MAIN_WORKFLOW)
        registration = 'if run_check fresh42 "new"; then\necho "ran new"\nfi\n'
        extra = {"scripts/ci/checks.d/9999-new.sh": registration}
        hardening = FastCheckCiWiringTests().run_hardening_fixture
        result = hardening(pr, {MAIN_WORKFLOW.name: main}, extra_files=extra)
        self.assertEqual(result.returncode, 0, result.stderr)
        missing = hardening(pr.replace("      - scripts_fresh42\n", ""), {MAIN_WORKFLOW.name: main}, extra_files=extra)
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
        self.assertEqual(job["name"], nextest_required.GATE)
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

    def test_relay_e2e_harness_runs_once_in_its_own_required_shard(self) -> None:
        title = "TUI relay e2e harness unit tests (#5065/#5997)"
        full = list_checks(SCRIPT)
        e2e, guards = list_checks(SCRIPT, "--shard", "e2e"), list_checks(SCRIPT, "--shard", "guards")
        for result in (full, e2e, guards):
            self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(listed(e2e).count(("e2e", title)), 1)
        self.assertEqual([check for check in listed(full) if check[1] == title], [("e2e", title)])
        self.assertNotIn(title, [t for _, t in listed(guards)])
        self.assertEqual(workflow_shards(load_jobs(MAIN_WORKFLOW)).get("scripts_e2e"), "e2e")
        jobs = load_jobs()
        self.assertEqual(workflow_shards(jobs).get("scripts_e2e"), "e2e")
        judge = jobs[JUDGE_JOB]
        self.assertIn("scripts_e2e", judge["needs"])
        baseline = {name: "success" for name in judge["needs"]}
        self.assertEqual(self.run_judge(judge, {**baseline, "scripts_e2e": "failure"}), "failure")


if __name__ == "__main__":
    unittest.main()
