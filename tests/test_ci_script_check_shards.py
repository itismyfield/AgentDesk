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
        if match := re.fullmatch(r'if run_check [a-z0-9]+ "(.+)"; then', header):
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
                     ["--shard", "guards", "extra"], ["--unknown", "guards"]):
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

    def test_only_guards_install_python_source_quality_tools(self) -> None:
        lock = "scripts/ci/python-quality-requirements.txt"
        action = yaml.safe_load((REPO_ROOT / ".github/actions/script-checks-setup/action.yml").read_text())
        self.assertIn(lock, str(action))
        for path in (PR_WORKFLOW, MAIN_WORKFLOW):
            jobs = load_jobs(path)
            for job_id, shard in workflow_shards(jobs).items():
                steps = jobs[job_id]["steps"]
                setup = next(step for step in steps if step.get("uses") == "./.github/actions/script-checks-setup")
                with self.subTest(path=path, shard=shard):
                    if shard != "guards":
                        self.assertNotEqual(str(setup.get("with", {}).get("quality-tools", "")), "true")
                        self.assertNotIn(lock, str(steps))
                        continue
                    self.assertEqual(setup["with"], {"quality-tools": "true", "apt-tool": "shellcheck"})
        pins = (REPO_ROOT / lock).read_text().splitlines()
        self.assertTrue(all(re.fullmatch(r"[a-z-]+==[0-9.]+", line) for line in pins))
        self.assertLessEqual({"mypy", "ruff", "types-pyyaml"}, {line.split("==")[0] for line in pins})

    def test_each_shard_job_installs_only_its_shell_tools(self) -> None:
        expected_tools = {"guards": {"shellcheck"}, "contracts": {"zsh"}}
        for path in (PR_WORKFLOW, MAIN_WORKFLOW):
            jobs = load_jobs(path)
            for job_id, shard in workflow_shards(jobs).items():
                with self.subTest(workflow=path.name, shard=shard):
                    installed: set[str] = set()
                    for step in jobs[job_id].get("steps", []):
                        if step.get("uses") == "./.github/actions/script-checks-setup":
                            tool = str(step.get("with", {}).get("apt-tool", "")).strip()
                            if tool:
                                installed.add(tool)
                        run = str(step.get("run", ""))
                        if re.search(r"apt-get install\b", run):
                            installed.update(re.findall(r"\b(shellcheck|zsh)\b", run))
                    self.assertEqual(installed, expected_tools.get(shard, set()))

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
                                       ("contracts", "timing other shard", "true"),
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
            script.write_text(prelude + checks.split("\nif run_check contracts")[0], encoding="utf-8")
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

    def test_artifact_tokens_and_regen_git_authentication_are_scoped(self):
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

        regen = load_jobs(workflow_root / "regen-docs.yml")["regen"]
        self.assertEqual(regen["steps"][0]["with"], {"ref": "main", "fetch-depth": 0, "persist-credentials": False})
        for ref, protected, expected in (("main", True, True), ("main", False, False), ("topic", True, False)):
            self.assertEqual(eval_step_if(regen["if"], {"github.ref": f"refs/heads/{ref}", "github.ref_protected": protected}), expected)
        self.assertFalse(any("GH_TOKEN" in step.get("env", {}) for step in regen["steps"][:-1]))
        final = regen["steps"][-1]
        self.assertEqual(final["env"]["GH_TOKEN"], "${{ github.token }}")
        mock = """
git() {
  case "$1" in
    checkout|commit) return 0 ;;
    add) [[ "$*" == "add -- $REGEN_OUTPUTS" ]] ;;
    -c)
      if [[ "$5" == ls-remote ]]; then return 2; fi
      [[ "$*" == "-c credential.helper= -c credential.helper=!gh auth git-credential push -u origin regen-docs/abcdef0" ]]
      [[ "$GH_TOKEN" == mock-token ]]
      echo push
      ;;
    *) return 3 ;;
  esac
}
gh() {
  [[ "$1 $2" == 'pr create' && "$GH_TOKEN" == mock-token ]]
  [[ "$*" == *"--title chore: daily "*"--body Automated daily "* ]]
  echo open
}
"""
        done = subprocess.run(["bash", "--noprofile", "--norc", "-e", "-c", mock + final["run"]], check=False,
                              capture_output=True, text=True, env=clean_env(
                                  REGEN_OUTPUTS="example.md scripts/example.json",
                                  GH_TOKEN="mock-token", BASE_SHA="abcdef0" + "1" * 33, SERVER_URL="https://github.example", REPOSITORY="owner/repo",
                              ))
        self.assertEqual(done.returncode, 0, done.stderr)
        self.assertEqual(done.stdout.splitlines(), ["push", "open"])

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
        wiring = FastCheckCiWiringTests()
        fixture = {"extra_workflows": {MAIN_WORKFLOW.name: main}, "extra_files": extra}
        incomplete = wiring.run_hardening_fixture(pr, **fixture)
        self.assertNotEqual(incomplete.returncode, 0)
        self.assertIn("required needs closure", incomplete.stderr)
        guard = "      (needs.scripts_guards.result == 'success' || needs.scripts_guards.result == 'skipped') &&\n"
        pr = pr.replace(", scripts_guards,", ", scripts_fresh42, scripts_guards,")
        pr = pr.replace(guard, guard.replace("guards", "fresh42") + guard)
        gate = (REPO_ROOT / "scripts/check-ci-runner-hardening.sh").read_text()

        def hardening(workflow):
            return wiring._run_hardening_with_repinned_pr_nextest_job(
                gate, workflow, "rust_scope", "rust_tests", **fixture)

        result = hardening(pr)
        self.assertEqual(result.returncode, 0, result.stderr)
        missing = hardening(pr.replace("      - scripts_fresh42\n", ""))
        self.assertNotEqual(missing.returncode, 0)
        self.assertIn("required_contexts must retain its exact judge, pins and needs", missing.stderr)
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
            subprocess.run([sys.executable, str(sync)], cwd=root, check=True)
            self.assertIn("needs.scripts_fresh42.result", (root / doc).read_text())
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

    def test_relay_e2e_harness_runs_once_in_a_required_shard(self) -> None:
        title = "TUI relay e2e harness unit tests (#5065/#5997)"
        full = list_checks(SCRIPT)
        self.assertEqual([check for check in listed(full) if check[1] == title], [("guards", title)])
        self.assertEqual(workflow_shards(load_jobs(MAIN_WORKFLOW)).get("scripts_guards"), "guards")
        jobs = load_jobs()
        self.assertEqual(workflow_shards(jobs).get("scripts_guards"), "guards")
        judge = jobs[JUDGE_JOB]
        self.assertIn("scripts_guards", judge["needs"])
        baseline = {name: "success" for name in judge["needs"]}
        self.assertEqual(self.run_judge(judge, {**baseline, "scripts_guards": "failure"}), "failure")


if __name__ == "__main__":
    unittest.main()
