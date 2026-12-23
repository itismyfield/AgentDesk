"""Static contracts for the PR fast-compile and retained test lanes."""

from __future__ import annotations

import functools
import hashlib
import itertools
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import unittest
from unittest import mock
from pathlib import Path, PurePosixPath

import yaml

from scripts.ci.check_action_pins import action_pin, audit_pins, pinned_action
from scripts.ci.nextest_required import SCRIPT_JOBS
from scripts.ci.script_check_registry import registry_text


REPO_ROOT = Path(__file__).resolve().parents[1]
PR_WORKFLOW = REPO_ROOT / ".github/workflows/ci-pr.yml"
# PG15 exact-proof ids file -> the workspace package whose lib binary runs it (None: the root package).
PG15_LANES = {"scripts/ci/pg15_required_runtime_ids.txt": "adk-runtime"}
# The gate pin as the workflow holds it; fixtures that edit the gate swap this value for the edited hash.
CI_RUNNER_HARDENING_SHA256 = re.search(
    r"pin scripts/check-ci-runner-hardening\.sh ([0-9a-f]{64})", PR_WORKFLOW.read_text(encoding="utf-8")
).group(1)
NESTED_CHECKER_STUB = "import sys\nassert sys.argv[1:] == ['check'], 'nested checker must receive check'\n"

LABEL_GATE = "github.event.action != 'labeled' || github.event.label.name == 'ci-retest'"
CHANGES_IF = f"${{{{ !github.event.pull_request.draft && ({LABEL_GATE}) }}}}"
MIRROR_IF = "${{ !github.event.pull_request.draft && needs.changes.outputs.sweep_cache != 'full' && !cancelled() && needs.changes.result != 'skipped' }}"
JUDGE_IF = f"${{{{ always() && ({LABEL_GATE}) }}}}"
JUDGE_IF_LINE = f"    if: {JUDGE_IF}\n"
RUST_REQUIRED_IF = "${{ !github.event.pull_request.draft && needs.changes.outputs.sweep_cache != 'full' && !cancelled() && needs.changes.outputs.relay_authority_mutations == 'true' }}"
_LINT_FILTER = (
    "${{ !github.event.pull_request.draft && needs.changes.outputs.sweep_cache != 'full' && (needs.changes.outputs.rust_or_policy == 'true' || "
    "needs.changes.outputs.relay_contract == 'true') }}"
)
FILTER_BLOCK_HEADER = re.compile(r"^            \w+:$", re.M)
CROSS_OS_CONSUMER_SCRIPT = REPO_ROOT / "scripts/cross_os_consumer_paths.py"
CFG_SHIM_CONSUMERS = (
    "src/services/discord/turn_bridge/mod.rs",
    "src/services/discord/outbound/delivery_record.rs",
    "src/services/discord/router/message_handler.rs",
    "src/services/discord/router/message_handler/watchdog.rs",
    "src/services/discord/router/intake_dispatch/tests.rs",
    "src/services/discord/runtime_bootstrap/recovery_flush.rs",
    "src/services/discord/turn_finalizer.rs",
    "src/services/discord/destructive_cancel_gate.rs",
    "src/services/discord/placeholder_live_events/tests.rs",
    "src/services/discord/tui_prompt_relay/tests.rs",
    "src/services/discord/tui_prompt_relay/relay_ownership.rs",
    "src/services/discord/tui_prompt_relay/synthetic_start/claim.rs",
)
UNREACHABLE_RUST_FILES = (
    ("src/services/discord/turn_finalizer/transcript_lines/provider_output_guard_tests.rs",
     "src/services/discord/turn_finalizer/transcript_lines/tests.rs"),
)
MAIN_WORKFLOW = REPO_ROOT / ".github/workflows/ci-main.yml"
FAKE_WORKFLOW = MAIN_WORKFLOW.with_name("fake-e2e.yml")
WARM_WORKFLOW = REPO_ROOT / ".github/workflows/ci-windows-cache-warm.yml"
LINUX_WARM_WORKFLOW = WARM_WORKFLOW.with_name("ci-linux-cache-warm.yml")
NIGHTLY_WORKFLOW = REPO_ROOT / ".github/workflows/ci-nightly.yml"
SCCACHE_ACTION = Path(".github/actions/sccache-or-nothing/action.yml")
PR_NEXTEST_SETUP = Path(".github/actions/pr-nextest-setup/action.yml")
SCRIPT_CHECKS_SETUP = Path(".github/actions/script-checks-setup/action.yml")
PR_SCRIPTS_RUNNER = (
    "${{ fromJSON(github.event_name == 'pull_request' && "
    "github.event.pull_request.head.repo.full_name == github.repository && "
    "github.event.pull_request.user.login != 'dependabot[bot]' && github.actor != 'dependabot[bot]' && "
    "vars.ADK_CI_SCRIPTS_RUNNER == 'self-hosted' && "
    "'[\"self-hosted\",\"linux\",\"x64\",\"adk-test\"]' || '[\"ubuntu-24.04\"]') }}"
)
def _pr_script_tool_setup(tool: str) -> str:
    return (
        f"if ! command -v {tool} >/dev/null; "
        'then sources=(); if [[ "$RUNNER_ENVIRONMENT" == github-hosted ]]; then '
        'sources=(-o Dir::Etc::sourcelist=/etc/apt/sources.list.d/ubuntu.sources -o Dir::Etc::sourceparts=-); fi; '
        '(sudo apt-get update "${sources[@]}" || sudo apt-get update "${sources[@]}") && '
        f'sudo apt-get install "${{sources[@]}}" -y {tool}; fi'
    )


PR_SCRIPT_TOOLS_SETUP = {
    "scripts_guards": _pr_script_tool_setup("shellcheck"),
    "scripts_contracts": _pr_script_tool_setup("zsh"),
}
FAST_CHECKS = ("fake_e2e", "lint", *sorted(SCRIPT_JOBS), "dashboard", "test_non_lib")
PR_NEXTEST_WIRING = "scripts/ci/pr_nextest_wiring.rb"
PR_NEXTEST_WORKER = "scripts/ci/nextest-pr-worker.sh"
RUNNER_MEMORY_OBSERVER_NAMES = {
    "Start runner memory sampler", "Begin runner memory step",
    "End runner memory step", "Summarize runner memory", "Upload runner memory",
    "Save runner memory checkpoint", "Upload runner memory checkpoint",
}


def job_block(workflow: str, job_name: str) -> str:
    marker = re.compile(rf"^  {re.escape(job_name)}:\n", re.MULTILINE)
    match = marker.search(workflow)
    if match is None:
        raise AssertionError(f"missing workflow job: {job_name}")
    next_job = re.compile(r"^  [A-Za-z0-9_-]+:\n", re.MULTILINE).search(
        workflow, match.end()
    )
    return workflow[match.start() : next_job.start() if next_job else len(workflow)]


def step_block(job: str, step_name: str) -> str:
    marker = re.compile(rf"^      - name: {re.escape(step_name)}\n", re.MULTILINE)
    match = marker.search(job)
    if match is None:
        raise AssertionError(f"missing workflow step: {step_name}")
    next_step = re.compile(r"^      - (?:name:|uses:)", re.MULTILINE).search(
        job, match.end()
    )
    return job[match.start() : next_step.start() if next_step else len(job)]


def replace_job_if(job: str, condition: str) -> str:
    return re.sub(r"(?m)^    if: .*\n(?:^      .*\n)*", f"    if: {condition}\n", job, count=1)


_STEP_IF_TOKEN = re.compile(
    r"\s*(?:('(?:[^']|'')*')|(&&|\|\||==|!=|!|\(|\))|([A-Za-z_][\w.-]*(?:\(\))?))"
)


def eval_step_if(condition: object, context: dict[str, str]) -> bool:
    """Evaluate a step `if:` built from literals, ==/!=, !/&&/|| and `context` paths.

    Status functions are true because the steps before the gate succeeded.
    """
    if condition is None or isinstance(condition, bool):
        return condition is not False
    return bool(eval_expression(condition, context))


def eval_expression(condition: object, context: dict[str, object]) -> object:
    """The value of an expression, keeping Actions' `a && b || c` operand result."""
    expr = str(condition).strip()
    if expr.startswith("${{") and expr.endswith("}}"):
        expr = expr[3:-2].strip()
    python, pos = [], 0
    while pos < len(expr):
        match = _STEP_IF_TOKEN.match(expr, pos)
        if match is None:
            raise AssertionError(f"unsupported step condition: {condition!r}")
        literal, op, name = match.groups()
        if literal is not None:
            python.append(repr(literal[1:-1].replace("''", "'")))
        elif op is not None:
            python.append({"&&": " and ", "||": " or ", "!": " not "}.get(op, op))
        elif name in ("true", "false"):
            python.append(str(name == "true"))
        elif name in ("always()", "success()"):
            python.append("True")
        elif name == "needs.changes.outputs.sweep_cache":
            python.append(repr(context.get(name, "")))
        elif name in context:
            python.append(repr(context[name]))
        else:
            raise AssertionError(f"unknown name {name!r} in step condition: {condition!r}")
        pos = match.end()
    return eval("".join(python), {"__builtins__": {}})



def replace_last(source: str, old: str, new: str) -> str:
    head, separator, tail = source.rpartition(old)
    if not separator:
        raise AssertionError(f"missing text for final replacement: {old!r}")
    return head + new + tail


def comment_out_in_filter(workflow: str, block: str, selector: str) -> str:
    """Restrict edits to the named filter so repeated selectors in other jobs
    cannot make a missing-path regression test pass without changing its input.
    """
    head, separator, rest = workflow.partition(f"            {block}:\n")
    if not separator:
        raise AssertionError(f"missing filter block: {block!r}")
    following = FILTER_BLOCK_HEADER.search(rest)
    cut = following.start() if following else len(rest)
    body, tail = rest[:cut], rest[cut:]
    line = f"              - '{selector}'"
    if line not in body:
        raise AssertionError(f"{block!r} does not list {selector!r}")
    return head + separator + body.replace(line, f"              # - '{selector}'", 1) + tail


@functools.cache  # pure in pattern; selector mutants rematch every consumer (#8475)
def glob_matcher(pattern: str) -> re.Pattern[str]:
    """Reproduce picomatch `{dot: true}` for the shapes dorny/paths-filter resolves.

    Cross-checked against picomatch 2.3.2 over every tracked file and every
    ci-pr.yml filter pattern: identical selection for all 191 non-negated
    patterns. Negation (`!pat`) is unsupported and asserted absent below; a
    second matching oracle (pathspec/gitwildmatch) is deliberately not used,
    because two oracles for one rule means one of them is always wrong.
    """
    parts, index = [], 0
    while index < len(pattern):
        if pattern[index : index + 3] == "/**":
            parts.append("/.*" if index + 3 == len(pattern) else "(?:/.*)?")
            index += 3
        elif pattern[index : index + 3] == "**/":
            parts.append("(?:.*/)?")
            index += 3
        elif pattern[index : index + 2] == "**":
            parts.append(".*")
            index += 2
        elif pattern[index] == "*":
            parts.append("[^/]*")
            index += 1
        elif pattern[index] == "?":
            parts.append("[^/]")
            index += 1
        else:
            parts.append(re.escape(pattern[index]))
            index += 1
    return re.compile("".join(parts) + r"\Z")


def selects(patterns: list[str], path: str) -> bool:
    return any(glob_matcher(pattern).match(path) for pattern in patterns)


@functools.cache
def cross_os_walk() -> dict[str, tuple[str, ...]]:
    completed = subprocess.run(
        [sys.executable, str(CROSS_OS_CONSUMER_SCRIPT), "--format", "combined"],
        capture_output=True,
        text=True,
        check=True,
        cwd=REPO_ROOT,
    )
    return {key: tuple(value) for key, value in json.loads(completed.stdout).items()}


def workflow_paths(root: Path = REPO_ROOT) -> tuple[Path, ...]:
    workflows = root / ".github/workflows"
    return tuple(
        sorted((*workflows.glob("*.yml"), *workflows.glob("*.yaml")))
    )


def paths_filter_definitions(workflow: str) -> dict[str, list[str]]:
    parsed = yaml.safe_load(workflow)
    steps = parsed["jobs"]["changes"]["steps"]
    filter_step = next(
        step for step in steps if pinned_action(step.get("uses"), "dorny/paths-filter")
    )
    return yaml.safe_load(filter_step["with"]["filters"])


def just_recipe_commands(justfile: str, recipe_name: str) -> tuple[str, ...]:
    marker = re.compile(rf"^{re.escape(recipe_name)}:[ \t]*.*$", re.MULTILINE)
    match = marker.search(justfile)
    if match is None:
        raise AssertionError(f"missing just recipe: {recipe_name}")

    commands: list[str] = []
    for line in justfile[match.end() :].splitlines():
        if line and not line[0].isspace():
            break
        stripped = line.strip()
        if stripped and not stripped.startswith("#"):
            commands.append(" ".join(stripped.split()))
    return tuple(commands)


def rust_test_sources_module():
    sys.path.insert(0, str(REPO_ROOT / "scripts/ci"))
    import rust_test_sources
    return rust_test_sources


@functools.cache
def linux_lib_tests(package: str) -> frozenset[str]:
    return frozenset(rust_test_sources_module().compiled_lib_tests(REPO_ROOT, "linux", package))


class FastCheckCiWiringTests(unittest.TestCase):
    def test_python_quality_install_is_mandatory_on_pr_and_main(self) -> None:
        for workflow, diagnostic in ((PR_WORKFLOW, "shard job scripts_guards"),
                                     (MAIN_WORKFLOW, "must use exact script-checks setup action")):
            self.assert_hardening_workflow_edits_rejected(workflow, (
                ("scripts_guards", "Setup script checks environment", '          quality-tools: "true"\n', "", diagnostic),
                ("scripts_guards", "Setup script checks environment", '          quality-tools: "true"\n', '          quality-tools: "false"\n', diagnostic),
            ))

    def test_pr_script_tool_install_retries_apt_update_once(self) -> None:
        jobs = yaml.safe_load(PR_WORKFLOW.read_text(encoding="utf-8"))["jobs"]
        expected_tools = {"scripts_guards": "shellcheck", "scripts_contracts": "zsh"}
        for job_id in SCRIPT_JOBS:
            with self.subTest(job=job_id):
                setup = [
                    step for step in jobs[job_id]["steps"]
                    if step.get("uses") == "./.github/actions/script-checks-setup"
                ]
                self.assertEqual(len(setup), 1)
                self.assertEqual(setup[0].get("with", {}).get("apt-tool"), expected_tools.get(job_id))
        action = yaml.safe_load((REPO_ROOT / SCRIPT_CHECKS_SETUP).read_text(encoding="utf-8"))
        apt_step = next(step for step in action["runs"]["steps"] if step.get("name") == "Install apt tool")
        self.assertIn('(sudo apt-get update "${sources[@]}" || sudo apt-get update "${sources[@]}")', apt_step["run"])

    def test_pr_runner_variables_keep_fork_pull_requests_hosted(self) -> None:
        pr = yaml.safe_load(PR_WORKFLOW.read_text(encoding="utf-8"))["jobs"]
        hosted = ["ubuntu-24.04"]
        context = {
            "github.event_name": "pull_request",
            "github.repository": "owner/repo",
            "github.event.pull_request.head.repo.full_name": "fork/repo",
            "github.event.pull_request.user.login": "contributor",
            "github.actor": "contributor",
        }
        trusted = {**context, "github.event.pull_request.head.repo.full_name": "owner/repo"}
        dependabot = {**trusted, "github.event.pull_request.user.login": "dependabot[bot]"}
        bot_actor = {**trusted, "github.actor": "dependabot[bot]"}
        for job_id in SCRIPT_JOBS:
            with self.subTest(job=job_id):
                expression = pr[job_id]["runs-on"].removeprefix("${{ fromJSON(").removesuffix(") }}")
                for event, toggle, expected in (
                    (context, "self-hosted", hosted),
                    (dependabot, "self-hosted", hosted),
                    (bot_actor, "self-hosted", hosted),
                    (trusted, "", hosted),
                    (trusted, "self-hosted", ["self-hosted", "linux", "x64", "adk-test"]),
                ):
                    selected = eval_expression(expression, {**event, "vars.ADK_CI_SCRIPTS_RUNNER": toggle})
                    self.assertEqual(json.loads(selected), expected)

        plan = next(step for step in pr["rust_build"]["steps"] if step.get("id") == "plan")
        mode = plan["env"]["ADK_CI_WORKER_MODE"]
        self.assertEqual(eval_expression(mode, {**context, "vars.ADK_CI_WORKER_MODE": "wsl"}), "hosted")
        self.assertEqual(eval_expression(mode, {**trusted, "vars.ADK_CI_WORKER_MODE": ""}), "mixed")
        for event in (dependabot, bot_actor):
            self.assertEqual(eval_expression(mode, {**event, "vars.ADK_CI_WORKER_MODE": "wsl"}), "hosted")

    def test_main_push_runs_fake_discord_unless_a_sweep_was_reused(self) -> None:
        main = yaml.safe_load(MAIN_WORKFLOW.read_text(encoding="utf-8"))
        self.assertIn("main", main[True]["push"]["branches"])
        call = main["jobs"]["fake_e2e"]
        self.assertEqual(call, {
            "needs": "reuse_pr_sweep",
            "if": "${{ !cancelled() && needs.reuse_pr_sweep.outputs.reused != 'true' }}",
            "uses": "./.github/workflows/fake-e2e.yml",
        })
        for reused in ("true", "false", ""):
            with self.subTest(reused=reused):
                self.assertEqual(eval_step_if(call["if"], {
                    "cancelled()": False, "needs.reuse_pr_sweep.outputs.reused": reused,
                }), reused != "true")
        jobs = yaml.safe_load(FAKE_WORKFLOW.read_text(encoding="utf-8"))["jobs"]
        self.assertEqual(list(jobs), ["test"])
        job = jobs["test"]
        for key in ("needs", "if", "continue-on-error"):
            self.assertNotIn(key, job)
        steps = job["steps"]
        self.assertFalse([step for step in steps if "artifact" in step.get("uses", "") and "download" in step["uses"]])
        built = next(i for i, step in enumerate(steps) if step.get("run") == "bash scripts/ci/prepare-fake-e2e.sh")
        run = next(i for i, step in enumerate(steps) if "smoke_test::fake_discord::" in step.get("run", ""))
        self.assertLess(built, run)
        self.assertEqual(steps[run]["timeout-minutes"], 5)

    def test_fake_discord_gates_on_rust_changes_and_caches_cargo_and_previous_binary(self) -> None:
        jobs = yaml.safe_load(PR_WORKFLOW.read_text(encoding="utf-8"))["jobs"]
        call = jobs["fake_e2e"]
        self.assertEqual(call["needs"], "changes")
        self.assertEqual(call["uses"], "./.github/workflows/fake-e2e.yml")
        self.assertFalse(eval_step_if(call["if"], {
            "github.event.pull_request.draft": False,
            "needs.changes.outputs.sweep_cache": "",
            "needs.changes.outputs.rust_tests": "false",
        }))
        self.assertFalse(eval_step_if(call["if"], {
            "github.event.pull_request.draft": False,
            "needs.changes.outputs.sweep_cache": "full",
            "needs.changes.outputs.rust_tests": "true",
        }))
        self.assertFalse(eval_step_if(call["if"], {
            "github.event.pull_request.draft": False,
            "needs.changes.outputs.sweep_cache": "sweep",
            "needs.changes.outputs.rust_tests": "true",
        }))
        self.assertTrue(eval_step_if(call["if"], {
            "github.event.pull_request.draft": False,
            "needs.changes.outputs.sweep_cache": "",
            "needs.changes.outputs.rust_tests": "true",
        }))
        self.assertIn("fake_e2e", jobs["required_contexts"]["needs"])
        fake_jobs = yaml.safe_load(FAKE_WORKFLOW.read_text(encoding="utf-8"))["jobs"]
        for job in fake_jobs.values():
            self.assertNotIn("continue-on-error", job)
        steps = fake_jobs["test"]["steps"]
        rust_cache = next(step for step in steps if pinned_action(step.get("uses"), "Swatinem/rust-cache"))
        self.assertEqual(rust_cache["with"], {
            "cmd-format": "env -u RUSTC_WRAPPER {0}",
            "cache-targets": True,
            "cache-bin": False,
            "shared-key": "cargo-target-debug0-v1",
            "save-if": False,
        })
        built = next(i for i, step in enumerate(steps) if step.get("run") == "bash scripts/ci/prepare-fake-e2e.sh")
        upload = steps[built + 1]
        self.assertTrue(pinned_action(upload.get("uses"), "actions/upload-artifact"))
        for event, uploads in (("pull_request", True), ("push", False)):
            self.assertEqual(eval_step_if(upload["if"], {"github.event_name": event}), uploads)
        self.assertEqual(upload["with"], {
            "name": "fake-e2e-agentdesk",
            "path": "${{ runner.temp }}/fake-e2e-bin/agentdesk",
            "if-no-files-found": "error",
            "retention-days": 1,
            "overwrite": True,
        })
        prev_cache = next(step for step in steps if step.get("id") == "prev_bin_cache")
        self.assertTrue(pinned_action(prev_cache.get("uses"), "actions/cache"))
        self.assertEqual(prev_cache["with"], {
            "path": "${{ runner.temp }}/fake-e2e-bin/previous/agentdesk",
            "key": "fake-e2e-prev-ubuntu-24.04-rust-1.94.1-9bbeae3e597b78b03e495d9a227dfdac708e8da8",
        })
        prev_checkout = next(step for step in steps if step.get("with", {}).get("path") == "previous")
        prev_build = next(step for step in steps if step.get("working-directory") == "previous")
        for step in (prev_checkout, prev_build):
            self.assertEqual(step["if"], "steps.prev_bin_cache.outputs.cache-hit != 'true'")
            self.assertFalse(eval_step_if(step["if"], {"steps.prev_bin_cache.outputs.cache-hit": "true"}))
            self.assertTrue(eval_step_if(step["if"], {"steps.prev_bin_cache.outputs.cache-hit": ""}))

    def test_pr_nextest_plan_upload_does_not_recompress_archive(self) -> None:
        steps = yaml.safe_load(PR_WORKFLOW.read_text(encoding="utf-8"))["jobs"]["rust_build"]["steps"]
        upload = next(step for step in steps if step.get("name") == "Upload nextest plan")
        self.assertTrue(pinned_action(upload["uses"], "actions/upload-artifact"))
        self.assertEqual(upload["with"]["name"], "nextest-plan")
        self.assertEqual(upload["with"]["path"], "${{ runner.temp }}/nextest")
        self.assertEqual(upload["with"].get("compression-level"), 0)

    def test_pr_nextest_connection_matches_the_runner_postgres_port(self) -> None:
        action = yaml.safe_load((REPO_ROOT / PR_NEXTEST_SETUP).read_text(encoding="utf-8"))
        setup = next(step["run"] for step in action["runs"]["steps"]
                     if step["name"] == "Configure PostgreSQL connection")
        with tempfile.TemporaryDirectory() as temp:
            github_env = Path(temp) / "env"
            for configured_port, expected_port in (("", "5432"), ("55432", "55432")):
                github_env.write_text("", encoding="utf-8")
                subprocess.run(["bash", "-e", "-c", setup], check=True, env={
                    **os.environ, "GITHUB_ENV": str(github_env), "POSTGRES_SERVICE_PORT": configured_port,
                })
                self.assertEqual(github_env.read_text(encoding="utf-8").splitlines(), [
                    f"PGPORT={expected_port}",
                    f"POSTGRES_TEST_DATABASE_URL_BASE=postgresql://postgres:postgres@127.0.0.1:{expected_port}",
                ])

    def test_draft_pr_defers_every_runner_except_the_required_judge(self) -> None:
        document = yaml.safe_load(PR_WORKFLOW.read_text(encoding="utf-8"))
        self.assertEqual(document[True]["pull_request"], {
            "types": ["opened", "synchronize", "reopened", "ready_for_review", "labeled"],
        })
        for job_id, job in document["jobs"].items():
            if job_id == "required_contexts":
                continue
            condition = job["if"]
            self.assertTrue(condition.startswith("${{ !github.event.pull_request.draft"), job_id)
            for cancelled in (False, True):
                for output in ("true", "false", ""):
                    context = {name: output for name in re.findall(r"needs\.changes\.outputs\.\w+", condition)}
                    context.update({name: "success" for name in re.findall(r"needs\.\w+\.result", condition)})
                    context.update({"cancelled()": cancelled,
                                    "needs.rust_build.outputs.scope_workers": "[0]",
                                    "github.event.action": "opened", "github.event.label.name": "",
                                    "github.event.pull_request.draft": True})
                    self.assertFalse(eval_step_if(condition, context), job_id)
                    context["github.event.pull_request.draft"] = False
                    original = condition[3:-2].strip().removeprefix("!github.event.pull_request.draft")
                    original = original.removeprefix(" && ") or "true"
                    self.assertEqual(eval_step_if(condition, context), eval_step_if(original, context), job_id)

    def test_only_the_ci_retest_label_runs_the_workflow(self) -> None:
        document = yaml.safe_load(PR_WORKFLOW.read_text(encoding="utf-8"))
        jobs = document["jobs"]

        def group(context: dict[str, object]) -> str:
            source = document["concurrency"]["group"].replace("format('-ignore-{0}', github.run_id)", "'-ignore-77'")
            return re.sub(r"\$\{\{.*?\}\}", lambda match: str(eval_expression(match[0], context)), source)

        for action, label, runs in (("opened", "", True), ("synchronize", "", True), ("reopened", "", True),
                                    ("ready_for_review", "", True), ("labeled", "ci-retest", True), ("labeled", "bug", False)):
            with self.subTest(action=action, label=label):
                context = {"github.repository": "o/r", "github.event.pull_request.number": 7, "github.ref": "refs/pull/7/merge",
                           "github.event.pull_request.draft": False, "github.event.action": action,
                           "github.event.label.name": label, "cancelled()": False}
                self.assertEqual(group(context), "ci-pr-o/r-7" + ("" if runs else "-ignore-77"))
                self.assertEqual(eval_step_if(jobs["changes"]["if"], context), runs)
                self.assertEqual(eval_step_if(jobs["required_contexts"]["if"], context), runs)
                self.assertEqual(eval_expression(jobs["required_contexts"]["name"], context) == "CI required", runs)
                if runs:
                    continue
                for job_id, job in jobs.items():
                    if re.search(r"\b(?:always|cancelled)\(\)", job["if"]):
                        skipped = {name: "" if ".outputs." in name else "skipped" for name in re.findall(r"needs\.[\w.]+", job["if"])}
                        self.assertFalse(eval_step_if(job["if"], {**context, **skipped}), job_id)

    def test_draft_judge_fails_before_checkout_and_leaves_ready_judgment_intact(self) -> None:
        judge = yaml.safe_load(PR_WORKFLOW.read_text(encoding="utf-8"))["jobs"]["required_contexts"]
        self.assertEqual(judge["if"], JUDGE_IF)
        draft, checkout = judge["steps"][:2]
        self.assertEqual(draft["name"], "Reject draft PR")
        self.assertEqual(draft["if"], "github.event.pull_request.draft")
        self.assertTrue(pinned_action(checkout.get("uses"), "actions/checkout"))
        self.assertEqual(checkout, {"uses": checkout["uses"], "with": {"persist-credentials": False}})
        self.assertNotIn("continue-on-error", draft)
        for is_draft in (True, False):
            self.assertEqual(eval_step_if(draft["if"], {"github.event.pull_request.draft": is_draft}), is_draft)
        result = subprocess.run(["bash", "-e", "-c", draft["run"]], capture_output=True, text=True,
                                env={**os.environ, **draft["env"]})
        self.assertEqual(result.returncode, 1)
        self.assertEqual(result.stdout, "draft PR: CI runs when the PR is marked ready for review\n")

    def test_hardening_rejects_missing_draft_job_guard_and_draft_failure(self) -> None:
        workflow = PR_WORKFLOW.read_text(encoding="utf-8")
        for job_id in ("changes", "required_contexts"):
            job = job_block(workflow, job_id)
            if job_id == "required_contexts":
                changed = job.replace(step_block(job, "Reject draft PR"), "", 1)
            else:
                changed = job.replace("!github.event.pull_request.draft && ", "", 1)
            with self.subTest(job=job_id):
                self.assertNotEqual(job, changed)
                result = self.run_hardening_fixture(workflow.replace(job, changed, 1))
                self.assertNotEqual(result.returncode, 0, result.stderr)

    def test_large_file_guard_uses_nul_delimited_tracked_paths(self) -> None:
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            (root / "scripts").symlink_to(REPO_ROOT / "scripts", target_is_directory=True)
            env = {"PATH": os.environ["PATH"], "HOME": temp}

            def git(*args: str) -> None:
                subprocess.run(["git", *args], cwd=root, env=env, check=True)

            def run_guard(label: str) -> subprocess.CompletedProcess[str]:
                trace = root / f"{label}.json"
                result = subprocess.run(
                    ["./scripts/ci-script-checks.sh", "--check", "Large file guard"],
                    cwd=root, capture_output=True, text=True,
                    env={**env, "GIT_TRACE2_EVENT": str(trace)},
                )
                events = map(json.loads, trace.read_bytes().splitlines())
                with self.subTest(label=label):
                    self.assertEqual(sum(event["event"] == "start" for event in events), 1)
                return result

            limit = 10 * 1024 * 1024
            exact, large = root / "at limit", root / "over limit\nwith\ttab"
            exact.write_bytes(bytes(limit))
            large.write_bytes(bytes(limit + 1))
            (root / "untracked").write_bytes(bytes(limit + 1))
            git("init", "-q")
            git("add", exact.name, large.name)
            self.assertNotEqual(run_guard("missing-head").returncode, 0)
            git("-c", "user.name=CI", "-c", "user.email=ci@example.org", "commit", "-qm", "fixture")
            large.write_bytes(b"smaller checkout")
            rejected = run_guard("oversize")
            self.assertEqual(rejected.returncode, 1, rejected.stderr)
            self.assertIn(f"ERROR: tracked file exceeds 10 MiB: {large.name} ({limit + 1} bytes)\n", rejected.stdout)
            large.unlink()
            accepted = run_guard("at-limit")
            self.assertEqual(accepted.returncode, 0, accepted.stderr)

    def test_verified_skip_is_shared_by_independent_rust_jobs_and_mirrors(self) -> None:
        jobs = yaml.safe_load(PR_WORKFLOW.read_text(encoding="utf-8"))["jobs"]
        verified = ("steps.comment_only.outcome == 'success' && "
                    "steps.comment_only.outputs.comment_only == 'true' && "
                    "steps.comment_only.outputs.rust_tests_skip == 'true'")
        outputs = jobs["changes"]["outputs"]
        self.assertEqual(outputs["rust_tests_skip"], "${{ " + verified + " && 'true' || 'false' }}")
        lint_verified = verified.replace("outputs.rust_tests_skip", "outputs.rust_lint_skip")
        for name in ("rust_or_policy", "rust_compile"):
            self.assertEqual(outputs[name], "${{ " + lint_verified + " && 'false' || steps.filter.outputs." + name + " }}")
        for name, needs in (("relay_authority_mutations", "changes"),):
            with self.subTest(job=name):
                self.assertEqual(jobs[name]["needs"], needs)
                self.assertEqual(jobs[name]["if"], RUST_REQUIRED_IF)
                for selected in ("true", "false", "", None):
                    self.assertEqual(eval_step_if(jobs[name]["if"], {
                        "cancelled()": False, "github.event.pull_request.draft": False, "needs.changes.outputs.relay_authority_mutations": selected,
                    }), selected == "true")

    def test_rust_comment_skip_retains_compile_and_lint_checks(self) -> None:
        outputs = yaml.safe_load(PR_WORKFLOW.read_text(encoding="utf-8"))["jobs"]["changes"]["outputs"]
        cases = (("rust comments", "false", "success", "true", True),
                 ("missing lint proof", None, "success", "true", True),
                 ("empty lint proof", "", "success", "true", True),
                 ("failed gate", "true", "failure", "true", True),
                 ("not comment only", "true", "success", "false", True),
                 ("docs and YAML", "true", "success", "true", False))
        for name in ("rust_or_policy", "rust_compile"):
            expression = "(" + outputs[name][3:-2] + ") == 'true'"
            for case, lint_skip, outcome, comment_only, selected in cases:
                with self.subTest(output=name, case=case):
                    self.assertEqual(eval_step_if(expression, {
                        "steps.comment_only.outcome": outcome,
                        "steps.comment_only.outputs.comment_only": comment_only,
                        "steps.comment_only.outputs.rust_tests_skip": "true",
                        "steps.comment_only.outputs.rust_lint_skip": lint_skip,
                        "steps.filter.outputs." + name: "true",
                    }), selected)

    def test_pr_lint_runner_is_the_ubuntu_compile_and_policy_lane(self) -> None:
        workflow = PR_WORKFLOW.read_text(encoding="utf-8")
        jobs = yaml.safe_load(workflow)["jobs"]
        self.assertNotIn("check_fast", jobs)
        job = jobs["lint"]

        self.assertEqual(job["name"], "Lint runner")
        self.assertEqual(job["runs-on"], "ubuntu-24.04")
        self.assertEqual(job["if"], _LINT_FILTER)
        # Clippy compiles every target with the explicit CI feature set.
        self.assertEqual(
            [line.strip() for step in job["steps"] if step.get("name") not in RUNNER_MEMORY_OBSERVER_NAMES
             for line in str(step.get("run", "")).splitlines() if line.strip()],
            [
                "just fmt-check",
                "set -o pipefail",
                "mkdir -p target/clippy-observation",
                "cargo clippy --workspace --all-targets --features adk-base/test-support --message-format=json -- -W clippy::all | tee target/clippy-observation/diagnostics.jsonl",
                'python3 scripts/check_clippy_warning_count.py --input target/clippy-observation/diagnostics.jsonl --output target/clippy-observation/report.json --diff-base HEAD^1',
                "sccache --show-stats || true",
            ],
        )
        self.assertNotIn("continue-on-error", job)
        for step in job["steps"]:
            if step.get("name") in RUNNER_MEMORY_OBSERVER_NAMES:
                self.assertIs(step.get("continue-on-error"), True)
            else:
                self.assertNotIn("continue-on-error", step)

    def test_failed_test_replay_is_pr_only_and_uses_read_only_actions(self):
        jobs = yaml.safe_load(PR_WORKFLOW.read_text())["jobs"]
        for job_id in ("rust_tests", "rust_scope"):
            job = jobs[job_id]
            self.assertEqual(job.get("permissions"), {"contents": "read", "actions": "read"})
            step = next(s for s in job["steps"] if s.get("name") == "Run planned tests")
            self.assertEqual(step["env"]["BASE_SHA"], "${{ github.event.pull_request.base.sha }}")
            self.assertEqual(step["env"]["GH_TOKEN"], "${{ github.token }}")
        self.assertNotIn("nextest-pr-worker.sh", MAIN_WORKFLOW.read_text())

    def test_nextest_jobs_reject_fail_open_and_artifact_mutants_after_repin(self) -> None:
        workflow = PR_WORKFLOW.read_text(encoding="utf-8")
        hardening = (REPO_ROOT / "scripts/check-ci-runner-hardening.sh").read_text()
        mutants = (
            ("rust_build", "if: ${{ !github.event.pull_request.draft && needs.changes.outputs.sweep_cache != 'full' && !cancelled() && needs.changes.outputs.rust_build == 'true' }}", "if: ${{ !github.event.pull_request.draft && needs.changes.outputs.sweep_cache != 'full' && !cancelled() }}", "required needs closure"),
            ("rust_build", "          nextest_phase selector python3 scripts/ci/nextest_ci.py selector-audit --plan \"$NEXTEST_DIR/plan/plan.json\"\n", "", "exact cargo/test command list"),
            ("rust_build", "          name: nextest-plan\n", "          name: nextest-plan-copy\n", "artifact uploads"),
            ("rust_scope", "BASE_SHA: ${{ github.event.pull_request.base.sha }}", "BASE_SHA: ${{ github.sha }}", "step env"),
            ("rust_tests", "actions: read", "actions: write", "read-only"),
            ("rust_scope", "fail-fast: false", "fail-fast: true", "matrix"),
            ("rust_tests", "include: ${{ fromJSON(needs.rust_build.outputs.full_workers) }}", "worker: [0, 1, 2, 3, 4]", "matrix"),
            ("rust_tests", "-attempt-${{ github.run_attempt }}", "", "artifact uploads"),
            ("test_evidence", "python3 scripts/ci/nextest_ci.py collect-results", "python3 scripts/ci/nextest_ci.py --help", "exact cargo/test command list"),
            ("test_evidence", "    needs: [changes, rust_build, rust_scope, rust_tests]\n", "    needs: [changes, rust_build, rust_tests]\n", "exact needs"),
            ("base_compare", step_block(job_block(workflow, "base_compare"), "Compare tests with the comparison base"), "", 'exactly one "Compare tests with the comparison base"'),
            ("base_compare", " && needs.changes.outputs.rust_tests == 'true'", "", "required needs closure"),
            ("base_compare", step_block(job_block(workflow, "base_compare"), "Verify compiled Rust test inventory"), "", 'exactly one "Verify compiled Rust test inventory"'),
            ("base_compare", '          python3 scripts/check_relay_authority_contract.py --nextest-list "$NEXTEST_DIR/universe.json"\n', "", "exact cargo/test command list"),
            ("rust_scope", "needs: [changes, rust_build,", "needs: [changes, rust_build, base_compare,", "exact needs"),
            ("rust_build", "--retry-mode all-once", "--retry-mode policy", "exact cargo/test command list"),
            ("rust_build", "--workers 12", "--workers 6", "exact cargo/test command list"),
            # Without CI Main's JUnit times the plan silently splits by test count again.
            ("rust_build", ' "${timings[@]}"\n', "\n", "exact cargo/test command list"),
            ("rust_build", '          source scripts/ci/nextest-timing-prefetch.sh "$RUNNER_TEMP"\n', "", "exact cargo/test command list"),
            ("rust_build", "          nextest_timing_join\n", "", "exact cargo/test command list"),
            ("rust_build", ' --sha "$GITHUB_SHA" --scope', ' --sha "$PR_HEAD_SHA" --scope', "exact cargo/test command list"),
            ("rust_build", '          mapfile -t archives < "$NEXTEST_DIR/archive-args"\n', "", "exact cargo/test command list"),
            ("rust_build", '"${archives[@]}" --workers', '--archive "$NEXTEST_DIR/lib-tests.tar.zst" --workers', "exact cargo/test command list"),
        )
        for job_id, old, new, reason in mutants:
            with self.subTest(job=job_id, mutation=old):
                original = job_block(workflow, job_id)
                changed = original.replace(old, new, 1)
                self.assertNotEqual(changed, original)
                mutated = workflow.replace(original, changed, 1)
                result = self._run_hardening_with_repinned_pr_nextest_job(hardening, mutated, job_id)
                self.assertNotEqual(result.returncode, 0)
                self.assertIn(reason, result.stderr)
        prefetch_path = "scripts/ci/nextest-timing-prefetch.sh"
        prefetch = (REPO_ROOT / prefetch_path).read_text(encoding="utf-8")
        changed_prefetch = prefetch.replace('wait "$_nextest_fetch_pid" || status=$?', "true", 1)
        self.assertNotEqual(prefetch, changed_prefetch)
        result = self.run_hardening_fixture(workflow, extra_files={prefetch_path: changed_prefetch})
        self.assertNotEqual(result.returncode, 0)
        self.assertIn(f"{prefetch_path} content hash mismatch", result.stderr)

        worker = (REPO_ROOT / PR_NEXTEST_WORKER).read_text(encoding="utf-8")
        changed_worker = worker.replace(" || code=$?", " || true", 1)
        self.assertNotEqual(worker, changed_worker)
        result = self.run_hardening_fixture(workflow, extra_files={PR_NEXTEST_WORKER: changed_worker})
        self.assertNotEqual(result.returncode, 0)
        self.assertIn(f"{PR_NEXTEST_WORKER} content hash mismatch", result.stderr)

        # Main pins its full sweep and keeps the baseline available to the PR comparison job.
        main = MAIN_WORKFLOW.read_text(encoding="utf-8")
        main_mutants = (
            ("rust_tests", "worker: ${{ fromJSON(needs.rust_build.outputs.workers) }}", "worker: [0, 1, 2, 3, 4, 5]", "main rust_tests must retain the full sweep job"),
            ("rust_tests", "    needs: rust_build\n", "    needs: [rust_build, scripts]\n", "main rust_tests must keep needs"),
            ("test_evidence", "    needs: [rust_build, rust_tests]\n", "    needs: rust_build\n", "main test_evidence must keep needs"),
            ("rust_build", "          retention-days: 14\n", "          retention-days: 3\n", "nextest-baseline for 14 days"),
            ("rust_build", "--retry-mode all-once", "--retry-mode policy", "main rust_build must retain the full sweep job"),
        )
        for job_id, old, new, reason in main_mutants:
            with self.subTest(main_job=job_id, mutation=old):
                original = job_block(main, job_id)
                changed = original.replace(old, new, 1)
                self.assertNotEqual(changed, original)
                result = self.run_hardening_fixture(workflow, extra_workflows={"ci-main.yml": main.replace(original, changed, 1)})
                self.assertNotEqual(result.returncode, 0)
                self.assertIn(reason, result.stderr)
        # Nightly has its own six-worker sweep and strict retry policy.
        nightly = NIGHTLY_WORKFLOW.read_text(encoding="utf-8")
        nightly_mutants = (
            ("rust_tests", "worker: [0, 1, 2, 3, 4, 5]", "worker: [0, 1]", "nightly rust_tests must retain the full sweep job"),
            ("rust_build", "--retry-mode policy", "--retry-mode all-once", "nightly rust_build must retain the full sweep job"),
            ("postgres_full", "cargo test --test e2e -- --test-threads=1", "cargo test --lib high_risk_recovery:: -- --test-threads=1",
             "nightly lib tests run only in"),
        )
        for job_id, old, new, reason in nightly_mutants:
            with self.subTest(nightly_job=job_id, mutation=old):
                original = job_block(nightly, job_id)
                changed = original.replace(old, new, 1)
                self.assertNotEqual(changed, original)
                result = self.run_hardening_fixture(workflow, extra_workflows={"ci-nightly.yml": nightly.replace(original, changed, 1)})
                self.assertNotEqual(result.returncode, 0)
                self.assertIn(reason, result.stderr)

    def test_retired_targeted_lane_regressions_stay_in_the_audited_selectors(self) -> None:
        # The old test_fast and high-risk steps ran these by name; the selector audit now fails the run if one stops matching.
        selectors = (REPO_ROOT / "scripts/ci/targeted-test-selectors.txt").read_text(encoding="utf-8").split()
        for selector in (
            "services::session_forwarding",
            "task_notification",
            "services::discord::tmux::tmux_watcher::discrete_trigger_marker::tests",
            "inflight::terminal_delivery_evidence_loss::tests",
            "services::discord::turn_bridge::terminal_outcome_delivery::delivery_epilogue_tests",
            "watcher_terminal_commit_identity_mismatch_skips_without_clobbering_newer_row",
            "identity_guarded_save_rejects_stale_write_against_newer_turn",
        ):
            self.assertIn(selector, selectors)
        jobs = yaml.safe_load(PR_WORKFLOW.read_text(encoding="utf-8"))["jobs"]
        for job_id in ("rust_build", "test_evidence"):
            runs = " ".join(str(step.get("run", "")) for step in jobs[job_id]["steps"])
            self.assertIn("nextest_ci.py selector-audit --plan", runs, job_id)

    def test_pg15_owner_proof_follows_execution_gate_after_successful_build(self) -> None:
        jobs = yaml.safe_load(PR_WORKFLOW.read_text(encoding="utf-8"))["jobs"]
        self.assertEqual(jobs["pg15_owner_proof"]["needs"], ["changes", "rust_build"])
        for rust_tests in ("true", "false"):
            for result in ("success", "failure", "cancelled", "skipped"):
                context = {"github.event.pull_request.draft": False, "cancelled()": False,
                           "needs.changes.outputs.rust_tests": rust_tests, "needs.rust_build.result": result}
                with self.subTest(rust_tests=rust_tests, build=result):
                    self.assertEqual(eval_step_if(jobs["pg15_owner_proof"]["if"], context),
                                     rust_tests == "true" and result == "success")

    def test_fast_targeted_context_fails_closed_on_each_pg15_outcome_its_gate_forbids(self) -> None:
        sys.path.insert(0, str(REPO_ROOT / "scripts/ci"))
        import nextest_required
        judge = yaml.safe_load(PR_WORKFLOW.read_text(encoding="utf-8"))["jobs"]["required_contexts"]
        self.assertIn("pg15_owner_proof", judge["needs"])
        red = {
            ("true", "success"): False, ("true", "skipped"): True,
            ("true", "failure"): True, ("true", "cancelled"): True,
            ("false", "success"): False, ("false", "skipped"): False,
            ("false", "failure"): True, ("false", "cancelled"): True,
        }
        for (rust_tests, outcome), expected_red in red.items():
            n_result = "success" if rust_tests == "true" else "skipped"
            needs = {job: {"result": n_result} for job in ("rust_build", "base_compare", "rust_tests", "test_non_lib", "test_evidence")}
            needs.update(changes={"result": "success", "outputs": {"rust_build": rust_tests, "rust_tests": rust_tests}},
                         pg15_owner_proof={"result": outcome})
            with self.subTest(rust_tests=rust_tests, outcome=outcome):
                ok, lines = nextest_required.context_verdict("Fast targeted tests (ubuntu-latest)", needs)
                self.assertEqual(not ok, expected_red, lines)

    def test_pg15_owner_proof_runs_the_exact_ids_on_a_postgres_15_server(self) -> None:
        job = yaml.safe_load(PR_WORKFLOW.read_text(encoding="utf-8"))["jobs"]["pg15_owner_proof"]
        self.assertEqual(job["env"]["POSTGRES_SERVICE_IMAGE"], "postgres:15")
        names = [step.get("name") for step in job["steps"]]
        order = ["Start PostgreSQL service", "Require PostgreSQL 15 server",
                 "PostgreSQL 15 exact owner proof", "Stop PostgreSQL service"]
        self.assertEqual([name for name in names if name in order], order)

        version_step = job["steps"][names.index("Require PostgreSQL 15 server")]
        with tempfile.TemporaryDirectory() as temp:
            docker = Path(temp) / "docker"
            docker.write_text('#!/bin/sh\nprintf "%s\\n" "$FAKE_SERVER_VERSION"\n', encoding="utf-8")
            docker.chmod(0o755)
            for version, accepted in (("150019", True), ("170004", False), ("160010", False),
                                      ("1500", False), ("", False)):
                with self.subTest(server_version_num=version):
                    result = subprocess.run(
                        ["bash", "-c", version_step["run"]], capture_output=True, check=False,
                        env={**os.environ, "PATH": f"{temp}:{os.environ['PATH']}",
                             "FAKE_SERVER_VERSION": version},
                    )
                    self.assertEqual(result.returncode == 0, accepted)

        proof = job["steps"][names.index("PostgreSQL 15 exact owner proof")]
        self.assertEqual(proof["env"], {
            "ADK_LIB_TEST_ARTIFACT": "${{ runner.temp }}/lib-test-artifact",
            "BASH_ENV": "/dev/null",
        })
        lanes = {}
        for line in proof["run"].splitlines():
            words = line.split()
            lane, command = words[: words.index("--")], words[words.index("--") + 1 :]
            self.assertEqual(lane[:2], ["python3", "scripts/run_test_lane.py"])
            self.assertIn("--require-artifact", command)
            self.assertNotIn("--test-threads=1", command)
            cargo = command[command.index("cargo") : command.index("--exact")]
            lanes[lane[lane.index("--expected-ids") + 1]] = (cargo, command[command.index("--exact") + 1 :])
        # Each lib binary gets its own lane, since run_test_lane checks one libtest summary.
        self.assertEqual({path: cargo for path, (cargo, _) in lanes.items()}, {
            path: ["cargo", "test", *(["-p", package] if package else []), "--lib", "--"]
            for path, package in PG15_LANES.items()})
        for path, (_, exact) in lanes.items():
            self.assertEqual(exact, (REPO_ROOT / path).read_text(encoding="utf-8").split())

    def test_pg15_imports_the_current_run_archive_without_a_build(self) -> None:
        jobs = yaml.safe_load(PR_WORKFLOW.read_text())["jobs"]
        job = jobs["pg15_owner_proof"]
        self.assertEqual(job["needs"], ["changes", "rust_build"])
        downloads = [s for s in job["steps"] if s.get("uses", "").startswith("actions/download-artifact")]
        download = action_pin(downloads, "actions/download-artifact")
        self.assertEqual(downloads, [{"name": "Download nextest plan", "uses": download,
                                     "with": {"name": "nextest-plan", "path": "${{ runner.temp }}/nextest"}}])
        names = [s.get("name") for s in job["steps"]]
        prepare = next(s for s in job["steps"] if s.get("name") == "Reuse archived lib test binary")
        self.assertLess(names.index("Download nextest plan"), names.index(prepare["name"]))
        self.assertLess(names.index(prepare["name"]), names.index("PostgreSQL 15 exact owner proof"))
        self.assertEqual(prepare["run"].split(), ["python3", "scripts/ci/lib-test-artifact.py", "prepare-nextest",
                                               "--source", '"$RUNNER_TEMP/nextest"',
                                               "--directory", '"$RUNNER_TEMP/lib-test-artifact"'])
        self.assertNotIn("continue-on-error", prepare)
        self.assertTrue(any(s.get("with", {}).get("tool") == "cargo-nextest@0.9.149" for s in job["steps"]))

    def test_lint_build_limit_reaches_the_cargo_process(self) -> None:
        for workflow in (PR_WORKFLOW, REPO_ROOT / ".github/workflows/ci-main.yml"):
            with self.subTest(workflow=workflow.name), tempfile.TemporaryDirectory() as temp:
                job = yaml.safe_load(workflow.read_text())["jobs"]["lint"]
                self.assertEqual(job.get("env", {}).get("CARGO_BUILD_JOBS"), "2")
                step = next(s for s in job["steps"] if s.get("name") == "just lint")
                self.assertNotIn("CARGO_BUILD_JOBS", step.get("env", {}))
                for tool, body in (("cargo", 'printf "%s\\n" "$CARGO_BUILD_JOBS" > "$LIMIT_LOG"'),
                                   ("python3", "exit 0")):
                    path = Path(temp) / tool
                    path.write_text("#!/bin/sh\n" + body + "\n")
                    path.chmod(0o755)
                env = {**os.environ, **job["env"], **step.get("env", {}),
                       "PATH": f"{temp}:{os.environ['PATH']}", "LIMIT_LOG": str(Path(temp) / "limit")}
                result = subprocess.run(["bash", "-e", "-c", step["run"]], cwd=temp, env=env,
                                        text=True, capture_output=True)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual((Path(temp) / "limit").read_text(), "2\n")

    def test_pg15_required_ids_are_inventoried_and_never_ledgered(self) -> None:
        ids = []
        for path, package in PG15_LANES.items():
            lane = (REPO_ROOT / path).read_text(encoding="utf-8").split()
            self.assertTrue(lane, path)
            inventoried = linux_lib_tests(package or "agentdesk")
            self.assertEqual([test_id for test_id in lane if test_id not in inventoried], [], path)
            ids += lane
        self.assertEqual(len(ids), len(set(ids)))
        ledger = (REPO_ROOT / "scripts/known_test_failures.txt").read_text(encoding="utf-8")
        patterns = [line.split("|")[1].strip() for line in ledger.splitlines()
                    if line.strip() and not line.lstrip().startswith("#") and "|" in line]
        self.assertTrue(patterns)
        self.assertEqual([(test_id, pattern) for test_id in ids for pattern in patterns
                          if test_id.startswith(pattern)], [])

    def test_pr_cross_os_lane_allows_only_targeted_writer_runtime(self) -> None:
        workflow = PR_WORKFLOW.read_text(encoding="utf-8")
        filters = paths_filter_definitions(workflow)
        for name in ("rust_or_policy", "rust_compile", "cross_os_rust"):
            with self.subTest(filter=name):
                self.assertTrue(selects(filters[name], "crates/adk-store/Cargo.toml"))
        jobs = yaml.safe_load(workflow)["jobs"]
        check, targets = jobs["check_fast_cross_os"], jobs["check_fast_cross_os_targets"]
        python_step_name = (
            "Provision Python 3.11 (tomllib owner for rust_test_sources)"
        )
        self.assertEqual(check["name"], "Fast check + non-PG tests (${{ matrix.os }})")
        self.assertEqual(targets["name"], "Windows exact targets (${{ matrix.os }})")
        for key in ("needs", "if", "runs-on", "env", "strategy"):
            self.assertEqual(targets[key], check[key], key)
        self.assertEqual(check["strategy"], {"fail-fast": False, "matrix": {"os": ["windows-latest"]}})
        self.assertEqual(
            check["if"],
            "${{ !github.event.pull_request.draft && needs.changes.outputs.sweep_cache != 'full' && needs.changes.outputs.rust_compile == 'true' && needs.changes.outputs.cross_os_rust == 'true' }}",
        )
        setup = [step.get("name", step.get("uses")) for step in check["steps"]]
        setup = setup[: setup.index("Cache Cargo dependencies") + 1]
        self.assertEqual(check["steps"][: len(setup)], targets["steps"][: len(setup)])
        self.assertLess(setup.index(python_step_name), setup.index("Install Rust toolchain"))
        python_step = check["steps"][setup.index(python_step_name)]
        self.assertTrue(pinned_action(python_step["uses"], "actions/setup-python"))
        self.assertEqual(python_step["with"]["python-version"], "3.11")

        runs = [
            (job_id, step.get("run", step.get("uses")))
            for job_id in ("check_fast_cross_os", "check_fast_cross_os_targets")
            for step in jobs[job_id]["steps"][len(setup) :]
            if step.get("name") != "sccache stats"
        ]
        self.assertEqual(
            runs,
            [
                ("check_fast_cross_os", "cargo check --workspace --all-targets"),
                ("check_fast_cross_os_targets", action_pin(targets["steps"], "taiki-e/install-action")),
                ("check_fast_cross_os_targets", "./scripts/ci/run-writer-namespace-windows-targets.sh"),
                ("check_fast_cross_os_targets",
                 "set -euo pipefail\n"
                 "cargo nextest list --lib --workspace --ignore-default-filter --message-format json > target/universe-windows.json\n"
                 "python scripts/ci/rust_test_sources.py compare --platform windows --list target/universe-windows.json --json-out target/compare-windows.json\n"),
            ],
        )
        # The Windows list must come from the Windows runner, with the pinned nextest.
        install, writer, compare = targets["steps"][len(setup) : len(setup) + 3]
        self.assertEqual(install["with"], {"tool": "cargo-nextest@0.9.149"})
        self.assertEqual((install["if"], compare["if"]), ("runner.os == 'Windows'", "runner.os == 'Windows'"))
        self.assertNotIn("continue-on-error", compare)
        self.assertEqual(writer["name"], "Writer namespace exact Windows targets")
        self.assertEqual(writer["if"], "runner.os == 'Windows'")
        self.assertEqual(writer["timeout-minutes"], 60)
        self.assertEqual(writer["shell"], "bash")
        for job_id in ("check_fast_cross_os", "check_fast_cross_os_targets"):
            self.assertNotIn("continue-on-error", jobs[job_id])
            job = job_block(workflow, job_id)
            self.assertNotRegex(job, r"(?m)^\s*cargo test\b")
            self.assertNotIn("- name: cargo test", job)
        filters = paths_filter_definitions(workflow)
        proof_paths = (
            "scripts/ci/run-writer-namespace-windows-targets.sh",
            "scripts/exact_rust_test_proof.py",
        )
        for selector in ("rust_compile", "cross_os_rust"):
            for proof_path in proof_paths:
                self.assertEqual(filters[selector].count(proof_path), 1)
        self.assertNotIn(proof_paths[1], job_block(workflow, "check_fast_cross_os_targets"))
        filter_line = f"              - '{proof_paths[0]}'"
        for mutated in (workflow.replace(filter_line, "", 1),
                        replace_last(workflow, filter_line, f"{filter_line}\n{filter_line}")):
            self.assertNotEqual(self.run_hardening_fixture(mutated).returncode, 0)

    def test_windows_nextest_consumers_follow_its_single_install(self) -> None:
        steps = yaml.safe_load(PR_WORKFLOW.read_text(encoding="utf-8"))["jobs"][
            "check_fast_cross_os_targets"
        ]["steps"]
        installs = [index for index, step in enumerate(steps) if step.get("name") == "Install cargo-nextest"]
        self.assertEqual(len(installs), 1)
        consumers = []
        for index, step in enumerate(steps):
            command = step.get("run", "")
            scripts = re.findall(r"\./(scripts/[\w/.-]+\.sh)\b", command)
            bodies = [command, *((REPO_ROOT / script).read_text(encoding="utf-8") for script in scripts)]
            if any(re.search(r"\bcargo\s+nextest\b", body) for body in bodies):
                consumers.append(index)
                with self.subTest(step=step.get("name")):
                    self.assertGreater(index, installs[0], "nextest consumer must follow its install in this job")
        self.assertEqual(len(consumers), 2)

    def test_engine_runtime_lease_and_frontier_owners_select_windows(self) -> None:
        workflow = PR_WORKFLOW.read_text(encoding="utf-8")
        filters = paths_filter_definitions(workflow)
        jobs = yaml.safe_load(workflow)["jobs"]
        for path in (
            "src/services/discord/health/state.rs",
            "src/services/discord/health/relay_state.rs",
            "src/services/discord/health/relay_state/coord.rs",
            "src/services/discord/health/relay_state/lease.rs",
            "src/services/provider_usage/pressure.rs",
        ):
            with self.subTest(path=path):
                context = {"github.event.pull_request.draft": False}
                for selector in ("rust_compile", "cross_os_rust"):
                    selected = selects(filters[selector], path)
                    self.assertTrue(selected, (selector, path))
                    context["needs.changes.outputs." + selector] = str(selected).lower()
                for job in ("check_fast_cross_os", "check_fast_cross_os_targets"):
                    self.assertTrue(eval_step_if(jobs[job]["if"], context), job)

    def test_cfg_consumers_across_src_select_windows(self) -> None:
        workflow = PR_WORKFLOW.read_text(encoding="utf-8")
        filters = paths_filter_definitions(workflow)
        consumers = cross_os_walk()["src_paths"]
        self.assertTrue(consumers)
        for selector in ("rust_compile", "cross_os_rust"):
            with self.subTest(filter=selector):
                self.assertEqual([path for path in consumers if not selects(filters[selector], path)], [])

    def test_turn_bridge_and_historical_diff_select_windows(self) -> None:
        workflow = PR_WORKFLOW.read_text(encoding="utf-8")
        filters = paths_filter_definitions(workflow)
        fixture = json.loads(
            (REPO_ROOT / "tests/fixtures/ci_cross_os_5813.json").read_text(encoding="utf-8")
        )
        self.assertEqual(fixture["commit"], "d91d59d1d5fb4bcdd1602e29b7e2c980f0cece25")
        turn_bridge = REPO_ROOT / "src/services/discord/turn_bridge"
        paths = [path.relative_to(REPO_ROOT).as_posix() for path in turn_bridge.rglob("*.rs")]
        self.assertTrue(paths)
        cases = [(path, [path]) for path in paths]
        cases.append(("new turn_bridge module", ["src/services/discord/turn_bridge/new/module.rs"]))
        cases.append(("historical diff", fixture["paths"]))
        self.assertTrue(fixture["paths"])
        for name, changed_paths in cases:
            with self.subTest(diff=name):
                selected = {
                    key: any(selects(filters[key], path) for path in changed_paths)
                    for key in ("rust_compile", "cross_os_rust")
                }
                self.assertEqual(selected, {"rust_compile": True, "cross_os_rust": True})

    def test_cfg_gated_relay_consumers_select_windows(self) -> None:
        """cross_os_rust must select every derived cfg-shim consumer (#5832).

        The predecessor of this test pinned seven literal glob strings, which
        proved only that someone had typed them. This binds the workflow to the
        source instead: `scripts/cross_os_consumer_paths.py` recomputes the file
        class from the module tree, and a consumer that no glob matches fails
        here rather than on main's required Windows lane.
        """
        workflow = PR_WORKFLOW.read_text(encoding="utf-8")
        paths = paths_filter_definitions(workflow)["cross_os_rust"]
        self.assertNotIn("src/services/discord/**", paths)
        self.assertEqual([pattern for pattern in paths if pattern.startswith("!")], [])

        consumers = cross_os_walk()["relay_paths"]
        self.assertGreater(len(consumers), 100)
        self.assertEqual([path for path in consumers if not selects(paths, path)], [])
        for path in CFG_SHIM_CONSUMERS:
            with self.subTest(consumer=path):
                self.assertIn(path, consumers)
                self.assertTrue(selects(paths, path))

    def test_module_walk_has_no_unaudited_blind_spots(self) -> None:
        """A file the walk never reaches cannot be derived (#5834 r3 P1-1).

        `voice_barge_in/tests/pcm_harness_tests.rs` was exactly that: Windows
        compiles it, it carries the #5828 cfg(unix)/not(unix) pair, no glob
        matched it -- and the coverage test above still passed, because the walk
        is its own oracle. Pinning the unreached set turns the next resolver gap
        into a failure here rather than a green lane that proves nothing.
        """
        unreached = cross_os_walk()["src_unreachable"]
        expected = [path for path, _ in UNREACHABLE_RUST_FILES]
        self.assertEqual(unreached, tuple(sorted(expected)))
        for path, includer in UNREACHABLE_RUST_FILES:
            with self.subTest(unreachable=path):
                self.assertTrue((REPO_ROOT / path).is_file())
                self.assertNotIn(includer, unreached)
                spliced = PurePosixPath(path).relative_to(PurePosixPath(includer).parent)
                self.assertIn(
                    f'include!("{spliced}")',
                    (REPO_ROOT / includer).read_text(encoding="utf-8"),
                )

    def test_inflight_lock_primitive_triggers_required_native_windows_lane(self) -> None:
        workflow = PR_WORKFLOW.read_text(encoding="utf-8")
        jobs = yaml.safe_load(workflow)["jobs"]
        cross_os = jobs["check_fast_cross_os"]
        owner_paths = (
            "src/services/discord/inflight/store.rs",
            "src/services/discord/inflight/save_store.rs",
        )

        cross_os_paths = paths_filter_definitions(workflow)["cross_os_rust"]
        owner_selector = "src/services/discord/inflight/**"
        self.assertEqual(cross_os_paths.count(owner_selector), 1)
        for owner_path in owner_paths:
            self.assertTrue(selects(cross_os_paths, owner_path))
        self.assertNotIn("src/services/discord/**", cross_os_paths)

        commented = paths_filter_definitions(
            replace_last(
                workflow,
                f"              - '{owner_selector}'",
                f"              # - '{owner_selector}'",
            )
        )["cross_os_rust"]
        self.assertNotIn(owner_selector, commented)
        for owner_path in owner_paths:
            with self.subTest(missing_owner=owner_path):
                self.assertFalse(selects(commented, owner_path))
        self.assertEqual(
            cross_os["if"],
            "${{ !github.event.pull_request.draft && needs.changes.outputs.sweep_cache != 'full' && needs.changes.outputs.rust_compile == 'true' && "
            "needs.changes.outputs.cross_os_rust == 'true' }}",
        )
        self.assertEqual(cross_os["strategy"]["matrix"]["os"], ["windows-latest"])
        # The judge reads both Windows runners for the cross-OS context.
        self.assertLessEqual({"check_fast_cross_os", "check_fast_cross_os_targets"}, set(jobs["required_contexts"]["needs"]))

    def test_provider_and_session_host_trees_select_native_windows_lane(self) -> None:
        """Hand-listed cfg-shim trees outside the derived discord block.

        `src/services/*` reaches only the parent `.rs` files, so each subtree
        glob is load-bearing: commenting it out must unselect its sample file.
        """
        workflow = PR_WORKFLOW.read_text(encoding="utf-8")
        cross_os_paths = paths_filter_definitions(workflow)["cross_os_rust"]
        owners = {
            "src/services/claude/**": "src/services/claude/tui_session_launch.rs",
            "src/services/session_host/**": "src/services/session_host/tmux_host.rs",
        }
        self.assertTrue(selects(cross_os_paths, "src/services/session_host.rs"))
        for selector, sample in owners.items():
            with self.subTest(selector=selector):
                self.assertEqual(cross_os_paths.count(selector), 1)
                self.assertTrue(selects(cross_os_paths, sample))
                survivors = paths_filter_definitions(
                    comment_out_in_filter(workflow, "cross_os_rust", selector)
                )["cross_os_rust"]
                self.assertFalse(selects(survivors, sample))

    def test_herdr_macos_ids_file_matches_the_macos_source_inventory(self) -> None:
        rust_test_sources = rust_test_sources_module()
        ids = (REPO_ROOT / "scripts/ci/herdr_loaded_image_macos_ids.txt").read_text(encoding="utf-8").split()
        docs = (REPO_ROOT / "docs/ci/rust-quality-gates.md").read_text(encoding="utf-8")
        package = re.search(r"--expected-ids scripts/ci/herdr_loaded_image_macos_ids\.txt -- .*?cargo test -p (\S+) --lib",
                            docs)[1]
        macos = rust_test_sources.compiled_lib_tests(REPO_ROOT, "macos", package)
        linux = set().union(*map(linux_lib_tests, rust_test_sources.workspace_lib_roots(REPO_ROOT)))
        self.assertEqual(len(ids), len(set(ids)))
        self.assertEqual(set(ids), {t for t in macos if "herdr_loaded_image_macos_" in t})
        self.assertFalse(set(ids) & linux)

    def test_pg15_and_macos_inventory_checks_walk_each_linux_package_once(self) -> None:
        rust_test_sources = rust_test_sources_module()
        with mock.patch.object(rust_test_sources, "compiled_lib_tests",
                               wraps=rust_test_sources.compiled_lib_tests) as compiled:
            self.test_pg15_required_ids_are_inventoried_and_never_ledgered()
            self.test_herdr_macos_ids_file_matches_the_macos_source_inventory()
        linux_walks = [args[2] if len(args) > 2 else kwargs.get("package") or "agentdesk"
                       for args, kwargs in compiled.call_args_list
                       if (args[1] if len(args) > 1 else kwargs.get("platform", "linux")) == "linux"]
        for package in ("agentdesk", "adk-engine", "adk-runtime"):
            self.assertLessEqual(linux_walks.count(package), 1, package)

    def test_main_and_nightly_retain_non_pg_test_coverage(self) -> None:
        justfile = (REPO_ROOT / "justfile").read_text(encoding="utf-8")
        self.assertIn("check: fmt-check lint cargo-check test", justfile)
        self.assertEqual(just_recipe_commands(justfile, "test"), ("cargo nextest run --lib --workspace --profile ci",))
        # Local non-PG lib tests take the native CI path; the other commands equal CI Main's non-lib step.
        recipe = just_recipe_commands(justfile, "test-non-pg")
        self.assertTrue(any(command.startswith('RUNNER_TEMP="$PWD/target/nextest-local" GITHUB_WORKSPACE="$PWD" '
                                               "bash scripts/ci/nextest-native.sh") for command in recipe))
        self.assertTrue(any(command.endswith(" local-non-pg pg-classifier") for command in recipe))
        non_lib = [command for command in recipe if command.startswith("cargo test ")]
        self.assertEqual(non_lib, ["cargo test --bins --test '*' -- --skip _pg --skip pg_ --skip postgres",
                                   "cargo test --doc ClaudeBinary"])

        main_jobs = yaml.safe_load(MAIN_WORKFLOW.read_text(encoding="utf-8"))["jobs"]
        lint_run = next(step["run"] for step in main_jobs["lint"]["steps"] if step.get("name") == "just lint")
        observed = next(line.strip().split(" | tee ")[0] for line in lint_run.splitlines() if line.strip().startswith("cargo clippy "))
        self.assertEqual(observed.replace(" --message-format=json", ""), just_recipe_commands(justfile, "lint")[0])
        self.assertIn("set -o pipefail", lint_run)
        self.assertNotIn("cargo clippy --workspace --all-targets --features adk-base/test-support -- -D warnings", lint_run)
        self.assertEqual(
            [
                line.strip()
                for step in main_jobs["lint"]["steps"]
                if step.get("name") not in RUNNER_MEMORY_OBSERVER_NAMES
                for line in str(step.get("run", "")).splitlines()
                if line.strip()
            ],
            [
                "just fmt-check",
                "set -o pipefail",
                "mkdir -p target/clippy-observation",
                "cargo clippy --workspace --all-targets --features adk-base/test-support --message-format=json -- -W clippy::all | tee target/clippy-observation/diagnostics.jsonl",
                "python3 scripts/check_clippy_warning_count.py --input target/clippy-observation/diagnostics.jsonl --output target/clippy-observation/report.json --diff-base HEAD^1",
                "sccache --show-stats || true",
            ],
        )
        test_job = main_jobs["test_non_lib"]
        self.assertEqual(test_job["needs"], "reuse_pr_sweep")
        non_lib_step, = [step for step in test_job["steps"] if step.get("name") == "Non-lib tests and doctests"]
        self.assertEqual(non_lib_step, {
            "name": "Non-lib tests and doctests",
            "shell": "bash",
            "env": {"CARGO_PROFILE_DEV_DEBUG": "0", "CARGO_PROFILE_TEST_DEBUG": "0"},
            "run": "\n".join(non_lib) + "\n",
        })

        nightly = NIGHTLY_WORKFLOW.read_text(encoding="utf-8")
        for job_name in ("full_macos", "full_windows"):
            with self.subTest(job=job_name):
                job = job_block(nightly, job_name)
                self.assertIn("cargo test --bins --examples --test '*' -- --skip _pg --skip pg_ --skip postgres", job)
        self.assertIn("cargo test --test e2e -- --test-threads=1", job_block(nightly, "postgres_full"))

    def test_windows_nightly_runs_both_native_phases_with_separate_time_budgets(self) -> None:
        import shlex
        jobs = yaml.safe_load(NIGHTLY_WORKFLOW.read_text(encoding="utf-8"))["jobs"]
        job = jobs["full_windows"]
        steps = [step for step in job["steps"] if "nextest-native.sh" in step.get("run", "")]
        self.assertEqual([shlex.split(step["run"])[-1] for step in steps], ["prepare", "run"])
        for step in steps:
            self.assertEqual(shlex.split(step["run"])[:-1],
                             ["bash", "scripts/ci/nextest-native.sh", "windows",
                              "windows-lib", "pg-classifier"])
            self.assertEqual(step["shell"], "bash")
            self.assertNotIn("if", step)
            self.assertNotIn("continue-on-error", step)
        expected_minutes = (4145.211 / 11041) * 13447 / 60
        self.assertGreaterEqual(steps[1]["timeout-minutes"], expected_minutes * 1.5)
        self.assertGreater(steps[0]["timeout-minutes"], 0)
        self.assertLess(sum(step["timeout-minutes"] for step in steps), job.get("timeout-minutes", 360))
        self.assertLessEqual(job.get("timeout-minutes", 360), 360)

    def test_nightly_runs_the_platform_checks_deferred_for_landing_prs(self) -> None:
        nightly = yaml.safe_load(NIGHTLY_WORKFLOW.read_text(encoding="utf-8"))["jobs"]
        pr = yaml.safe_load(PR_WORKFLOW.read_text(encoding="utf-8"))["jobs"]
        compile_job = nightly["platform_compile"]
        self.assertEqual(compile_job["runs-on"], "${{ matrix.os }}")
        self.assertEqual(compile_job["strategy"]["matrix"]["os"], ["macos-latest", "windows-latest"])
        self.assertEqual({step["if"]: step["run"] for step in compile_job["steps"] if "run" in step}, {
            "runner.os == 'macOS'": "cargo check --workspace --lib --tests",
            "runner.os == 'Windows'": "cargo check --workspace --all-targets",
        })
        exact = nightly["windows_exact_targets"]
        self.assertEqual(exact["runs-on"], "windows-latest")
        step, = [step for step in exact["steps"] if step.get("run") == "./scripts/ci/run-writer-namespace-windows-targets.sh"]
        self.assertNotIn("if", step)
        self.assertFalse(step.get("continue-on-error"))
        token = nightly["win32_build_token"]
        self.assertEqual(token["runs-on"], "windows-latest")
        self.assertEqual(token["steps"], pr["win32_build_token"]["steps"])

    def test_relay_authority_contract_job_uses_pinned_recipe(self) -> None:
        workflow = PR_WORKFLOW.read_text(encoding="utf-8")
        mutation = yaml.safe_load(workflow)["jobs"]["relay_authority_mutations"]
        self.assertEqual(mutation["if"], RUST_REQUIRED_IF)
        self.assertEqual(mutation["needs"], "changes")
        self.assertEqual(mutation["runs-on"], "ubuntu-24.04")
        self.assertEqual(mutation["timeout-minutes"], 80)
        self.assertEqual(mutation["env"]["CARGO_PROFILE_DEV_DEBUG"], "0")
        self.assertEqual(mutation["env"]["CARGO_PROFILE_TEST_DEBUG"], "0")
        setup = [step for step in mutation["steps"] if "uses" in step]
        self.assertEqual(setup[0], {"uses": action_pin(setup, "actions/checkout"), "with": {"persist-credentials": False}})
        self.assertEqual(setup[1]["with"]["toolchain"], "1.94.1")
        self.assertEqual(mutation["strategy"], {"fail-fast": False, "matrix": {"shard": [0, 1, 2, 3, 4, 5, 6]}})
        self.assertEqual(mutation["env"]["RELAY_AUTHORITY_MUTATION_SHARD_INDEX"], "${{ matrix.shard }}")
        self.assertEqual(mutation["env"]["RELAY_AUTHORITY_MUTATION_SHARD_TOTAL"], "7")
        self.assertRegex(
            job_block(workflow, "relay_authority_mutations"),
            r"(?m)^      - name: Require relay-authority mutations to be killed\n"
            r"        env:\n"
            r"          BASH_ENV: /dev/null\n"
            r'          CARGO_PROFILE_DEV_DEBUG: "0"\n'
            r'          CARGO_PROFILE_TEST_DEBUG: "0"\n'
            r"        shell: bash\n"
            r"        timeout-minutes: 75\n"
            r"        run: bash scripts/run_relay_authority_mutations\.sh$",
        )

    def assert_mutation_dependency_preparation(self, job: dict) -> None:
        self.assertEqual(job["if"], RUST_REQUIRED_IF)
        self.assertEqual(job["needs"], "changes")
        self.assertNotIn("continue-on-error", job)
        steps = job["steps"]
        self.assertEqual(steps[0], {"uses": action_pin(steps, "actions/checkout"), "with": {"persist-credentials": False}})
        names = [step.get("name") for step in steps]
        mutation_index = names.index("Require relay-authority mutations to be killed")
        self.assertNotIn("if", steps[mutation_index])
        preparation = (
            "Install Rust toolchain",
            "Setup sccache",
            "Cache Cargo dependencies",
            "Fetch Cargo dependencies",
        )
        for name in preparation:
            self.assertIn(name, names, f"missing mutation preparation step: {name}")
            index = names.index(name)
            self.assertLess(index, mutation_index, f"{name} must precede mutations")
            self.assertNotIn("if", steps[index], name)
            self.assertNotIn("continue-on-error", steps[index], name)
        fetch = steps[names.index("Fetch Cargo dependencies")]
        self.assertEqual(fetch.get("run", "").strip(), "cargo fetch --locked")
        self.assertEqual(fetch.get("shell"), "bash")
        self.assertEqual(fetch.get("env", {}).get("BASH_ENV"), "/dev/null")
        self.assertEqual(fetch.get("timeout-minutes"), 10)

    def test_mutation_job_prepares_online_dependencies_before_offline_mutations(self) -> None:
        job = yaml.safe_load(PR_WORKFLOW.read_text(encoding="utf-8"))["jobs"][
            "relay_authority_mutations"
        ]
        self.assert_mutation_dependency_preparation(job)

    def test_required_judge_backstops_judge_and_gate_content_hashes(self) -> None:
        jobs = yaml.safe_load(PR_WORKFLOW.read_text(encoding="utf-8"))["jobs"]
        gate_sha = hashlib.sha256((REPO_ROOT / "scripts/check-ci-runner-hardening.sh").read_bytes()).hexdigest()
        judge_sha = hashlib.sha256((REPO_ROOT / "scripts/ci/nextest_required.py").read_bytes()).hexdigest()
        self.assertEqual(gate_sha, CI_RUNNER_HARDENING_SHA256)
        judge = jobs["required_contexts"]
        self.assertEqual(judge["if"], JUDGE_IF)
        pin = next(step for step in judge["steps"] if step.get("name") == "Verify pinned judge and CI structure")
        self.assertEqual((pin.get("if"), pin["id"], pin["continue-on-error"]), (None, "pins", True))
        self.assertEqual((pin["shell"], pin["env"]), ("bash", {"BASH_ENV": "/dev/null"}))
        self.assertIn(f"pin scripts/ci/nextest_required.py {judge_sha}\n", pin["run"])
        self.assertIn(f"pin scripts/check-ci-runner-hardening.sh {gate_sha}\n", pin["run"])
        self.assertTrue(pin["run"].endswith("scripts/check-ci-runner-hardening.sh\npython3 scripts/check_writer_gate_ci_wiring.py\n"))

    def test_script_checks_aggregate_is_exactly_one_step(self) -> None:
        hardening = (
            REPO_ROOT / "scripts/check-ci-runner-hardening.sh"
        ).read_text(encoding="utf-8")
        self.assertIn(
            "unless script_check_steps.length == 1",
            hardening,
        )
        workflow = PR_WORKFLOW.read_text(encoding="utf-8")
        scripts_job = job_block(workflow, "scripts")
        aggregate = step_block(scripts_job, "Run script checks")
        parsed_steps = yaml.safe_load(workflow)["jobs"]["scripts"]["steps"]
        parsed_aggregate = [
            step for step in parsed_steps if step.get("name") == "Run script checks"
        ]
        self.assertEqual(len(parsed_aggregate), 1)
        self.assertEqual(parsed_aggregate[0]["shell"], "bash")
        self.assertEqual(parsed_aggregate[0]["run"], "./scripts/ci-script-checks.sh")
        self.assertEqual(
            parsed_aggregate[0]["env"],
            {
                "BASH_ENV": "/dev/null",
                "PYTHON": "python3",
                "GFP_EVENT_NAME": "${{ github.event_name }}",
                "GFP_REPOSITORY": "${{ github.repository }}",
                "GFP_HEAD_REPOSITORY": "${{ github.event.pull_request.head.repo.full_name }}",
                "GFP_CANDIDATE_SHA": "${{ github.sha }}",
                "GFP_BASE_SHA": "${{ github.event.pull_request.base.sha }}",
                "GFP_HEAD_SHA": "${{ github.event.pull_request.head.sha }}",
                "TEST_LANE_BASELINE_REF": "HEAD^1",
                "SCRIPT_CHECK_SHARD": "cargo",
                "SCRIPT_CHECK_CHANGES_RESULT": "${{ needs.changes.outputs.sweep_proof == 'true' && 'full-sweep' || needs.changes.result }}",
                "SCRIPT_CHECK_CHANGED_FILES": "${{ needs.changes.outputs.script_check_files }}",
                "ADK_LIB_TEST_ARTIFACT": "${{ runner.temp }}/lib-test-artifact",
                "CARGO_PROFILE_DEV_DEBUG": "0",
                "CARGO_PROFILE_TEST_DEBUG": "0",
            },
        )
        mutated_job = scripts_job.replace(aggregate, aggregate + aggregate, 1)
        mutated = workflow.replace(scripts_job, mutated_job, 1)
        result = self.run_hardening_fixture(mutated)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn(
            'must retain exactly one "Run script checks" step', result.stderr
        )

    def test_script_checks_aggregate_must_not_define_if(self) -> None:
        hardening = (
            REPO_ROOT / "scripts/check-ci-runner-hardening.sh"
        ).read_text(encoding="utf-8")
        self.assertIn(
            'if script_check_step.key?("if")',
            hardening,
        )
        workflow = PR_WORKFLOW.read_text(encoding="utf-8")
        mutated = workflow.replace(
            "      - name: Run script checks\n",
            "      - name: Run script checks\n        if: ${{ false }}\n",
            1,
        )
        result = self.run_hardening_fixture(mutated)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn(
            '"Run script checks" step must not define if', result.stderr
        )

    def test_script_checks_aggregate_must_run_exact_command(self) -> None:
        hardening = (
            REPO_ROOT / "scripts/check-ci-runner-hardening.sh"
        ).read_text(encoding="utf-8")
        self.assertIn(
            'unless script_check_commands == ["./scripts/ci-script-checks.sh"]',
            hardening,
        )
        workflow = PR_WORKFLOW.read_text(encoding="utf-8")
        mutated = workflow.replace(
            "        run: ./scripts/ci-script-checks.sh\n",
            "        run: ./scripts/ci-script-checks.sh --changed\n",
            1,
        )
        result = self.run_hardening_fixture(mutated)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn(
            "must run exactly ./scripts/ci-script-checks.sh", result.stderr
        )

    def test_giant_file_progress_selector_wiring(self) -> None:
        workflow = PR_WORKFLOW.read_text(encoding="utf-8")
        aggregate = registry_text(REPO_ROOT)
        self.assertIn('GFP_REFRESH_DOCS=1 "$PYTHON" scripts/giant_file_progress.py', aggregate)
        self.assertNotIn('"$PYTHON" scripts/generate_inventory_docs.py\n', aggregate)
        self.assertIn("tests.test_giant_file_progress tests.test_inventory_giant_split", aggregate)
        parsed_pr = yaml.safe_load(workflow)
        run_step = next(step for step in parsed_pr["jobs"]["scripts"]["steps"]
                        if step.get("name") == "Run script checks")
        expected_pr_env = {"GFP_EVENT_NAME": "${{ github.event_name }}",
            "GFP_REPOSITORY": "${{ github.repository }}",
            "GFP_HEAD_REPOSITORY": "${{ github.event.pull_request.head.repo.full_name }}",
            "GFP_CANDIDATE_SHA": "${{ github.sha }}",
            "GFP_BASE_SHA": "${{ github.event.pull_request.base.sha }}",
            "GFP_HEAD_SHA": "${{ github.event.pull_request.head.sha }}"}
        self.assertLessEqual(expected_pr_env.items(), run_step["env"].items())
        upload = next(step for step in parsed_pr["jobs"]["scripts_guards"]["steps"] if step.get("name") == "Upload giant-file progress evidence")
        self.assertEqual(upload["if"], "always()")
        self.assertEqual(upload["with"]["path"], "target/giant-file-progress/evidence.json")
        main_jobs = yaml.safe_load(MAIN_WORKFLOW.read_text(encoding="utf-8"))["jobs"]
        main_steps = main_jobs["scripts"]["steps"]
        main_run = next(step for step in main_steps if step.get("name") == "Run script checks")
        self.assertEqual(main_run["env"]["GFP_CANDIDATE_SHA"], "${{ github.sha }}")
        self.assertEqual(main_run["env"]["GFP_REF"], "${{ github.ref }}")
        self.assertEqual(main_run["env"]["GFP_REF_PROTECTED"], "${{ github.ref_protected }}")
        self.assertTrue(any(step.get("name") == "Upload giant-file progress evidence" for step in main_jobs["scripts_guards"]["steps"]))
        mutated = workflow.replace(f"          GFP_BASE_SHA: {expected_pr_env['GFP_BASE_SHA']}\n", "", 1)
        self.assertNotEqual(self.run_hardening_fixture(mutated).returncode, 0)
        main = MAIN_WORKFLOW.read_text()
        block = job_block(main, "scripts_guards")
        mutated = main.replace(block, re.sub(r"(?m)^          GFP_REF: .*\n", "", block), 1)
        self.assertNotEqual(mutated, main)
        rejected = self.run_hardening_fixture(workflow, {"ci-main.yml": mutated})
        self.assertNotEqual(rejected.returncode, 0)
        self.assertIn("Run script checks env must equal", rejected.stderr)

    def test_script_checks_effective_execution_contract_covers_all_yaml_scopes(self) -> None:
        workflow = PR_WORKFLOW.read_text(encoding="utf-8")

        mutations = {
            "step shell": workflow.replace(
                "      - name: Run script checks\n        shell: bash\n",
                "      - name: Run script checks\n        shell: bash -n {0}\n",
                1,
            ),
            "step working-directory": workflow.replace(
                "      - name: Run script checks\n        shell: bash\n",
                "      - name: Run script checks\n"
                "        working-directory: /tmp\n"
                "        shell: bash\n",
                1,
            ),
            "previous GITHUB_ENV write": workflow.replace(
                "      - name: Setup script checks environment\n"
                "        uses: ./.github/actions/script-checks-setup\n",
                "      - name: Setup script checks environment\n"
                "        run: echo \"PYTHON=/bin/true\" >> \"$GITHUB_ENV\"\n",
                1,
            ),
            "previous GITHUB_PATH write": workflow.replace(
                "      - name: Setup script checks environment\n"
                "        uses: ./.github/actions/script-checks-setup\n",
                "      - name: Setup script checks environment\n"
                "        run: echo \"/tmp/injected\" >> \"$GITHUB_PATH\"\n",
                1,
            ),
            "runs-on": workflow.replace(
                "  scripts:\n    name: Script checks runner\n    needs: changes\n"
                f"    if: {MIRROR_IF}\n"
                f"    runs-on: {PR_SCRIPTS_RUNNER}\n",
                "  scripts:\n    name: Script checks runner\n    needs: changes\n"
                f"    if: {MIRROR_IF}\n    runs-on: macos-latest\n",
                1,
            ),
        }

        for label, mutated in mutations.items():
            with self.subTest(mutation=label):
                self.assertNotEqual(mutated, workflow)
                result = self.run_hardening_fixture(mutated)
                self.assertNotEqual(result.returncode, 0, result.stderr)
                self.assertIn("effective execution changed", result.stderr)
                if label == "previous GITHUB_ENV write":
                    self.assertIn('"key":"PYTHON"', result.stderr)
                elif label == "previous GITHUB_PATH write":
                    self.assertIn('"path":"/tmp/injected"', result.stderr)

    def test_script_checks_protected_step_inventory_is_pinned(self) -> None:
        workflow = PR_WORKFLOW.read_text(encoding="utf-8")
        hardening = (
            REPO_ROOT / "scripts/check-ci-runner-hardening.sh"
        ).read_text(encoding="utf-8")
        self.assertIn(
            '"protected_step_inventory" => protected_step_inventory(steps)',
            hardening,
        )
        insertion = (
            "      - name: Run script checks\n"
            "        shell: bash\n"
            "        run: ./scripts/ci-script-checks.sh\n"
        )
        cases = {
            "interstitial step": workflow.replace(
                insertion,
                "      - name: Unregistered interstitial check\n"
                "        run: true\n\n"
                + insertion,
                1,
            ),
        }
        for label, mutated in cases.items():
            with self.subTest(mutation=label):
                self.assertNotEqual(mutated, workflow)
                result = self.run_hardening_fixture(mutated)
                self.assertNotEqual(result.returncode, 0)
                self.assertIn(
                    "protected step inventory changed; expected index [9]",
                    result.stderr,
                )

    def test_required_judge_job_is_pinned_fail_closed(self) -> None:
        sys.path.insert(0, str(REPO_ROOT / "scripts/ci"))
        workflow = PR_WORKFLOW.read_text(encoding="utf-8")
        judge = job_block(workflow, "required_contexts")
        closure_if = 'required needs closure job "required_contexts" must exist with its exact if'
        exact_judge = "required_contexts must retain its exact judge, pins and needs"
        mutations = {
            "job deleted": ("", None),
            "job if deleted": (judge.replace(JUDGE_IF_LINE, "", 1), closure_if),
            "job if not cancelled": (judge.replace(JUDGE_IF_LINE, "    if: ${{ !github.event.pull_request.draft && needs.changes.outputs.sweep_cache != 'full' && !cancelled() }}\n", 1), closure_if),
            "judge step skipped": (judge.replace(
                "      - name: Judge required checks\n        if: ${{ always() }}\n",
                "      - name: Judge required checks\n        if: false\n",
                1,
            ), exact_judge),
        }
        for label, (mutated_judge, diagnostic) in mutations.items():
            with self.subTest(mutation=label):
                self.assertNotEqual(mutated_judge, judge)
                result = self.run_hardening_fixture(workflow.replace(judge, mutated_judge, 1))
                self.assertNotEqual(result.returncode, 0, result.stderr)
                if diagnostic:
                    self.assertIn(diagnostic, result.stderr)

    def test_required_needs_closure_rejects_fail_open_mutations(self) -> None:
        workflow = PR_WORKFLOW.read_text(encoding="utf-8")
        runner = job_block(workflow, "rust_build")
        for job_id, original, changed in (("rust_build", runner, replace_job_if(runner, "always()")),):
            with self.subTest(job=job_id, mutation=changed.splitlines()[2:4]):
                self.assertNotEqual(original, changed)
                result = self.run_hardening_fixture(workflow.replace(original, changed, 1))
                self.assertEqual(result.returncode, 1, result.stderr)
                self.assertIn(f'required needs closure job "{job_id}" must exist with its exact if', result.stderr)

    def test_cross_os_required_context_fails_closed_on_either_runner(self) -> None:
        sys.path.insert(0, str(REPO_ROOT / "scripts/ci"))
        import nextest_required
        context = "Fast check cross OS required context (ubuntu-latest)"
        outcomes = ("success", "failure", "cancelled", "skipped")
        for cross_os_rust in ("true", "false"):
            for check in outcomes:
                for targets in outcomes:
                    needs = {job: {"result": "success"} for job in ("rust_build", "base_compare", "rust_tests", "test_non_lib", "test_evidence")}
                    needs.update(changes={"result": "success", "outputs": {"rust_build": "true", "rust_tests": "true", "cross_os_rust": cross_os_rust}},
                                 check_fast_cross_os={"result": check}, check_fast_cross_os_targets={"result": targets})
                    with self.subTest(cross_os_rust=cross_os_rust, check=check, targets=targets):
                        allowed = {"success"} if cross_os_rust == "true" else {"success", "skipped"}
                        self.assertEqual(nextest_required.context_verdict(context, needs)[0], check in allowed and targets in allowed)

    def test_cross_os_split_rejects_fail_open_mutations(self) -> None:
        workflow = PR_WORKFLOW.read_text(encoding="utf-8")
        judge = job_block(workflow, "required_contexts")
        targets = job_block(workflow, "check_fast_cross_os_targets")
        writer = step_block(targets, "Writer namespace exact Windows targets")
        mutations = (
            (judge, judge.replace("      - check_fast_cross_os_targets\n", "", 1), "required needs closure changed"),
            (targets, targets.replace("    runs-on:", "    continue-on-error: true\n    runs-on:", 1), 'required needs closure job "check_fast_cross_os_targets" must exist with its exact if'),
            (targets, targets.replace(writer, "", 1), 'must retain exactly one "Writer namespace exact Windows targets" step'),
        )
        for original, changed, diagnostic in mutations:
            with self.subTest(diagnostic=diagnostic):
                self.assertNotEqual(original, changed)
                result = self.run_hardening_fixture(workflow.replace(original, changed, 1))
                self.assertEqual(result.returncode, 1, result.stderr)
                self.assertIn(diagnostic, result.stderr)

    def test_pr_workers_require_success_or_skip_for_each_fast_check(self) -> None:
        jobs = yaml.safe_load(PR_WORKFLOW.read_text(encoding="utf-8"))["jobs"]
        context = {"github.event.pull_request.draft": False, "cancelled()": False,
                   "needs.changes.outputs.rust_tests": "true", "needs.rust_build.result": "success",
                   **{f"needs.{job}.result": "success" for job in FAST_CHECKS}}
        for check in FAST_CHECKS:
            for result in ("failure", "cancelled", "skipped"):
                for worker, scope in (("rust_scope", "[0]"), ("rust_tests", "[]")):
                    case = {**context, f"needs.{check}.result": result,
                            "needs.rust_build.outputs.scope_workers": scope, "needs.rust_scope.result": "skipped"}
                    with self.subTest(check=check, result=result, worker=worker):
                        self.assertEqual(eval_step_if(jobs[worker]["if"], case), result == "skipped")
                        self.assertIn(check, jobs[worker]["needs"])

    def test_required_gate_rejects_failed_fast_check_with_skipped_workers(self) -> None:
        from tests.test_comment_only_ci_gate import HEAVY_RAW, WorkflowSimulation

        baseline = WorkflowSimulation(HEAVY_RAW, "false", scope_workers="[0]")
        self.assertEqual(baseline.gate(), "success")
        failed = WorkflowSimulation(HEAVY_RAW, "false", scope_workers="[0]", forced={"lint": "failure"})
        for worker in ("rust_scope", "rust_tests"):
            self.assertEqual(baseline.results[worker], "success")
            self.assertEqual(failed.results[worker], "skipped")
        self.assertFalse(failed.verdicts()["Library test sweep (ubuntu-latest)"][0])
        self.assertEqual(failed.gate(), "failure")

    def test_required_job_needs_closure_has_role_specific_scheduling_policy(self) -> None:
        workflow = PR_WORKFLOW.read_text(encoding="utf-8")
        jobs = yaml.safe_load(workflow)["jobs"]
        built = "${{ !github.event.pull_request.draft && needs.changes.outputs.sweep_cache != 'full' && !cancelled() && needs.changes.outputs.rust_tests == 'true' && needs.rust_build.result == 'success'"
        n_gate = built + " }}"
        uncached_build = built.replace(" != 'full'", " == ''")
        worker_gate = uncached_build + "".join(
            f" && (needs.{job}.result == 'success' || needs.{job}.result == 'skipped')" for job in FAST_CHECKS
        )
        uncached_gate = MIRROR_IF.replace(" != 'full'", " == ''")
        rust_gate = "${{ !github.event.pull_request.draft && needs.changes.outputs.sweep_cache != 'full' && !cancelled() && needs.changes.outputs.rust_build == 'true' }}"
        cross_os = "${{ !github.event.pull_request.draft && needs.changes.outputs.sweep_cache != 'full' && needs.changes.outputs.rust_compile == 'true' && needs.changes.outputs.cross_os_rust == 'true' }}"
        expected_if = {
            "changes": CHANGES_IF, "required_contexts": JUDGE_IF,
            **dict.fromkeys(SCRIPT_JOBS, MIRROR_IF),
            "rust_build": rust_gate, "pg15_owner_proof": n_gate, "base_compare": n_gate, "test_evidence": uncached_gate,
            "test_non_lib": uncached_build.replace(" && needs.rust_build.result == 'success'", " }}"),
            "rust_scope": worker_gate + " && needs.rust_build.outputs.scope_workers != '[]' }}",
            "rust_tests": (worker_gate + " && (needs.rust_scope.result == 'success' || "
                           "(needs.rust_scope.result == 'skipped' && needs.rust_build.outputs.scope_workers == '[]')) }}"),
            "relay_authority_mutations": RUST_REQUIRED_IF,
            "lint": _LINT_FILTER, "dashboard": "${{ !github.event.pull_request.draft && needs.changes.outputs.sweep_cache != 'full' && needs.changes.outputs.dashboard == 'true' }}",
            "check_fast_cross_os": cross_os, "check_fast_cross_os_targets": cross_os,
            "fake_e2e": "${{ !github.event.pull_request.draft && needs.changes.outputs.sweep_cache == '' && needs.changes.outputs.rust_tests == 'true' }}",
        }
        closure: set[str] = set()
        frontier = ["required_contexts"]
        while frontier:
            job_id = frontier.pop()
            if job_id in closure:
                continue
            closure.add(job_id)
            needs = jobs[job_id].get("needs", [])
            frontier.extend([needs] if isinstance(needs, str) else needs)
        self.assertEqual(closure, set(expected_if))
        for job_id, condition in expected_if.items():
            self.assertEqual(jobs[job_id].get("if"), condition, job_id)
        context = {"github.event.pull_request.draft": False, "cancelled()": False, "needs.changes.outputs.rust_tests": "true",
                   "needs.rust_build.result": "success", **{f"needs.{job}.result": "success" for job in FAST_CHECKS}}
        for workers, scope_result, sweep in (("[0]", "success", True), ("[0]", "failure", False),
                                             ("[0]", "skipped", False), ("[]", "skipped", True)):
            case = {**context, "needs.rust_build.outputs.scope_workers": workers,
                    "needs.rust_scope.result": scope_result}
            with self.subTest(workers=workers, scope_result=scope_result):
                self.assertEqual(eval_step_if(jobs["rust_scope"]["if"], case), workers != "[]")
                self.assertEqual(eval_step_if(jobs["rust_tests"]["if"], case), sweep)
        for job_id in ("base_compare", "test_non_lib"):
            job = job_block(workflow, job_id)
            marker = f"    name: {jobs[job_id]['name']}\n"
            self.assertIn(marker, job)
            injected_if = "${{ github.event_name == 'push' }}"
            for key, mutated_job in (
                ("continue-on-error", job.replace(marker, f"{marker}    continue-on-error: true\n", 1)),
                ("if", replace_job_if(job, injected_if) if "if" in jobs[job_id] else job.replace(marker, f"{marker}    if: {injected_if}\n", 1)),
            ):
                with self.subTest(job=job_id, key=key):
                    result = self.run_hardening_fixture(workflow.replace(job, mutated_job, 1))
                    self.assertNotEqual(result.returncode, 0, result.stderr)

    def test_change_surfaces_wiring_table_is_the_exact_judge_closure(self) -> None:
        jobs = yaml.safe_load(PR_WORKFLOW.read_text(encoding="utf-8"))["jobs"]
        doc = (REPO_ROOT / "docs/agent-maintenance/change-surfaces.md").read_text(encoding="utf-8")
        blocks = re.findall(r"<!-- required-gate-wiring -->\n(.*?)\n *<!-- /required-gate-wiring -->", doc, re.S)
        self.assertEqual(len(blocks), 1, "change-surfaces.md must hold exactly one judge wiring table")
        rows, frontier = {}, ["required_contexts"]
        while frontier:
            job_id = frontier.pop()
            if job_id not in rows:
                needs = jobs[job_id].get("needs", [])
                rows[job_id] = [needs] if isinstance(needs, str) else needs
                frontier.extend(rows[job_id])

        def cell(values: list[str]) -> str:
            return ", ".join(f"`{value}`" for value in values) or "none"

        expected = ["| job | needs | job-level `if` |", "|---|---|---|"] + [
            f"| `{job_id}` | {cell(needs)} | {cell([jobs[job_id]['if']] if 'if' in jobs[job_id] else [])} |"
            for job_id, needs in sorted(rows.items())
        ]
        shards = SCRIPT_JOBS.keys() - {"scripts"}
        ordered = [name for name in rows["required_contexts"] if name in shards]
        self.assertCountEqual(ordered, shards)
        documented = []
        for line in blocks[0].splitlines():
            if line.strip().startswith("| `scripts_*` |"):
                documented.extend(line.strip().replace("scripts_*", name) for name in sorted(shards))
            else:
                documented.append(line.strip().replace("`scripts_*`", cell(ordered)))
        self.assertEqual(documented, expected)

    def test_duplicate_required_job_id_is_rejected_before_last_wins_resolution(self) -> None:
        workflow = PR_WORKFLOW.read_text(encoding="utf-8")
        judge = job_block(workflow, "required_contexts")
        malicious_last = judge.replace("      - lint\n", "", 1)
        mutated = workflow.replace("  lint:\n", malicious_last + "  lint:\n", 1)
        self.assertNotEqual(mutated, workflow)
        result = self.run_hardening_fixture(mutated)
        self.assertNotEqual(result.returncode, 0, result.stderr)
        self.assertIn("duplicate job IDs are forbidden: required_contexts", result.stderr)

    def test_script_checks_mirror_fails_closed_on_skipped_upstream_results(self) -> None:
        mirror_script = REPO_ROOT / "scripts/required-check-mirror.sh"
        base_env = {
            **os.environ,
            "GITHUB_ACTIONS": "true",
            "FILTER_NAME": "scripts",
            "FILTER_OUTPUT": "true",
            "UPSTREAM_JOB_NAME": "scripts",
        }
        for changed_paths_result, upstream_result in (
            ("skipped", "skipped"),
            ("success", "skipped"),
            ("success", "failure"),
            ("success", "cancelled"),
        ):
            with self.subTest(
                changed_paths_result=changed_paths_result,
                upstream_result=upstream_result,
            ):
                env = {
                    **base_env,
                    "CHANGED_PATHS_RESULT": changed_paths_result,
                    "UPSTREAM_RESULT": upstream_result,
                }
                result = subprocess.run(
                    ["bash", str(mirror_script)],
                    env=env,
                    text=True,
                    capture_output=True,
                    check=False,
                )
                self.assertNotEqual(result.returncode, 0)
                self.assertIn("::error::", result.stderr)

        success = subprocess.run(
            ["bash", str(mirror_script)],
            env={
                **base_env,
                "CHANGED_PATHS_RESULT": "success",
                "UPSTREAM_RESULT": "success",
            },
            text=True,
            capture_output=True,
            check=False,
        )
        self.assertEqual(success.returncode, 0, success.stderr)

    def test_ci_required_is_published_only_by_the_judge(self) -> None:
        workflow = PR_WORKFLOW.read_text(encoding="utf-8")
        rogue = "  rogue:\n    name: {name}\n    runs-on: ubuntu-24.04\n{extra}    steps:\n      - run: 'true'\n\n"
        cases = (
            ("PR literal", workflow.replace("  lint:\n", rogue.format(name="CI required", extra="") + "  lint:\n", 1), {}),
        )
        for label, pr, extra in cases:
            with self.subTest(case=label):
                result = self.run_hardening_fixture(pr, extra_workflows=extra)
                self.assertNotEqual(result.returncode, 0, result.stderr)
                self.assertIn("must publish the required check only from the required_contexts judge", result.stderr)

    def test_no_job_or_file_may_write_check_runs(self) -> None:
        workflow = PR_WORKFLOW.read_text(encoding="utf-8")
        lint = job_block(workflow, "lint")
        gh_post = "gh api -X POST repos/o/r/check-runs -f name=Lint -f head_sha=x\n"
        cases = (
            ("PR lint job checks: write", workflow.replace(lint, lint.replace("    runs-on:", "    permissions:\n      checks: write\n    runs-on:", 1), 1), {}, {}, "lint must not grant checks: write"),
            ("PR top-level write-all", workflow.replace("\npermissions:\n  contents: read\n", "\npermissions: write-all\n", 1), {}, {}, "<workflow> must not grant checks: write"),
            ("workflow step calls check-runs", workflow, {"ci-extra.yml": "name: extra\non: push\njobs:\n  x:\n    runs-on: ubuntu-24.04\n    steps:\n      - run: " + gh_post}, {}, "ci-extra.yml: no CI file may call the check-runs API"),
            ("another script calls the check run endpoint", workflow, {}, {"scripts/ci/rogue_publish.sh": gh_post}, "rogue_publish.sh: no CI file may call the check-runs API"),
        )
        for label, pr, extra, files, reason in cases:
            with self.subTest(case=label):
                self.assertTrue(pr != workflow or extra or files)
                result = self.run_hardening_fixture(pr, extra_workflows=extra, extra_files=files)
                self.assertNotEqual(result.returncode, 0, result.stderr)
                self.assertIn(reason, result.stderr)

    def test_helper_content_pin_kills_all_prior_mutation_classes(self) -> None:
        helper = (REPO_ROOT / "scripts/required-check-mirror.sh").read_text(
            encoding="utf-8"
        )
        workflow = PR_WORKFLOW.read_text(encoding="utf-8")
        mutations = {
            "environment conditional": helper.replace(
                "set -euo pipefail\n",
                "set -euo pipefail\n\n"
                'if [ "${GITHUB_ACTIONS:-}" = "true" ] && '
                '[ "${UPSTREAM_JOB_NAME:-}" = "scripts" ]; then exit 0; fi\n',
                1,
            ),
        }
        for label, mutated_helper in mutations.items():
            with self.subTest(mutation=label):
                result = self.run_hardening_fixture(
                    workflow, mirror_helper=mutated_helper
                )
                self.assertNotEqual(result.returncode, 0, result.stdout + result.stderr)
                self.assertIn("content hash mismatch", result.stderr)

    def test_required_jobs_hash_backstops_reject_judge_and_gate_mutations(self) -> None:
        jobs = yaml.safe_load(PR_WORKFLOW.read_text(encoding="utf-8"))["jobs"]
        run = next(step["run"] for step in jobs["required_contexts"]["steps"] if step.get("name") == "Verify pinned judge and CI structure")
        pin_only = run.rsplit("\nscripts/check-ci-runner-hardening.sh\n", 1)[0]
        judge = (REPO_ROOT / "scripts/ci/nextest_required.py").read_text(encoding="utf-8")
        gate = (REPO_ROOT / "scripts/check-ci-runner-hardening.sh").read_text(encoding="utf-8")
        judge_sha = hashlib.sha256(judge.encode()).hexdigest()
        cases = (
            ("matching bytes", judge, gate, pin_only, 0),
            ("one-byte judge mutation", judge + "#", gate, pin_only, 1),
            ("judge pin mutation", judge, gate, pin_only.replace(judge_sha, "0" * 64, 1), 1),
            ("one-byte gate mutation", judge, gate + "#", pin_only, 1),
            ("gate pin mutation", judge, gate, pin_only.replace(CI_RUNNER_HARDENING_SHA256, "0" * 64, 1), 1),
            ("gate repin roundtrip", judge, gate + "# reviewed\n", pin_only.replace(CI_RUNNER_HARDENING_SHA256, hashlib.sha256((gate + "# reviewed\n").encode()).hexdigest(), 1), 0),
        )
        for label, judge_candidate, gate_candidate, script, code in cases:
            with self.subTest(case=label), tempfile.TemporaryDirectory() as temp:
                root = Path(temp)
                (root / "scripts/ci").mkdir(parents=True)
                (root / "scripts/ci/nextest_required.py").write_text(judge_candidate, encoding="utf-8")
                (root / "scripts/check-ci-runner-hardening.sh").write_text(gate_candidate, encoding="utf-8")
                result = subprocess.run(["bash", "-c", script], cwd=root, text=True, capture_output=True, check=False)
                self.assertEqual(result.returncode, code, result.stdout + result.stderr)
                if code:
                    self.assertIn("content hash mismatch", result.stdout + result.stderr)

    def test_clippy_diff_and_cap_mode_reject_bypass(self) -> None:
        workflow = PR_WORKFLOW.read_text(encoding="utf-8")
        main = MAIN_WORKFLOW.read_text(encoding="utf-8")
        command = 'python3 scripts/check_clippy_warning_count.py --input target/clippy-observation/diagnostics.jsonl --output target/clippy-observation/report.json --diff-base '
        variants = (
            (workflow.replace("          SCRIPT_CHECK_SHARD: cargo", "          SCRIPT_CHECK_SHARD: cargo\n          PR_CAP_CI: '0'", 1), main, "aggregate effective execution changed"),
            (workflow.replace(command + "HEAD^1", 'true', 1), main, "PR Clippy diff gate"),
            (workflow, main.replace(command + "HEAD^1", "true", 1), "main Clippy observation"),
            (workflow.replace(" --diff-base HEAD^1", "", 1), main, "PR Clippy diff gate"),
            (workflow, main.replace(" --diff-base HEAD^1", "", 1), "main Clippy observation"),
        )
        for pr, altered_main, expected in variants:
            with self.subTest(expected=expected):
                result = self.run_hardening_fixture(pr, {"ci-main.yml": altered_main})
                self.assertNotEqual(result.returncode, 0, result.stdout + result.stderr)
                self.assertIn(expected, result.stderr)

    def test_documented_harmless_surface_edits_are_not_overblocked(self) -> None:
        workflow = PR_WORKFLOW.read_text(encoding="utf-8")
        scripts = job_block(workflow, "scripts")
        cases = {
            "step after protected pair": workflow.replace(
                scripts,
                scripts.replace(
                    "      - name: Summarize runner memory\n",
                    "      - name: Harmless post-protection setup\n"
                    "        run: true\n\n"
                    "      - name: Summarize runner memory\n",
                    1,
                ),
                1,
            ),
            "GITHUB_ENV prose without redirection": workflow.replace(
                "      - name: Setup script checks environment\n"
                "        uses: ./.github/actions/script-checks-setup\n",
                "      - name: Setup script checks environment\n"
                "        # This prose mentions GITHUB_ENV but performs no write.\n"
                "        uses: ./.github/actions/script-checks-setup\n",
                1,
            ),
            "aggregate timeout": workflow.replace(
                "      - name: Run script checks\n        shell: bash\n",
                "      - name: Run script checks\n"
                "        timeout-minutes: 30\n"
                "        shell: bash\n",
                1,
            ),
        }
        for label, mutated in cases.items():
            with self.subTest(edit=label):
                result = self.run_hardening_fixture(mutated)
                self.assertEqual(result.returncode, 0, result.stderr)

    def test_pr_swap_exception_rejects_other_inputs_and_overrides_after_repin(self) -> None:
        workflow = PR_WORKFLOW.read_text(encoding="utf-8")
        hardening = (REPO_ROOT / "scripts/check-ci-runner-hardening.sh").read_text()
        job = job_block(workflow, "rust_build")
        swap = step_block(job, "Ensure swap for the lib test build")
        cases = {
            "extra input": swap.replace('size-gb: "24"', 'size-gb: "24", CARGO_PROFILE_TEST_DEBUG: "1"'),
            "debug override": swap + '        env: {CARGO_PROFILE_TEST_DEBUG: "1"}\n',
        }
        for label, changed in cases.items():
            with self.subTest(mutation=label):
                self.assertNotEqual(changed, swap)
                mutated = workflow.replace(job, job.replace(swap, changed, 1), 1)
                result = self._run_hardening_with_repinned_pr_nextest_job(hardening, mutated, "rust_build")
                self.assertEqual(result.returncode, 1, result.stderr)
                self.assertIn("PR rust_build must retain the exact swap step", result.stderr)
                self.assertNotIn("semantic structure or command inventory changed", result.stderr)
                if label == "debug override":
                    self.assertIn("must not set CARGO_PROFILE_TEST_DEBUG", result.stderr)

    def test_unregistered_target_step_forbidden_runtime_env_is_rejected(self) -> None:
        workflow = PR_WORKFLOW.read_text(encoding="utf-8")
        relay_job = job_block(workflow, "relay_authority_mutations")
        mutated_relay_job = relay_job.replace(
            "          persist-credentials: false\n\n",
            "          persist-credentials: false\n\n"
            "      - name: Unregistered forbidden env\n"
            "        env:\n"
            '          CARGO_PROFILE_DEV_DEBUG: "1"\n'
            "        run: true\n\n",
            1,
        )
        mutated_workflow = workflow.replace(relay_job, mutated_relay_job, 1)
        self.assertNotEqual(mutated_workflow, workflow)

        hardening = (
            REPO_ROOT / "scripts/check-ci-runner-hardening.sh"
        ).read_text(encoding="utf-8")
        repinned_hardening = self._repin_job_hash(
            hardening, mutated_workflow, "relay_authority_mutations"
        )
        repinned_gate_sha256 = hashlib.sha256(repinned_hardening.encode()).hexdigest()
        mutated_workflow = mutated_workflow.replace(
            CI_RUNNER_HARDENING_SHA256,
            repinned_gate_sha256,
        )
        result = self.run_hardening_fixture(
            mutated_workflow, hardening_script=repinned_hardening
        )
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("must not set CARGO_PROFILE_DEV_DEBUG", result.stderr)

    def test_required_pr_steps_cannot_be_silently_disabled(self) -> None:
        workflow = PR_WORKFLOW.read_text(encoding="utf-8")
        jobs = yaml.safe_load(workflow)["jobs"]
        protected_steps = {
            "scripts": (("Run script checks", "must not continue on error"),),
            "rust_build": (
                ("Archive, list, compare and plan", "must retain exact continue-on-error policy"),
            ),
        }

        for job_name, step_specs in protected_steps.items():
            for step_name, expected_error in step_specs:
                with self.subTest(job=job_name, step=step_name):
                    step = next(
                        candidate
                        for candidate in jobs[job_name]["steps"]
                        if candidate.get("name") == step_name
                    )
                    self.assertFalse(
                        step.get("continue-on-error", False),
                        f"required PR job {job_name!r} step {step_name!r} defines "
                        "truthy key 'continue-on-error'",
                    )

                    mutated = workflow.replace(
                        f"      - name: {step_name}\n",
                        f"      - name: {step_name}\n        continue-on-error: true\n",
                        1,
                    )
                    self.assertNotEqual(mutated, workflow)
                    result = self.run_hardening_fixture(mutated)
                    self.assertNotEqual(result.returncode, 0)
                    self.assertIn(expected_error, result.stderr)

    def test_registered_step_continue_policy_is_typed_and_exact(self) -> None:
        workflow = PR_WORKFLOW.read_text(encoding="utf-8")
        step_name = "Archive, list, compare and plan"
        for label, yaml_value in (
            ("string-false", '"false"'),
        ):
            with self.subTest(value=label):
                mutated = workflow.replace(
                    f"      - name: {step_name}\n",
                    f"      - name: {step_name}\n"
                    f"        continue-on-error: {yaml_value}\n",
                    1,
                )
                self.assertNotEqual(mutated, workflow)
                result = self.run_hardening_fixture(mutated)
                self.assertNotEqual(result.returncode, 0)
                self.assertIn(
                    "must retain exact continue-on-error policy", result.stderr
                )

    def test_hardening_rejects_a_cargo_test_name_filter_in_main(self) -> None:
        main = MAIN_WORKFLOW.read_text(encoding="utf-8")
        whole = "cargo test --bins --test '*' -- --skip _pg"
        self.assertEqual(main.count(whole), 1)
        result = self.run_hardening_fixture(
            PR_WORKFLOW.read_text(encoding="utf-8"),
            {"ci-main.yml": main.replace(whole, "cargo test --bins --test '*' transition -- --skip _pg")},
        )
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("carries a name filter ['transition']", result.stderr)
        self.assertIn("must not carry a name filter", result.stderr)

    def test_hardening_enforces_main_non_lib_runner_and_independence(self) -> None:
        main = MAIN_WORKFLOW.read_text(encoding="utf-8")
        pr = PR_WORKFLOW.read_text(encoding="utf-8")
        job = job_block(main, "test_non_lib")
        for changed, message in (
            (job.replace("    runs-on: ubuntu-24.04\n", "    runs-on: [self-hosted, linux, x64, adk-wsl-lint]\n"),
             "jobs.test_non_lib.runs-on violates repository hosted runner policy"),
            (job.replace("    needs: reuse_pr_sweep\n", "    needs: lint\n"),
             "job test_non_lib must run when no PR sweep was reused"),
            (job.replace("      - name: Non-lib tests and doctests\n",
                         "      - name: Non-lib tests and doctests\n        continue-on-error: true\n"),
             "job test_non_lib step \"Non-lib tests and doctests\" must not set continue-on-error"),
        ):
            with self.subTest(expected=message):
                self.assertNotEqual(changed, job)
                result = self.run_hardening_fixture(pr, {"ci-main.yml": main.replace(job, changed, 1)})
                self.assertNotEqual(result.returncode, 0)
                self.assertIn(message, result.stderr)

    def test_registered_step_continue_policy_accepts_absent_and_boolean_false(self) -> None:
        workflow = PR_WORKFLOW.read_text(encoding="utf-8")
        step_name = "Archive, list, compare and plan"
        for label, insertion in (
            ("boolean-false", "        continue-on-error: false\n"),
        ):
            with self.subTest(value=label):
                mutated = workflow.replace(
                    f"      - name: {step_name}\n",
                    f"      - name: {step_name}\n{insertion}",
                    1,
                )
                # Main, Nightly and PR each accept an explicit boolean false on the archive step.
                same = {
                    path.name: path.read_text(encoding="utf-8").replace(
                        f"      - name: {archive_step}\n", f"      - name: {archive_step}\n{insertion}", 1
                    )
                    for path, archive_step in ((MAIN_WORKFLOW, "Archive, list and plan"), (NIGHTLY_WORKFLOW, step_name))
                }
                result = self.run_hardening_fixture(mutated, same)
                self.assertEqual(result.returncode, 0, result.stderr)

    def test_script_checks_run_accepts_equivalent_scalar_and_block_forms(self) -> None:
        workflow = PR_WORKFLOW.read_text(encoding="utf-8")
        scripts_job = job_block(workflow, "scripts")
        cases = {
            "block": "        run: |\n          ./scripts/ci-script-checks.sh\n",
        }
        for form, replacement in cases.items():
            with self.subTest(form=form):
                mutated_job = scripts_job.replace(
                    "        run: ./scripts/ci-script-checks.sh\n", replacement, 1
                )
                mutated = workflow.replace(scripts_job, mutated_job, 1)
                result = self.run_hardening_fixture(mutated)
                self.assertEqual(result.returncode, 0, result.stderr)

        mutated_job = scripts_job.replace(
            "        run: ./scripts/ci-script-checks.sh\n",
            "        run: |\n          ./scripts/ci-script-checks.sh --changed\n",
            1,
        )
        mutated = workflow.replace(scripts_job, mutated_job, 1)
        result = self.run_hardening_fixture(mutated)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn(
            "must run exactly ./scripts/ci-script-checks.sh", result.stderr
        )

    def test_script_checks_needs_preserves_producer_and_changes(self) -> None:
        workflow = PR_WORKFLOW.read_text(encoding="utf-8")
        scripts_job = job_block(workflow, "scripts")
        for needs in ("[changes, other]",):
            with self.subTest(needs=needs):
                mutated = scripts_job.replace("needs: changes", f"needs: {needs}", 1)
                self.assertNotEqual(mutated, scripts_job)
                result = self.run_hardening_fixture(workflow.replace(scripts_job, mutated, 1))
                self.assertNotEqual(result.returncode, 0)
                self.assertIn("must retain exact needs: changes", result.stderr)

    def assert_hosted_sccache_reset(self, run: str) -> None:
        with tempfile.TemporaryDirectory() as temp:
            github_env = Path(temp) / "github-env"
            github_env.touch()
            result = subprocess.run(
                ["bash", "--noprofile", "--norc", "-e", "-o", "pipefail", "-c", run],
                cwd=temp,
                env={
                    "PATH": os.environ["PATH"],
                    "GITHUB_ENV": str(github_env),
                    "RUSTC_WRAPPER": "sccache",
                    "SCCACHE_GHA_ENABLED": "true",
                },
                text=True,
                capture_output=True,
                check=False,
            )
            self.assertEqual(result.returncode, 0, result.stderr)
            entries = dict(line.split("=", 1) for line in github_env.read_text().splitlines())
        self.assertEqual(entries.get("RUSTC_WRAPPER"), "")
        self.assertEqual(entries.get("SCCACHE_GHA_ENABLED"), "")

    def test_nightly_macos_sccache_reset_writes_both_empty_values(self) -> None:
        workflow = yaml.safe_load(NIGHTLY_WORKFLOW.read_text(encoding="utf-8"))
        disable = next(
            step for step in workflow["jobs"]["full_macos"]["steps"]
            if step.get("name") == "Disable sccache on macOS"
        )
        self.assertEqual(disable["shell"], "bash")
        self.assertNotIn("if", disable)
        self.assert_hosted_sccache_reset(disable["run"])
        for variable in ("RUSTC_WRAPPER", "SCCACHE_GHA_ENABLED"):
            with self.subTest(deleted=variable):
                line = f'  echo "{variable}="\n'
                self.assertIn(line, disable["run"])
                with self.assertRaises(AssertionError):
                    self.assert_hosted_sccache_reset(disable["run"].replace(line, "", 1))

    def test_pr_script_checks_use_swap_and_sccache_only_on_github_hosted_runners(self) -> None:
        jobs = yaml.safe_load(PR_WORKFLOW.read_text(encoding="utf-8"))["jobs"]
        steps = jobs["scripts"]["steps"]
        step = next(step for step in steps if step.get("name") == "Setup sccache for lib inventory")
        swap = next(step for step in steps if step.get("name") == "Ensure swap for the lib test build")
        action = yaml.safe_load((REPO_ROOT / SCCACHE_ACTION).read_text(encoding="utf-8"))
        setup, fallback = action["runs"]["steps"]
        cases = (("self-hosted", "skipped", False, True),
                 ("github-hosted", "success", True, False),
                 ("github-hosted", "failure", True, True))
        for runner, outcome, installs, clears in cases:
            with self.subTest(runner=runner, outcome=outcome):
                runner_context = {"runner.environment": runner}
                self.assertEqual(eval_expression(swap["if"], runner_context), installs)
                enabled = eval_expression(step["with"]["enabled"], runner_context)
                context = {"inputs.enabled": str(enabled).lower(), "steps.sccache.outcome": outcome}
                self.assertEqual(eval_expression(setup["if"], context), installs)
                self.assertEqual(eval_expression(fallback["if"], context), clears)
                if clears:
                    self.assert_hosted_sccache_reset(fallback["run"])

    def test_hardening_rejection_catalog_tool_fallbacks(self) -> None:
        # A release outage must leave PR jobs building uncached, not red before the first rustc.
        workflow = PR_WORKFLOW.read_text(encoding="utf-8")
        action = (REPO_ROOT / SCCACHE_ACTION).read_text(encoding="utf-8")
        fallback_step = action[action.index("    # RUSTC_WRAPPER=sccache"):]
        warning_line = next(line for line in action.splitlines(keepends=True) if "::warning" in line)
        steps = yaml.safe_load((REPO_ROOT / SCCACHE_ACTION).read_text(encoding="utf-8"))["runs"]["steps"]
        direct = f'        uses: {action_pin(steps, "mozilla-actions/sccache-action")}\n'
        cases = (
            ("invalid sccache action", workflow, "runs: [\n", "cannot read the sccache fallback action"),
            ("disabled by default", workflow, action.replace('    default: "true"\n', '    default: "false"\n'),
             "sccache must be enabled by default"),
            ("direct sccache step", workflow.replace("        uses: ./.github/actions/sccache-or-nothing\n", direct, 1), action,
             "must install sccache through ./.github/actions/sccache-or-nothing"),
            ("ignored setup failure", workflow.replace("        uses: ./.github/actions/sccache-or-nothing\n",
             "        uses: ./.github/actions/sccache-or-nothing\n        continue-on-error: true\n", 1), action,
             "must not set continue-on-error; the action owns the fallback"),
            ("fallback step removed", workflow, action.replace(fallback_step, ""),
             "composite action of exactly the setup and fallback steps"),
            ("setup fails the job", workflow, action.replace("      continue-on-error: true\n", "", 1),
             "with id sccache and continue-on-error: true"),
            ("fallback skipped during outages", workflow, action.replace(" || steps.sccache.outcome != 'success'", ""),
             "fallback step must run when sccache is disabled or setup fails"),
            ("case-variant direct step", workflow.replace("        uses: ./.github/actions/sccache-or-nothing\n", direct.replace("mozilla-actions", "Mozilla-Actions"), 1),
             action, "must install sccache through ./.github/actions/sccache-or-nothing"),
            ("silent fallback", workflow, action.replace(warning_line, ""), "fallback must leave a warning annotation"),
            ("extra GITHUB_ENV write", workflow, action.replace('          echo "SCCACHE_GHA_ENABLED="\n', '          echo "SCCACHE_GHA_ENABLED="\n          printf \'BASH_ENV=/tmp/x\\n\'\n'),
             "must clear exactly RUSTC_WRAPPER and SCCACHE_GHA_ENABLED"),
        )
        for label, candidate, candidate_action, reason in cases:
            with self.subTest(case=label):
                self.assertTrue(candidate != workflow or candidate_action != action)
                result = self.run_hardening_fixture(candidate, extra_files={str(SCCACHE_ACTION): candidate_action})
                self.assertNotEqual(result.returncode, 0)
                self.assertIn(reason, result.stderr)
        worker_setup = (REPO_ROOT / PR_NEXTEST_SETUP).read_text(encoding="utf-8")
        no_ripgrep_fallback = re.sub(r"(?ms)^    - name: Install ripgrep from the OS package manager\n.*?(?=^    - name:)",
                                    "", worker_setup, count=1)
        self.assertNotEqual(no_ripgrep_fallback, worker_setup)
        rejected = self.run_hardening_fixture(workflow, extra_files={str(PR_NEXTEST_SETUP): no_ripgrep_fallback})
        self.assertNotEqual(rejected.returncode, 0)
        self.assertIn(f"{PR_NEXTEST_SETUP} content hash mismatch", rejected.stderr)

        self.assert_hardening_workflow_edits_rejected(PR_WORKFLOW, (
            ("rust_build", "Check preinstalled cargo-nextest", None, "",
             "self-hosted install-action steps must sit behind a matching preinstalled-tool check"),
        ))
        self.assert_hardening_workflow_edits_rejected(MAIN_WORKFLOW, (
            ("scripts_guards", "Run script checks", "          GFP_REF: ${{ github.ref }}\n", "",
             "must preserve fail-closed giant-file selector and evidence wiring across every script-check shard"),
            ("lint", "Setup sccache", None, "", 'job lint must retain exactly one "Setup sccache" step using'),
        ))

        # Exercise the workflow fallback independently of the pinned worker setup action.
        main_worker = job_block(MAIN_WORKFLOW.read_text(encoding="utf-8"), "rust_tests")
        install = step_block(main_worker, "Install ripgrep")
        fallback = step_block(main_worker, "Install ripgrep from the OS package manager")
        require = step_block(main_worker, "Require ripgrep")
        prefix = (
            "\n  ripgrep_probe:\n"
            "    runs-on: ubuntu-24.04\n"
            "    if: ${{ !github.event.pull_request.draft }}\n"
            "    steps:\n"
        )
        for steps, reason in (
            (install.replace("        id: ripgrep\n", "") + fallback + require, "must set an id and continue-on-error"),
            (install + require, "must be followed by a warning package-manager fallback"),
            (install + fallback, "must be followed by an unconditional rg --version step"),
        ):
            with self.subTest(diagnostic=reason):
                self.assert_hardening_fixture_rejected(reason, workflow.rstrip() + "\n" + prefix + steps)

    def test_hardening_requires_main_hosted_sccache_fallback(self) -> None:
        jobs = yaml.safe_load(MAIN_WORKFLOW.read_text(encoding="utf-8"))["jobs"]
        pr_steps = yaml.safe_load(PR_WORKFLOW.read_text(encoding="utf-8"))["jobs"]["test_non_lib"]["steps"]
        self.assertEqual(pr_steps, jobs["test_non_lib"]["steps"])
        retry_name = "Retry checkout"
        retry_if = "steps.checkout.outcome != 'success'"
        checkout_error = "must retain the exact bounded checkout and fail-closed retry"
        for job_id, job in jobs.items():
            steps = job.get("steps", [])
            if job_id == "reuse_pr_sweep" or not any(pinned_action(s.get("uses"), "actions/checkout") for s in steps):
                continue
            with self.subTest(job=job_id):
                checkout, retry = steps[:2]
                self.assertTrue(pinned_action(checkout["uses"], "actions/checkout"))
                self.assertEqual(checkout["id"], "checkout")
                self.assertIs(checkout["continue-on-error"], True)
                self.assertIs(checkout["with"]["persist-credentials"], False)
                self.assertEqual(checkout["timeout-minutes"], 3 if checkout["with"].get("fetch-depth") == 0 else 2)
                self.assertEqual(retry, {"name": retry_name, "uses": checkout["uses"], "with": checkout["with"],
                                         "if": retry_if, "timeout-minutes": 3})
                for outcome in ("success", "failure"):
                    self.assertEqual(eval_step_if(retry["if"], {"steps.checkout.outcome": outcome}), outcome == "failure")

        local = "./.github/actions/sccache-or-nothing"
        inner_setup, clear = yaml.safe_load((REPO_ROOT / SCCACHE_ACTION).read_text())["runs"]["steps"]
        disabled = {"inputs.enabled": "false", "steps.sccache.outcome": "skipped"}
        self.assertFalse(eval_step_if(inner_setup["if"], disabled))
        self.assertTrue(eval_step_if(clear["if"], disabled))
        self.assert_hosted_sccache_reset(clear["run"])
        for job_id in ("rust_build", "lint", "test_non_lib", "scripts", "scripts_windows"):
            name = "Setup sccache for lib inventory" if job_id == "scripts" else "Setup sccache"
            steps = jobs[job_id]["steps"]
            index = next(i for i, step in enumerate(steps) if step.get("name") == name)
            setup, fallback = steps[index:index + 2]
            with self.subTest(job=job_id):
                self.assertEqual((setup["uses"], setup["id"], setup["timeout-minutes"]), (local, "sccache", 3))
                self.assertEqual(setup.get("if"), "runner.environment == 'github-hosted'" if job_id == "rust_build" else None)
                self.assertIs(setup["continue-on-error"], True)
                self.assertEqual(fallback, {"name": "Build uncached after setup timeout", "uses": local,
                                            "if": "steps.sccache.outcome == 'failure'", "with": {"enabled": "false"}})
            if job_id != "rust_build":
                self.assert_hardening_workflow_edits_rejected(MAIN_WORKFLOW, (
                    (job_id, name, f"        uses: {local}\n", f"        uses: {inner_setup['uses']}\n", "must install sccache through"),
                    (job_id, name, None, "", "must retain exactly one"),
                ))
        self.assert_hardening_workflow_edits_rejected(MAIN_WORKFLOW, (
            ("rust_build", "Setup sccache", "        timeout-minutes: 3\n", "", "must retain exactly one"),
            ("reuse_pr_sweep", None, "        timeout-minutes: 2\n", "", "main must retain the exact PR sweep verifier"),
            ("rust_tests", "Install ripgrep", "        timeout-minutes: 2\n", "", "main rust_tests must retain the full sweep job"),
        ))
        self.assert_hardening_workflow_edits_rejected(PR_WORKFLOW, (
            ("test_non_lib", "Build uncached after setup timeout", None, "", "must retain exactly one"),
        ))
        for path, job_id, minutes in ((MAIN_WORKFLOW, "scripts_guards", 3), (PR_WORKFLOW, "test_non_lib", 2)):
            self.assert_hardening_workflow_edits_rejected(path, (
                (job_id, None, f"        timeout-minutes: {minutes}\n", "", checkout_error),
                (job_id, retry_name, "        timeout-minutes: 3\n",
                 "        timeout-minutes: 3\n        continue-on-error: true\n", checkout_error),
            ))

    @staticmethod
    def shared_target_archive_steps():
        for path in workflow_paths():
            workflow = yaml.safe_load(path.read_text(encoding="utf-8"))
            for job_id, job in workflow["jobs"].items():
                for step in job.get("steps", []):
                    if (pinned_action(step.get("uses"), "Swatinem/rust-cache")
                            and step.get("with", {}).get("shared-key") == "cargo-target-debug0-v1"):
                        yield path.name, job_id, workflow, job, step

    def test_linux_jobs_restore_one_target_archive_under_one_key(self) -> None:
        users, key_envs = set(), set()
        for name, job_id, workflow, job, step in self.shared_target_archive_steps():
            users.add((name, job_id))
            self.assertIs(step["with"]["cache-targets"], True)
            env = {**workflow["env"], **job.get("env", {}), **step.get("env", {})}
            prefixes = ("CARGO", "CC", "CFLAGS", "CXX", "CMAKE", "RUST")
            key_envs.add(tuple(sorted((k, str(v)) for k, v in env.items() if k.startswith(prefixes))))
        shared = {"rust_build", "lint", "test_non_lib", "scripts", "scripts_windows"}
        self.assertEqual(users, {(path.name, job) for path in (PR_WORKFLOW, MAIN_WORKFLOW) for job in shared}
                         | {(FAKE_WORKFLOW.name, "test"), (LINUX_WARM_WORKFLOW.name, "linux_cache_warm")})
        self.assertEqual(len(key_envs), 1, "a differing CARGO/RUST env changes the rust-cache key and misses silently")

    def test_shared_target_archive_is_saved_whatever_main_reuses_or_runs_on(self) -> None:
        def saved_by(context):
            for name, job_id, _, job, step in self.shared_target_archive_steps():
                save = step["with"]["save-if"]
                if save is False or (isinstance(save, str) and not eval_expression(save, context)):
                    continue
                labels = [job["runs-on"]]
                if labels[0].startswith("${{"):
                    expression = re.fullmatch(r"\$\{\{ fromJSON\((.*)\) \}\}", " ".join(labels[0].split()))
                    labels = json.loads(eval_expression(expression[1], context))
                hosted = {**context, "runner.environment": "self-hosted" if "self-hosted" in labels else "github-hosted"}
                if eval_step_if(job.get("if"), hosted) and eval_step_if(step.get("if"), hosted):
                    yield name, job_id, labels

        for reused, runner, cold in itertools.product(("true", ""), ("wsl", ""), ("1", "")):
            context = dict.fromkeys((
                "github.event.pull_request.head.repo.full_name", "github.repository", "github.actor",
                "github.event.pull_request.user.login"), "")
            context |= {"github.event_name": "push", "github.ref": "refs/heads/main", "cancelled()": False,
                        "needs.reuse_pr_sweep.outputs.reused": reused, "vars.ADK_CI_BUILD_RUNNER": runner,
                        "env.ADK_CI_COLD_BUILD": cold}
            with self.subTest(reused=reused, runner=runner, cold=cold):
                self.assertEqual(list(saved_by(context)),
                                 [(LINUX_WARM_WORKFLOW.name, "linux_cache_warm", ["ubuntu-24.04"])])
                self.assertEqual(list(saved_by({**context, "github.ref": "refs/pull/1/merge"})), [])

    def test_linux_cache_warm_builds_the_archive_for_every_key_change(self) -> None:
        workflow = yaml.safe_load(LINUX_WARM_WORKFLOW.read_text(encoding="utf-8"))
        triggers = workflow[True]
        self.assertEqual(set(triggers), {"push", "schedule", "workflow_dispatch"})
        self.assertEqual(set(triggers["push"]), {"branches", "paths"})
        self.assertEqual(triggers["push"]["branches"], ["main"])
        self.assertEqual(triggers["schedule"], [{"cron": "45 16 * * *"}])
        tracked = subprocess.run(["git", "ls-files", "Cargo.toml", "crates/*/Cargo.toml", "Cargo.lock", "rust-toolchain*", ".cargo/*"],
                                 cwd=REPO_ROOT, capture_output=True, text=True, check=True).stdout.split()
        self.assertIn("crates/adk-base/Cargo.toml", tracked)
        for path in (*tracked, f".github/workflows/{LINUX_WARM_WORKFLOW.name}"):
            self.assertTrue(selects(triggers["push"]["paths"], path), path)
        job = workflow["jobs"]["linux_cache_warm"]
        self.assertFalse({"needs", "if"} & set(job))
        self.assertIs(job["continue-on-error"], True)
        steps = {step.get("name"): step for step in job["steps"]}
        build = steps["Build lib test dependencies"]
        self.assertEqual(build["if"], f"steps.{steps['Cache Cargo dependencies']['id']}.outputs.cache-hit != 'true'")
        self.assertEqual(build["run"], "cargo test --workspace --exclude adk-upper-relay --lib --no-run")
        self.assertGreaterEqual(job["timeout-minutes"], build["timeout-minutes"] + 30)
        pr_steps = {step.get("name"): step for step in yaml.safe_load(PR_WORKFLOW.read_text(encoding="utf-8"))["jobs"]["rust_build"]["steps"]}
        for name in ("Install Rust toolchain", "Setup sccache", "Ensure swap for the lib test build"):
            self.assertEqual({k: v for k, v in steps[name].items() if k != "if"}, {k: v for k, v in pr_steps[name].items() if k != "if"})

    def test_remote_sccache_is_off_by_default_on_linux_and_preserved_on_windows(self) -> None:
        for path in (PR_WORKFLOW, MAIN_WORKFLOW, FAKE_WORKFLOW, LINUX_WARM_WORKFLOW):
            workflow = yaml.safe_load(path.read_text(encoding="utf-8"))
            for job_id, job in workflow["jobs"].items():
                if not any(step.get("uses") == "./.github/actions/sccache-or-nothing" for step in job.get("steps", [])):
                    continue
                env = {**workflow["env"], **job.get("env", {})}
                if job.get("strategy", {}).get("matrix", {}).get("os") == ["windows-latest"]:
                    self.assertEqual(env.get("SCCACHE_GHA_ENABLED"), "true")
                    continue
                for step in job.get("steps", []):
                    effective = {**env, **step.get("env", {})}
                    self.assertFalse(effective.get("SCCACHE_GHA_ENABLED"),
                                     (path.name, job_id, step.get("name")))

    def test_remote_sccache_requires_an_exact_shared_target_hit_and_a_working_wrapper(self) -> None:
        targets = {(path.name, job) for path in (PR_WORKFLOW, MAIN_WORKFLOW) for job in ("scripts", "test_non_lib")}
        targets.add((FAKE_WORKFLOW.name, "test"))
        seen = set()
        for name, job_id, workflow, job, cache in self.shared_target_archive_steps():
            steps = job["steps"]
            enable = [step for step in steps if "SCCACHE_GHA_ENABLED=true" in step.get("run", "")]
            with self.subTest(workflow=name, job=job_id):
                if (name, job_id) not in targets:
                    self.assertEqual(enable, [])
                    continue
                self.assertEqual(len(enable), 1)
                gate = enable[0]
                self.assertEqual(steps.index(gate), steps.index(cache) + 1)
                self.assertEqual(cache["with"]["cmd-format"], "env -u RUSTC_WRAPPER {0}")
                self.assertEqual(gate["run"], 'echo "SCCACHE_GHA_ENABLED=true" >> "$GITHUB_ENV"')
                for hit, wrapper in itertools.product(("true", "false", ""), ("sccache", "")):
                    context = {f"steps.{cache['id']}.outputs.cache-hit": hit, "env.RUSTC_WRAPPER": wrapper}
                    self.assertEqual(eval_step_if(gate["if"], context), hit == "true" and bool(wrapper))
                mode = workflow["env"]["SCCACHE_GHA_RW_MODE"]
                for event, ref in (("pull_request", "refs/pull/1/merge"), ("pull_request", "refs/heads/main"),
                                   ("push", "refs/heads/main"), ("workflow_dispatch", "refs/heads/topic")):
                    if name == PR_WORKFLOW.name and event != "pull_request":
                        continue
                    self.assertEqual(eval_expression(mode, {"github.event_name": event, "github.ref": ref}),
                                     "READ_WRITE" if event != "pull_request" and ref == "refs/heads/main" else "READ_ONLY")
                seen.add((name, job_id))
        self.assertEqual(seen, targets)

    def test_windows_cross_check_avoids_per_crate_gha_reads(self) -> None:
        cross_check = "scripts/ci/windows_cross_check.py"
        self.assertIn(f'"$PYTHON" {cross_check}', registry_text(REPO_ROOT))
        target = subprocess.run([sys.executable, cross_check, "--print-target"], cwd=REPO_ROOT,
                                capture_output=True, text=True, check=True).stdout.strip()
        self.assertEqual(target, "x86_64-pc-windows-gnu")
        warm = yaml.safe_load(LINUX_WARM_WORKFLOW.read_text(encoding="utf-8"))["jobs"]["linux_cache_warm"]
        cross = [step for step in warm["steps"] if cross_check in step.get("run", "")]
        self.assertEqual([step["run"] for step in cross], [f"python3 {cross_check}"],
                         "without the Windows GNU crates every dependency is a separate GHA cache read")
        self.assertEqual(cross[0]["if"], "steps.cargo_cache.outputs.cache-hit != 'true'")
        self.assertNotIn("continue-on-error", cross[0], "a partial archive would be saved under the full key")
        budget = sum(step.get("timeout-minutes", 0) for step in warm["steps"])
        self.assertGreaterEqual(warm["timeout-minutes"], budget + 30)
        for path in (PR_WORKFLOW, MAIN_WORKFLOW):
            job = yaml.safe_load(path.read_text(encoding="utf-8"))["jobs"]["scripts_windows"]
            run = next(step for step in job["steps"] if step.get("name") == "Run script checks")
            for name in ("CARGO_PROFILE_DEV_DEBUG", "CARGO_PROFILE_TEST_DEBUG"):
                self.assertEqual(run["env"][name], warm["env"][name])

    def test_pr_script_checks_restore_the_archive_only_on_github_hosted_runners(self) -> None:
        for name, job_id, _, _, step in self.shared_target_archive_steps():
            if name == PR_WORKFLOW.name and job_id in ("rust_build", "scripts", "scripts_windows"):
                with self.subTest(job=job_id):
                    for environment in ("github-hosted", "self-hosted"):
                        self.assertEqual(eval_step_if(step.get("if"), {"runner.environment": environment}), environment == "github-hosted")

    def test_ci_sccache_server_outlives_the_uncached_lib_test_rustc(self) -> None:
        # The lib-test rustc runs 20+ minutes after the last cached request; hardening pins only the PR env.
        for path in (PR_WORKFLOW, MAIN_WORKFLOW, NIGHTLY_WORKFLOW):
            with self.subTest(workflow=path.name):
                env = yaml.safe_load(path.read_text(encoding="utf-8"))["env"]
                self.assertEqual(env.get("SCCACHE_IDLE_TIMEOUT"), "0")

    def test_test_lane_baseline_uses_candidate_snapshot_refs(self) -> None:
        pr_workflow = PR_WORKFLOW.read_text(encoding="utf-8")
        main_workflow = MAIN_WORKFLOW.read_text(encoding="utf-8")
        pr_job = job_block(pr_workflow, "scripts")
        main_job = job_block(main_workflow, "scripts")

        for job in (pr_job, main_job):
            self.assertIn("fetch-depth: 2", job)
            self.assertNotIn("origin/main", job)
        self.assertNotIn("workflow_dispatch:", pr_workflow)
        self.assertRegex(
            pr_job, r"(?m)^          TEST_LANE_BASELINE_REF: HEAD\^1$"
        )
        self.assertNotIn("inputs.", pr_job)
        self.assertRegex(
            main_job, r"(?m)^          TEST_LANE_BASELINE_REF: HEAD\^1$"
        )

    def test_required_script_context_is_pr_only(self) -> None:
        pr_workflow = PR_WORKFLOW.read_text(encoding="utf-8")
        self.assertIn("pull_request:", pr_workflow)
        self.assertNotIn("workflow_dispatch:", pr_workflow)
        self.assertNotRegex(pr_workflow, r"(?m)^  push:")
        sys.path.insert(0, str(REPO_ROOT / "scripts/ci"))
        import nextest_required
        self.assertIn("Script checks", nextest_required.CONTEXTS)
        self.assertEqual(yaml.safe_load(pr_workflow)["jobs"]["required_contexts"]["name"],
                         f"${{{{ ({LABEL_GATE}) && '{nextest_required.GATE}' || 'CI required (label ignored)' }}}}")
        self.assertRegex(
            job_block(pr_workflow, "scripts"),
            r"(?m)^          TEST_LANE_BASELINE_REF: HEAD\^1$",
        )
        for workflow_path in workflow_paths():
            workflow = workflow_path.read_text(encoding="utf-8")
            with self.subTest(workflow=workflow_path.name):
                if workflow_path != PR_WORKFLOW:
                    self.assertNotRegex(workflow, r"(?m)^    name: Script checks$")
        main_job = job_block(
            MAIN_WORKFLOW.read_text(encoding="utf-8"), "scripts"
        )
        self.assertIn("name: Main script checks", main_job)
        self.assertNotRegex(main_job, r"(?m)^    name: Script checks$")
        self.assertFalse(
            (REPO_ROOT / ".github/workflows/test-lane-baseline-main.yml").exists()
        )

    def test_dependabot_rotation_preserves_exact_artifact_and_python_wiring(self):
        pins, errors = audit_pins(REPO_ROOT)
        self.assertEqual(errors, [])
        covered = set()
        uses = re.compile(
            r"(?m)^([ \t]*(?:-[ \t]+)?uses:[ \t]*)([^@\s]+)@([0-9a-fA-F]{40})"
            r"(?:([ \t]+#[ \t]+)v[0-9]+(?:\.[0-9]+){0,2}(?=[ \t]*$))?"
        )

        def rotate(path):
            def replace(match):
                indent, action, sha, version_comment = match.groups()
                self.assertEqual(pins[action], sha.lower())
                covered.add(action)
                rotated = hashlib.sha256(f"rotation:{action.lower()}".encode()).hexdigest()[:40]
                self.assertNotEqual(rotated, sha.lower())
                return f"{indent}{action}@{rotated}" + (f"{version_comment}v99.1.2" if version_comment else "")

            return uses.sub(replace, path.read_text(encoding="utf-8"))

        workflows = {path.name: rotate(path) for path in PR_WORKFLOW.parent.glob("*.y*ml")}
        actions = {str(path.relative_to(REPO_ROOT)): rotate(path)
                   for path in (REPO_ROOT / ".github/actions").rglob("action.y*ml")}
        self.assertEqual(covered, set(pins))
        result = self.run_hardening_fixture(workflows.pop(PR_WORKFLOW.name), extra_workflows=workflows, extra_files=actions)
        self.assertEqual(result.returncode, 0, result.stderr)

    def test_hardening_rejects_mutable_external_job_and_step_pins(self):
        ruby = """
require ARGV.fetch(0)
shapes = [
  {"uses" => "other/repo/.github/workflows/build.yml@release"},
  {"steps" => [{"uses" => "actions/cache/restore@v4"}]},
]
shapes.each do |shape|
  begin
    PrNextestWiring.job_fingerprint(shape)
  rescue ArgumentError => error
    raise unless error.message.include?("full 40-character commit SHA")
    next
  end
  abort "mutable use accepted: #{shape}"
end
"""
        result = subprocess.run(["ruby", "-e", ruby, str(REPO_ROOT / PR_NEXTEST_WIRING)],
                                capture_output=True, text=True, check=False)
        self.assertEqual(result.returncode, 0, result.stderr)

    def test_lint_does_not_setup_node(self):
        for workflow in (PR_WORKFLOW, MAIN_WORKFLOW):
            lint = yaml.safe_load(workflow.read_text(encoding="utf-8"))["jobs"]["lint"]
            self.assertFalse(
                any(pinned_action(step.get("uses"), "actions/setup-node") for step in lint["steps"]),
                workflow,
            )

    def _repin_job_hash(
        self, hardening: str, workflow: str, job_id: str
    ) -> str:
        ruby = r"""
require "yaml"
workflow, job_id, wiring = ARGV
require wiring
puts PrNextestWiring.job_fingerprint(YAML.load_file(workflow).fetch("jobs").fetch(job_id))
"""
        with tempfile.TemporaryDirectory() as temp:
            workflow_path = Path(temp) / "ci-pr.yml"
            workflow_path.write_text(workflow, encoding="utf-8")
            digest = subprocess.run(
                ["ruby", "-e", ruby, str(workflow_path), job_id, str(REPO_ROOT / PR_NEXTEST_WIRING)],
                text=True,
                capture_output=True,
                check=False,
            )
        self.assertEqual(digest.returncode, 0, digest.stderr)
        job_match = re.search(
            rf'("{re.escape(job_id)}" => \{{.*?"job_sha256" => ")'
            r"[0-9a-f]{64}",
            hardening,
            re.DOTALL,
        )
        self.assertIsNotNone(job_match)
        assert job_match is not None
        return (
            hardening[: job_match.start()]
            + job_match.group(1)
            + digest.stdout.strip()
            + hardening[job_match.end() :]
        )

    def _run_hardening_with_repinned_pr_nextest_job(self, hardening, workflow, *job_ids, extra_files=None, **fixture):
        original = (REPO_ROOT / PR_NEXTEST_WIRING).read_text(encoding="utf-8")
        wiring = original
        for job_id in job_ids:
            wiring = self._repin_job_hash(wiring, workflow, job_id)
        old_pin = f"verify_helper_hash {PR_NEXTEST_WIRING} {hashlib.sha256(original.encode()).hexdigest()}"
        new_pin = f"verify_helper_hash {PR_NEXTEST_WIRING} {hashlib.sha256(wiring.encode()).hexdigest()}"
        self.assertIn(old_pin, hardening)
        gate = hardening.replace(old_pin, new_pin, 1)
        return self.run_hardening_fixture(
            workflow.replace(CI_RUNNER_HARDENING_SHA256, hashlib.sha256(gate.encode()).hexdigest()),
            hardening_script=gate, extra_files={**(extra_files or {}), PR_NEXTEST_WIRING: wiring}, **fixture,
        )

    def test_nested_libtest_checker_is_required_and_fails_closed(self) -> None:
        hardening = (REPO_ROOT / "scripts/check-ci-runner-hardening.sh").read_text()
        pr = PR_WORKFLOW.read_text().replace(CI_RUNNER_HARDENING_SHA256, hashlib.sha256(hardening.encode()).hexdigest())
        for label, checker in (("missing", None),):
            with self.subTest(checker=label):
                rejected = self.run_hardening_fixture(pr, nested_checker=checker)
                self.assertNotEqual(rejected.returncode, 0, "nested declaration checker must run and fail closed")
                self.assertIn("nested libtest declarations must pass validation", rejected.stderr)

    def run_hardening_fixture(
        self,
        pr_workflow: str,
        extra_workflows: dict[str, str] | None = None,
        workflow_symlinks: dict[str, str] | None = None,
        hardening_script: str | None = None,
        mirror_helper: str | None = None,
        nested_checker: str | None = NESTED_CHECKER_STUB,
        extra_files: dict[str, str] | None = None,
        workflows_directory_symlink: bool = False,
        missing_file: str | None = None,
        unreadable_file: str | None = None,
    ) -> subprocess.CompletedProcess[str]:
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            workflows = root / ".github/workflows"
            workflows.mkdir(parents=True)
            (root / "scripts").mkdir()
            (workflows / "ci-pr.yml").write_text(pr_workflow, encoding="utf-8")
            (workflows / "ci-main.yml").write_text(MAIN_WORKFLOW.read_text(encoding="utf-8"), encoding="utf-8")
            for path in (FAKE_WORKFLOW, LINUX_WARM_WORKFLOW):
                shutil.copyfile(path, workflows / path.name)
            (workflows / WARM_WORKFLOW.name).write_text(WARM_WORKFLOW.read_text(encoding="utf-8"), encoding="utf-8")
            (workflows / "ci-nightly.yml").write_text(NIGHTLY_WORKFLOW.read_text(encoding="utf-8"), encoding="utf-8")
            shutil.copytree(REPO_ROOT / ".github/actions", root / ".github/actions")
            for name, content in (extra_workflows or {}).items():
                (workflows / name).write_text(content, encoding="utf-8")
            script = hardening_script or (
                REPO_ROOT / "scripts/check-ci-runner-hardening.sh"
            ).read_text(encoding="utf-8")
            (root / "scripts/check-ci-runner-hardening.sh").write_text(
                script, encoding="utf-8"
            )
            helper = mirror_helper or (
                REPO_ROOT / "scripts/required-check-mirror.sh"
            ).read_text(encoding="utf-8")
            (root / "scripts/required-check-mirror.sh").write_text(
                helper, encoding="utf-8"
            )
            shutil.copytree(REPO_ROOT / "scripts/ci/checks.d", root / "scripts/ci/checks.d")
            for helper in ("nextest_required.py", "cargo_test_filters.py", "generated_artifact_steps.rb", "actions_supply_chain.rb",
                           "main_script_check_shards.rb", "reuse_pr_sweep.py", Path(PR_NEXTEST_WIRING).name, Path(PR_NEXTEST_WORKER).name,
                           "preinstalled_tools_wiring.rb", "nextest_archives.py", "nextest_base_rerun.py", "runner-memory.sh", "nextest-timing-prefetch.sh",
                           "prepare-fake-e2e.sh"):
                (root / "scripts/ci" / helper).write_bytes((REPO_ROOT / "scripts/ci" / helper).read_bytes())
            # Workflow fixtures isolate wiring; the real checker has its own declaration tests.
            if nested_checker is not None:
                (root / "scripts/ci/nested_libtest.py").write_text(nested_checker, encoding="utf-8")
            for name, content in (extra_files or {}).items():
                (root / name).parent.mkdir(parents=True, exist_ok=True)
                (root / name).write_text(content, encoding="utf-8")
            for name, target in (workflow_symlinks or {}).items():
                (workflows / name).symlink_to(target)
            if missing_file is not None:
                (root / missing_file).unlink()
            if unreadable_file is not None:
                (root / unreadable_file).chmod(0)
            if workflows_directory_symlink:
                target = workflows.with_name("workflow-sources")
                workflows.rename(target)
                workflows.symlink_to(target.name, target_is_directory=True)
            return subprocess.run(
                ["bash", "scripts/check-ci-runner-hardening.sh"],
                cwd=root,
                text=True,
                capture_output=True,
                check=False,
            )

    def assert_hardening_fixture_rejected(self, diagnostic, pr_workflow=None, **fixture) -> None:
        if pr_workflow is None:
            pr_workflow = PR_WORKFLOW.read_text(encoding="utf-8")
        result = self.run_hardening_fixture(pr_workflow, **fixture)
        self.assertEqual(result.returncode, 1, result.stderr)
        self.assertIn(diagnostic, result.stderr)

    def assert_hardening_workflow_edits_rejected(self, path: Path, cases) -> None:
        workflow = path.read_text(encoding="utf-8")
        for job_name, step_name, old, new, diagnostic in cases:
            with self.subTest(workflow=path.name, job=job_name, step=step_name, diagnostic=diagnostic):
                job = job_block(workflow, job_name) if job_name else workflow
                source = step_block(job, step_name) if step_name else job
                edited = source.replace(old, new, 1) if old is not None else new
                self.assertTrue(edited != source, f"fixture edit did not change {old!r}")
                candidate = workflow.replace(job, job.replace(source, edited, 1), 1)
                if path == PR_WORKFLOW:
                    self.assert_hardening_fixture_rejected(diagnostic, candidate)
                else:
                    self.assert_hardening_fixture_rejected(diagnostic, extra_workflows={path.name: candidate})

    def test_hardening_rejection_catalog_repository_inputs(self) -> None:
        helper = "scripts/ci/generated_artifact_steps.rb"
        mirror = "scripts/required-check-mirror.sh"
        cases = (
            ("nested declarations", "nested libtest declarations must pass validation",
             {"nested_checker": None}),
            ("filtered cargo command", "cargo test commands must not carry a name filter",
             {"extra_workflows": {MAIN_WORKFLOW.name: MAIN_WORKFLOW.read_text().replace(
                 "cargo test --doc ClaudeBinary", "cargo test --doc ClaudeBinary\n          cargo test --lib ignored", 1)}}),
            ("missing pinned helper", f"missing {helper}", {"missing_file": helper}),
            ("changed pinned helper", f"{helper} content hash mismatch", {"extra_files": {helper: "# changed\n"}}),
            ("missing mirror", f"missing {mirror}", {"missing_file": mirror}),
            ("changed mirror", f"{mirror} content hash mismatch", {"mirror_helper": "# changed\n"}),
            ("missing PR", "ERROR: missing .github/workflows/ci-pr.yml",
             {"missing_file": ".github/workflows/ci-pr.yml"}),
        )
        for label, diagnostic, fixture in cases:
            with self.subTest(case=label):
                self.assert_hardening_fixture_rejected(diagnostic, **fixture)
        if os.geteuid() != 0:
            for path in (helper, mirror):
                with self.subTest(unreadable=path):
                    self.assert_hardening_fixture_rejected(f"cannot hash {path}", unreadable_file=path)

    def test_hardening_rejection_catalog_repository_workflows(self) -> None:
        probe = "name: Policy probe\non: push\njobs:\n  probe:\n    runs-on: ubuntu-24.04\n    steps:\n      - run: true\n"
        cases = (
            ("floating hosted Ubuntu label", "probe.yaml must pin hosted Ubuntu to ubuntu-24.04",
             {"extra_workflows": {"probe.yaml": probe.replace("ubuntu-24.04", "ubuntu-latest")}}),
            ("floating hosted Ubuntu fallback", "probe.yaml must pin hosted Ubuntu to ubuntu-24.04",
             {"extra_workflows": {"probe.yaml": probe.replace("ubuntu-24.04", "${{ fromJSON(vars.X && '[\"x\"]' || '[\"ubuntu-latest\"]') }}")}}),
            ("workflow directory symlink", ".github/workflows must not be a symlink",
             {"workflows_directory_symlink": True}),
            ("workflow file symlink", "linked.yaml must not be a symlink",
             {"workflow_symlinks": {"linked.yaml": "ci-pr.yml"}}),
            ("nested entry symlink", ".github/workflows/nested/linked.yaml must not be a symlink",
             {"extra_files": {".github/workflows/nested/target.yaml": probe},
              "workflow_symlinks": {"nested/linked.yaml": "target.yaml"}}),
            ("incomplete wrapper reset", "probe.yaml clears RUSTC_WRAPPER but not SCCACHE_GHA_ENABLED",
             {"extra_workflows": {"probe.yaml": probe.replace("run: true", "run: echo RUSTC_WRAPPER=")}}),
            ("alias", "probe.yaml: cannot parse YAML",
             {"extra_workflows": {"probe.yaml": probe.replace("probe:", "probe: &job") + "  alias: *job\n"}}),
            ("jobs shape", "probe.yaml: jobs must be a YAML mapping",
             {"extra_workflows": {"probe.yaml": "name: No jobs\non: push\njobs: []\n"}}),
            ("retired variable", "probe.yaml: hosted runner policy forbids vars.MACOS_RUNNER",
             {"extra_workflows": {"probe.yaml": probe.replace("ubuntu-24.04", "${{ vars.MACOS_RUNNER }}")}}),
            ("hosted runner", "probe.yaml: jobs.probe.runs-on violates repository hosted runner policy",
             {"extra_workflows": {"probe.yaml": probe.replace("ubuntu-24.04", "self-hosted")}}),
            ("typed YAML key", "probe.yaml: job IDs must be strings",
             {"extra_workflows": {"probe.yaml": probe.replace("probe:", "yes:")}}),
            ("duplicate YAML key", "probe.yaml: duplicate job IDs are forbidden: probe",
             {"extra_workflows": {"probe.yaml": probe + probe.split("jobs:\n", 1)[1]}}),
            ("required check publisher", "probe.yaml: required CI required check must be published only by",
             {"extra_workflows": {"probe.yaml": probe.replace("  probe:\n", "  probe:\n    name: CI required\n")}}),
            ("check-writing permission", "probe.yaml: <workflow> must not grant checks: write",
             {"extra_workflows": {"probe.yaml": probe.replace("jobs:", "permissions: {checks: write}\njobs:")}}),
            ("check-runs source", "scripts/check-probe.sh: no CI file may call the check-runs API",
             {"extra_files": {"scripts/check-probe.sh": "# check-runs\n"}}),
        )
        for label, diagnostic, fixture in cases:
            with self.subTest(case=label):
                self.assert_hardening_fixture_rejected(diagnostic, **fixture)

    def test_hardening_rejection_catalog_pr_contract(self) -> None:
        pr = PR_WORKFLOW.read_text(encoding="utf-8")
        scripts = "scripts"
        changes = job_block(pr, "changes")
        cases = (
            (None, None, None, "jobs: [\n", "ci-pr.yml: cannot parse YAML"),
            (None, None, None, "jobs: []\n", "ci-pr.yml: jobs must be a YAML mapping"),
            (None, None, changes, changes * 2, "ci-pr.yml: duplicate job IDs are forbidden: changes"),
            (None, None, "  cancel-in-progress: true\n", "  cancel-in-progress: false\n", "exact fork-safe cancellation policy"),
            (None, None, "  pull_request:\n", "  workflow_dispatch:\n  pull_request:\n", "required PR contexts must be triggered only by pull_request"),
            (None, None, ", ready_for_review, labeled]", ", labeled]", "pull_request must retain the default events plus ready_for_review"),
            (None, None, ", labeled]", "]", "pull_request must retain the default events plus ready_for_review and labeled"),
            (None, None, " != 'ci-retest' && format(", " == '' && format(", "exact fork-safe cancellation policy"),
            ("changes", None, f" && ({LABEL_GATE})", "", 'required needs closure job "changes" must exist with its exact if'),
            ("required_contexts", None, f" && ({LABEL_GATE})", "", 'required needs closure job "required_contexts" must exist with its exact if'),
            ("required_contexts", None, " || 'CI required (label ignored)'", " || 'CI required'", "required_contexts must retain its exact judge, pins and needs"),
            ("test_evidence", None, " && needs.changes.result != 'skipped'", "", 'required needs closure job "test_evidence" must exist with its exact if'),
            (scripts, None, None, "", "Script checks runner job (scripts) must be a YAML mapping"),
            (scripts, None, "&& !cancelled()", "&& success()", "Script checks runner job must use !cancelled()"),
            (scripts, None, "    needs: changes\n", "    needs: changes\n    continue-on-error: true\n", "Script checks runner job must not be allowed to continue on error"),
            (scripts, None, "    needs: changes\n", "    needs: [changes]\n", "Script checks runner job must retain exact needs"),
            ("changes", None, f"    if: {CHANGES_IF}", "    if: always()", 'required needs closure job "changes" must exist with its exact if'),
            ("rust_build", None, "    needs: changes\n", "    needs: {job: changes}\n", "required needs closure job rust_build has unsupported needs shape"),
            ("rust_build", None, "ADK_CI_BUILD_RUNNER == 'wsl'", "ADK_CI_BUILD_RUNNER != 'hosted'", "hosted runner policy"),
            ("required_contexts", None, "      - check_fast_cross_os_targets\n", "", "required needs closure changed"),
            ("required_contexts", "Reject draft PR", "          exit 1\n", "          exit 0\n", "required_contexts must retain its exact judge, pins and needs"),
            ("required_contexts", "Reject draft PR", "        shell: bash\n", '        shell: "bash"\n', "required_contexts source bytes changed"),
            ("check_macos_tests", None, "    if: ${{ !github.event.pull_request.draft &&", "    if: ${{", "every non-judge job must defer draft PRs"),
        )
        self.assert_hardening_workflow_edits_rejected(PR_WORKFLOW, cases)

    def test_hardening_rejection_catalog_pr_aggregate(self) -> None:
        scripts = "scripts"
        aggregate = "Run script checks"
        evidence = "Upload giant-file progress evidence"
        cases = (
            (scripts, aggregate, None, "", 'must retain exactly one "Run script checks" step'),
            (scripts, aggregate, "        shell: bash\n", "        shell: bash\n        if: false\n", '"Run script checks" step must not define if'),
            (scripts, aggregate, "        shell: bash\n", "        shell: bash\n        continue-on-error: true\n", '"Run script checks" step must not continue on error'),
            (scripts, aggregate, "./scripts/ci-script-checks.sh", "true", '"Run script checks" step must run exactly'),
            (scripts, aggregate, "        shell: bash\n", "        shell: sh\n", "Script checks aggregate effective execution changed"),
            ("scripts_guards", aggregate, "vars.PR_CAP_MODE || 'enforce'", "'off'", "Script checks shard job scripts_guards must retain the exact fixed job surface"),
            ("scripts_guards", evidence, "        if: always()\n", "        if: success()\n", "giant-file progress evidence upload must remain exact and unconditional"),
            ("scripts_guards", None, "    timeout-minutes: 45\n", "    timeout-minutes: 46\n", "Script checks shard job scripts_guards must retain the exact fixed job surface"),
            # Raw YAML sees the last spelling of shell. Psych treats the tagged key as distinct.
            ("scripts_guards", aggregate, "        shell: bash\n", "        shell: sh\n        !!binary shell: bash\n", "Script checks shard scripts_guards effective execution changed"),
        )
        self.assert_hardening_workflow_edits_rejected(PR_WORKFLOW, cases)

    def test_hardening_rejection_catalog_pr_setup(self) -> None:
        scripts = "scripts"
        toolchain = "Install Rust toolchain for lib inventory"
        job = yaml.safe_load(PR_WORKFLOW.read_text(encoding="utf-8"))["jobs"][scripts]
        rust_action = action_pin(job["steps"], "dtolnay/rust-toolchain")
        cases = (
            (scripts, "Ensure swap for the lib test build", "        if: runner.environment == 'github-hosted'\n", "", "Script checks must retain the hosted-only swap step"),
            (scripts, toolchain, "      - name: Install Rust", "      - name: Provision Rust", 'Script checks must retain exactly one "Install Rust toolchain for lib inventory"'),
            (scripts, toolchain, rust_action, "dtolnay/rust-toolchain@stable", 'Script checks "Install Rust toolchain for lib inventory" must use'),
            (scripts, toolchain, '"1.94.1"', '"1.94.0"', 'Script checks "Install Rust toolchain for lib inventory" must pin Rust'),
            (scripts, "Enable remote sccache on exact archive hit", "== 'true' && env.RUSTC_WRAPPER", "!= '' && env.RUSTC_WRAPPER",
             "must enable remote sccache only on the exact shared archive hit"),
            (scripts, "Cache Cargo dependencies for lib inventory", "          cache-bin: false\n", "          cache-bin: true\n", 'Script checks "Cache Cargo dependencies for lib inventory" must retain cache-bin'),
            ("rust_build", "Upload nextest plan", "          name: nextest-plan\n", "          name: nextest-copy\n", "artifact uploads must stay in approved jobs with their exact names"),
        )
        self.assert_hardening_workflow_edits_rejected(PR_WORKFLOW, cases)

    def test_hardening_rejection_catalog_pr_jobs(self) -> None:
        cross = "check_fast_cross_os"
        relay = "relay_authority_mutations"
        rust_build = "rust_build"
        cases = (
            ("changes", None, "              - 'scripts/exact_rust_test_proof.py'\n", "", "exact Rust proof owner scripts/exact_rust_test_proof.py must select rust_compile exactly once"),
            (cross, None, "    name: Fast check", "    name: Renamed check", "cross-OS job must retain exact name"),
            (cross, None, "    needs: changes\n", "    needs: [changes]\n", "cross-OS job must retain exact needs"),
            (cross, None, "    runs-on: ${{ matrix.os }}\n", "    runs-on: windows-latest\n", "cross-OS job must retain exact runs-on"),
            (cross, None, "    strategy:\n", "    strategy: []\n    unused:\n", "cross-OS job must retain its matrix strategy"),
            (cross, None, "      fail-fast: false\n", "      fail-fast: true\n", "cross-OS job matrix must fail independently"),
            (cross, None, "        os: [windows-latest]\n", "        os: [ubuntu-24.04]\n", "cross-OS job must retain the Windows matrix"),
            (rust_build, "Ensure swap for the lib test build", 'with: {size-gb: "24"}', 'with: {size-gb: "25"}', "PR rust_build must retain the exact swap step"),
            ("rust_scope", None, "      fail-fast: false\n", "      fail-fast: true\n", "must use the validated sweep matrix without fail-fast"),
            (relay, None, "    timeout-minutes: 80\n", "    timeout-minutes: 0120\n", "relay-authority mutations job must retain exact raw timeout-minutes"),
            (relay, None, '      CARGO_PROFILE_DEV_DEBUG: "0"\n', '      CARGO_PROFILE_DEV_DEBUG: "1"\n', "relay-authority mutations job must set job-level CARGO_PROFILE_DEV_DEBUG"),
            (relay, None, "    timeout-minutes: 80\n", "    timeout-minutes: 80\n    extra: true\n", "relay-authority mutations job semantic structure or command inventory changed"),
        )
        self.assert_hardening_workflow_edits_rejected(PR_WORKFLOW, cases)

    def test_hardening_rejection_catalog_pr_steps(self) -> None:
        cross = "check_fast_cross_os"
        relay = "relay_authority_mutations"
        fetch = "Fetch Cargo dependencies"
        cargo_check = "cargo check"
        cases = (
            (relay, fetch, "        run: cargo fetch --locked\n", "        run: false\n", '"Fetch Cargo dependencies" must use a shell run block'),
            (relay, fetch, "        shell: bash\n", "        shell: sh\n", '"Fetch Cargo dependencies" must use explicit bash'),
            (relay, fetch, "        shell: bash\n", "        shell: bash\n        if: false\n", '"Fetch Cargo dependencies" must retain exact if policy'),
            (relay, fetch, "        shell: bash\n", "        shell: bash\n        continue-on-error: true\n", '"Fetch Cargo dependencies" must retain exact continue-on-error policy'),
            (relay, fetch, "        timeout-minutes: 10\n", "        timeout-minutes: 11\n", '"Fetch Cargo dependencies" must retain exact timeout policy'),
            (relay, fetch, "        timeout-minutes: 10\n", "        timeout-minutes: 012\n", '"Fetch Cargo dependencies" must retain exact raw timeout policy'),
            (relay, fetch, "          BASH_ENV: /dev/null\n", "          BASH_ENV: /tmp/profile\n", '"Fetch Cargo dependencies" must pin exact step env'),
            (relay, fetch, "cargo fetch --locked", "cargo fetch", '"Fetch Cargo dependencies" must retain the exact cargo/test command list'),
            (cross, cargo_check, "      - name: cargo check\n", "      - run: true\n        env: {CARGO_PROFILE_DEV_DEBUG: '1'}\n      - name: cargo check\n", "must not set CARGO_PROFILE_DEV_DEBUG"),
            (cross, cargo_check, "      - name: cargo check\n", "      - run: echo CARGO_PROFILE_DEV_DEBUG\n      - name: cargo check\n", "must not mutate CARGO_PROFILE_DEV_DEBUG at runtime"),
            (cross, cargo_check, None, "", 'cross-OS job must retain exactly one "cargo check" step'),
        )
        self.assert_hardening_workflow_edits_rejected(PR_WORKFLOW, cases)

    def test_hardening_rejection_catalog_runner_memory(self) -> None:
        pr = PR_WORKFLOW.read_text(encoding="utf-8")
        start = step_block(job_block(pr, "lint"), "Start runner memory sampler")
        dashboard = "dashboard"
        cases = (
            (dashboard, "dashboard build/test", "      - name: dashboard build/test\n",
             start + "      - name: dashboard build/test\n", "job dashboard must not contain runner memory observers"),
            ("lint", "Save runner memory checkpoint", None, "", "job lint must upload its checkpoint before the build"),
            ("lint", "just lint", "      - name: just lint\n", "      - name: Renamed lint\n", "job lint runner memory boundaries must surround exactly"),
            ("lint", "Start runner memory sampler", "        shell: bash\n", "        shell: sh\n", "job lint must retain exact runner memory observer steps"),
            ("lint", "Start runner memory sampler", "      - name: Start runner memory sampler", "      - run: true\n      - name: Start runner memory sampler", "job lint must start memory observation immediately after checkout"),
            ("lint", "Upload runner memory", None, "", "job lint must summarize and upload memory last"),
        )
        self.assert_hardening_workflow_edits_rejected(PR_WORKFLOW, cases)

    def test_hardening_rejection_catalog_main_lint(self) -> None:
        main_lint = "Main lint and non-lib tests"
        test_non_lib = "test_non_lib"
        cases = (
            (None, None, "ci-main-${{ github.ref }}-${{ github.sha }}", "ci-main-${{ github.ref }}", "main must retain its per-SHA concurrency"),
            (None, None, "  cancel-in-progress: false\n", "  cancel-in-progress: true\n", "main must retain its per-SHA concurrency"),
            (test_non_lib, None, None, "", "job test_non_lib is missing"),
            ("lint", None, f"    name: {main_lint}\n", "    name: Renamed lint\n", f'job lint must be named "{main_lint}"'),
            (test_non_lib, None, "    needs: reuse_pr_sweep\n", "    needs: lint\n", "job test_non_lib must run when no PR sweep was reused"),
            ("lint", "just fmt-check", "        run: just fmt-check\n", "        run: just fmt-check\n        continue-on-error: false\n", 'job lint step "just fmt-check" must not set continue-on-error'),
            ("lint", "just fmt-check", "        run: just fmt-check\n", "        run: just fmt-check\n        if: false\n", 'job lint step "just fmt-check" must retain if'),
            ("lint", "just lint", "          set -o pipefail\n", "", "main Clippy observation must retain exact argv and fail-closed compilation"),
            ("lint", "Upload Clippy observation", None, "", "main Clippy observation upload must remain exact"),
            ("lint", None, "    runs-on: ubuntu-24.04\n", "    runs-on: macos-latest\n", "main lint must run on ubuntu-24.04"),
            ("lint", None, '      CARGO_BUILD_JOBS: "2"\n', '      CARGO_BUILD_JOBS: "3"\n', "main lint must cap concurrent Cargo builds at two"),
            ("lint", "just fmt-check", "        run: just fmt-check\n", "        run: just fmt-check\n        env: {CARGO_BUILD_JOBS: '3'}\n", "main lint steps must not override the Cargo build cap"),
            ("lint", "just lint", "        shell: bash\n", "        shell: sh\n", "main Clippy diff gate must retain exact fail-closed execution"),
            ("lint", None, "          fetch-depth: 2\n", "          fetch-depth: 1\n", "main Clippy diff gate requires the base commit checkout"),
            ("lint", "Install Rust toolchain", '"1.94.1"', '"1.94.0"', "main Clippy diff gate requires the pinned toolchain"),
        )
        self.assert_hardening_workflow_edits_rejected(MAIN_WORKFLOW, cases)

    def test_hardening_rejection_catalog_main_and_nightly_tests(self) -> None:
        test_non_lib = "test_non_lib"
        cases = (
            ("rust_build", None, "ADK_CI_BUILD_RUNNER == 'wsl'", "ADK_CI_BUILD_RUNNER != 'hosted'", "hosted runner policy"),
            (test_non_lib, "Non-lib tests and doctests", "        shell: bash\n", "        shell: sh\n", "job test_non_lib must retain the exact non-lib tests and doctests step"),
            (test_non_lib, None, '      CARGO_BUILD_JOBS: "2"\n', '      CARGO_BUILD_JOBS: "3"\n', "job test_non_lib must cap concurrent Cargo builds at two"),
            ("lint", "just fmt-check", "        run: just fmt-check\n", "        run: cargo test --bins\n", "lint must keep non-lib tests and doctests in the dedicated job"),
            ("rust_tests", None, None, "", "job rust_tests must exist in both workflows"),
            ("rust_tests", None, "    needs: rust_build\n", "    needs: [rust_build]\n", "main rust_tests must keep needs"),
            ("rust_build", None, "--retry-mode all-once", "--retry-mode policy", "main rust_build must retain the full sweep job"),
            ("rust_build", "Upload nextest baseline", "          retention-days: 14\n", "          retention-days: 3\n", "main rust_build must upload the plan as nextest-baseline for 14 days"),
            ("lint", "just fmt-check", "        run: just fmt-check\n", "        run: cargo test --lib\n", "only rust_build, rust_tests and test_evidence may run the main lib tests"),
        )
        self.assert_hardening_workflow_edits_rejected(MAIN_WORKFLOW, cases)
        self.assert_hardening_workflow_edits_rejected(NIGHTLY_WORKFLOW, (
            ("rust_build", None, "--retry-mode policy", "--retry-mode all-once", "nightly rust_build must retain the full sweep job"),
            ("dashboard", None, "    steps:\n", "    steps:\n      - run: cargo test --lib\n", "nightly lib tests run only in rust_build, rust_tests, test_evidence"),
        ))

    def test_hardening_rejection_catalog_windows_warm(self) -> None:
        job = "windows_cache_warm"
        warm = WARM_WORKFLOW.read_text(encoding="utf-8")
        cases = (
            (None, None, job_block(warm, job), "  other:\n    runs-on: windows-latest\n", "job windows_cache_warm is missing"),
            (None, None, "  workflow_dispatch:\n", "", "triggers must be exactly push, schedule and workflow_dispatch"),
            (None, None, "      - main\n", "      - other\n", "push must run on main only, filtered by paths alone"),
            (None, None, "      - Cargo.lock\n", "", "push paths must be exactly"),
            (None, None, "30 16 * * *", "0 16 * * *", "must keep exactly one daily schedule"),
            (None, None, "  SCCACHE_GHA_RW_MODE: READ_WRITE\n", "  SCCACHE_GHA_RW_MODE: READ_ONLY\n", "sccache must write the shared GHA cache"),
            (None, None, "  CARGO_TERM_COLOR: always\n", "  CARGO_TERM_COLOR: never\n", "workflow CARGO/RUST env must equal"),
        )
        self.assert_hardening_workflow_edits_rejected(WARM_WORKFLOW, cases)

    def test_hardening_rejection_catalog_windows_warm_jobs(self) -> None:
        job = "windows_cache_warm"
        cases = (
            (job, None, '      CARGO_PROFILE_DEV_DEBUG: "0"\n', '      CARGO_PROFILE_DEV_DEBUG: "1"\n', "env must equal check_fast_cross_os"),
            (job, "Provision Python 3.11", '"3.11"', '"3.12"', "setup steps before the compile must equal check_fast_cross_os"),
            (job, "cargo check", "        shell: bash\n", "        shell: sh\n", "compile step shell/env must equal check_fast_cross_os"),
            (job, "cargo check", "cargo check --workspace --all-targets", "cargo check --workspace", "cargo check must equal check_fast_cross_os"),
            (job, "Cache Cargo dependencies", "          save-if:", "          unused:", "rust-cache must save the shared key from main only"),
            (job, "Build lib test binary", " --no-run", "", "must build exactly check + lib test binary without running tests"),
            (job, None, "    continue-on-error: true\n", "    continue-on-error: true\n    if: false\n", "must not gate or depend on other jobs"),
            (job, None, "    continue-on-error: true\n", "    continue-on-error: false\n", "must stay advisory"),
            (job, None, "    runs-on: windows-latest\n", "    runs-on: ubuntu-24.04\n", "must run on windows-latest"),
        )
        self.assert_hardening_workflow_edits_rejected(WARM_WORKFLOW, cases)
        self.assert_hardening_workflow_edits_rejected(PR_WORKFLOW, (
            ("check_fast_cross_os", None, None, "", "ci-pr.yml job check_fast_cross_os is missing"),
        ))
        self.assert_hardening_workflow_edits_rejected(MAIN_WORKFLOW, (
            (None, None, "jobs:\n", "jobs:\n  windows_cache_warm:\n    runs-on: windows-latest\n", "a second warm would double the Windows minutes"),
        ))

    def test_hardening_rejects_routing_outside_repository_hosted_runner_policy(self) -> None:
        pr_workflow = PR_WORKFLOW.read_text(encoding="utf-8")
        probe = "name: Runner probe\non: push\npermissions: {contents: read}\njobs:\n  probe:\n    runs-on: macos-15\n    steps:\n      - run: echo ok\n"
        variants = {
            "scalar": "    runs-on: self-hosted\n",
            "matrix-custom-candidate": (
                "    runs-on: ${{ matrix.os }}\n"
                "    strategy:\n      matrix:\n        os: [ubuntu-24.04, agentdesk-macos]\n"
            ),
            "matrix-policy-include-missing-runner": (
                "    runs-on: ${{ matrix.runner }}\n"
                "    strategy:\n      matrix:\n"
                "        include: [{runner: macos-15}, {target: custom}]\n"
            ),
        }
        # One probe per rule; alternating suffixes keep both .yml and .yaml scanned.
        for index, (name, runner) in enumerate(variants.items()):
            path = ("runner-probe.yml", "extra.yaml")[index % 2]
            with self.subTest(runner=name, workflow=path):
                mutated = probe.replace("    runs-on: macos-15\n", runner, 1)
                self.assertNotEqual(mutated, probe)
                result = self.run_hardening_fixture(
                    pr_workflow, extra_workflows={path: mutated}
                )
                self.assertNotEqual(result.returncode, 0)
                self.assertIn("hosted runner policy", result.stderr)
                if name.startswith("matrix-policy-"):
                    self.assertIn("explicitly enumerated static matrix runner axis", result.stderr)
                    self.assertIn("every include row must specify that axis", result.stderr)
                    self.assertIn("exclude cannot approve forbidden candidates", result.stderr)

    def test_hardening_accepts_hosted_labels_and_repository_policy_static_matrices(self) -> None:
        variants = {
            label: f"    runs-on: {label}\n"
            for label in ("ubuntu-24.04",)
        }
        variants.update({
            "label-mapping-singleton-list": "    runs-on: {labels: [ubuntu-24.04]}\n",
            "matrix-axis-include-exclude": (
                "    runs-on: ${{ matrix.os }}\n"
                "    strategy:\n      matrix:\n        os: [ubuntu-24.04, macos-latest]\n"
                "        include: [{os: windows-latest}]\n"
                "        exclude: [{os: macos-latest}]\n"
            ),
        })
        for name, runner in variants.items():
            with self.subTest(runner=name):
                workflow = "name: Runner probe\non: push\npermissions: {contents: read}\njobs:\n  probe:\n" + runner
                workflow += "    steps:\n      - run: echo ok\n"
                result = self.run_hardening_fixture(
                    PR_WORKFLOW.read_text(encoding="utf-8"), {"runner-probe.yaml": workflow}
                )
                self.assertEqual(result.returncode, 0, result.stderr)

    def test_hardening_distinguishes_retired_variable_reads_from_prose(self) -> None:
        variants = {
            "variable-prose": ("name", "Explain vars.MACOS_RUNNER retirement", True),
            "actual-dot-read": ("env", {"RUNNER": "${{ vars.MACOS_RUNNER }}"}, False),
        }
        for name, (key, value, accepted) in variants.items():
            with self.subTest(case=name):
                workflow = {"name": "Runner probe", "on": "push", "permissions": {"contents": "read"}, "jobs": {"probe": {
                    "runs-on": "ubuntu-24.04", "steps": [{"run": "echo ok", key: value}],
                }}}
                result = self.run_hardening_fixture(
                    PR_WORKFLOW.read_text(encoding="utf-8"),
                    {"runner-probe.yaml": yaml.safe_dump(workflow)},
                )
                self.assertEqual(result.returncode, 0 if accepted else 1, result.stderr)
                if not accepted:
                    self.assertIn("forbids vars.MACOS_RUNNER references", result.stderr)

    def test_hardening_accepts_every_repository_workflow(self) -> None:
        result = self.run_hardening_fixture(
            PR_WORKFLOW.read_text(encoding="utf-8"),
            {path.name: path.read_text(encoding="utf-8") for path in workflow_paths()},
        )
        self.assertEqual(result.returncode, 0, result.stderr)

    def test_windows_warm_times_out_steps_before_advisory_job(self) -> None:
        job = yaml.safe_load(WARM_WORKFLOW.read_text(encoding="utf-8"))["jobs"]["windows_cache_warm"]
        self.assertIs(job["continue-on-error"], True)
        compile_steps = [step for step in job["steps"] if "cargo" in step.get("run", "")]
        self.assertEqual(len(compile_steps), 2)
        for step in compile_steps:
            timeout = step.get("timeout-minutes")
            self.assertIs(type(timeout), int, f"warm {step['name']} needs a native step deadline")
            self.assertGreater(timeout, 0)
        budget = sum(step["timeout-minutes"] for step in compile_steps)
        self.assertGreaterEqual(job["timeout-minutes"], budget + 30)

    def test_hardening_rejects_windows_warm_that_misses_pr_cache_key_or_trigger(self) -> None:
        source = WARM_WORKFLOW.read_text(encoding="utf-8")
        main = MAIN_WORKFLOW.read_text(encoding="utf-8")
        warm_job = source[source.index("  # Warms the shared cargo registry cache"):]
        variants = {
            "missing": (source.replace("  windows_cache_warm:\n", "  windows_cache_warmed:\n", 1), None, "windows_cache_warm is missing"),
            "save-if": (source.replace("${{ github.ref == 'refs/heads/main' }}", "${{ github.event_name == 'pull_request' }}"),
                        None, "rust-cache must save the shared key from main only"),
            "env drift": (source.replace('      CARGO_PROFILE_TEST_DEBUG: "0"\n    steps:', "    steps:", 1), None, "env must equal check_fast_cross_os"),
            "runs tests": (source.replace("cargo test --workspace --lib --no-run", "cargo test --workspace --lib"), None, "without running tests"),
            "sccache disabled": (source.replace('  SCCACHE_GHA_ENABLED: "true"\n', '  SCCACHE_GHA_ENABLED: "false"\n', 1), None, "sccache must write"),
            "lockfile not watched": (source.replace("      - Cargo.lock\n", "", 1), None, "push paths must be exactly"),
            "warmed on every PR": (source.replace("  workflow_dispatch:\n", "  workflow_dispatch:\n  pull_request:\n", 1), None, "triggers must be exactly"),
            "every five minutes": (source.replace('"30 16 * * *"', '"*/5 * * * *"', 1), None, "exactly one daily schedule"),
            "push off main": (source.replace("      - main\n", "      - release\n", 1), None, "push must run on main only"),
            "still warmed on every main push": (source, main.rstrip("\n") + "\n\n" + warm_job, "a second warm would double"),
        }
        for name, (mutated, mutated_main, reason) in variants.items():
            with self.subTest(name):
                self.assertNotEqual((mutated, mutated_main), (source, None))
                extra = {WARM_WORKFLOW.name: mutated, **({"ci-main.yml": mutated_main} if mutated_main else {})}
                result = self.run_hardening_fixture(PR_WORKFLOW.read_text(encoding="utf-8"), extra)
                self.assertNotEqual(result.returncode, 0)
                self.assertIn(reason, result.stderr)

    def test_hardening_rejects_flow_sequence_manual_trigger(self) -> None:
        source = PR_WORKFLOW.read_text(encoding="utf-8")
        mutated = re.sub(
            r"(?ms)^on:\n.*?^concurrency:\n",
            "on: [pull_request, workflow_dispatch]\n\nconcurrency:\n",
            source,
            count=1,
        )
        self.assertNotEqual(mutated, source)
        result = self.run_hardening_fixture(mutated)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("triggered only by pull_request", result.stderr)

    def test_hardening_rejects_yaml_manual_duplicate_required_check(self) -> None:
        duplicate = """\
name: Duplicate required check
on: [push, workflow_dispatch]
jobs:
  bypass:
    name: "CI required "
    runs-on: ubuntu-24.04
    steps:
      - run: true
"""
        result = self.run_hardening_fixture(
            PR_WORKFLOW.read_text(encoding="utf-8"),
            {"manual-bypass.yaml": duplicate},
        )
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("must publish the required check only from the required_contexts judge", result.stderr)
        self.assertIn("manual-bypass.yaml", result.stderr)

    def test_hardening_accepts_clean_yaml_workflow(self) -> None:
        workflow = """\
name: Clean workflow
on: push
permissions: {contents: read}
jobs:
  clean:
    name: Documentation check
    runs-on: ubuntu-24.04
    steps:
      - run: true
"""
        result = self.run_hardening_fixture(
            PR_WORKFLOW.read_text(encoding="utf-8"),
            {"clean.yaml": workflow},
        )
        self.assertEqual(result.returncode, 0, result.stderr)

    def test_hardening_accepts_unrelated_matrix_job_name(self) -> None:
        workflow = """\
name: Matrix workflow
on: push
permissions: {contents: read}
jobs:
  matrix:
    name: Build (${{ matrix.os }})
    runs-on: ${{ matrix.os }}
    strategy:
      matrix:
        os: [ubuntu-24.04]
    steps:
      - run: true
"""
        result = self.run_hardening_fixture(
            PR_WORKFLOW.read_text(encoding="utf-8"),
            {"matrix.yaml": workflow},
        )
        self.assertEqual(result.returncode, 0, result.stderr)

    def test_hardening_rejects_full_expression_required_check(self) -> None:
        workflow = """\
name: Dynamic bypass
on: workflow_dispatch
jobs:
  bypass:
    name: ${{ 'CI required' }}
    runs-on: ubuntu-24.04
    steps:
      - run: true
"""
        result = self.run_hardening_fixture(
            PR_WORKFLOW.read_text(encoding="utf-8"),
            {"dynamic-bypass.yaml": workflow},
        )
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("must publish the required check only from the required_contexts judge", result.stderr)
        self.assertIn("dynamic-bypass.yaml", result.stderr)

    def test_hardening_rejects_split_expression_required_check(self) -> None:
        workflow = """\
name: Split dynamic bypass
on: workflow_dispatch
jobs:
  bypass:
    name: CI require${{ 'd' }}
    runs-on: ubuntu-24.04
    steps:
      - run: true
"""
        result = self.run_hardening_fixture(
            PR_WORKFLOW.read_text(encoding="utf-8"),
            {"split-bypass.yml": workflow},
        )
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("must publish the required check only from the required_contexts judge", result.stderr)
        self.assertIn("split-bypass.yml", result.stderr)

    def test_hardening_rejects_matrix_name_with_required_static_check(self) -> None:
        workflow = """\
name: Matrix suffix bypass
on: workflow_dispatch
jobs:
  bypass:
    name: CI required (${{ matrix.os }})
    runs-on: ${{ matrix.os }}
    strategy:
      matrix:
        os: [ubuntu-24.04]
    steps:
      - run: true
"""
        result = self.run_hardening_fixture(
            PR_WORKFLOW.read_text(encoding="utf-8"),
            {"matrix-bypass.yml": workflow},
        )
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("must publish the required check only from the required_contexts judge", result.stderr)
        self.assertIn("matrix-bypass.yml", result.stderr)

    def test_hardening_rejects_multiple_job_name_expressions(self) -> None:
        names = (
            "${{ matrix.a }}${{ matrix.b }}",
        )
        for index, name in enumerate(names):
            with self.subTest(name=name):
                workflow = f"""\
name: Multiple expression bypass
on: workflow_dispatch
jobs:
  bypass:
    name: {name}
    runs-on: ubuntu-24.04
    steps:
      - run: true
"""
                filename = f"multiple-expression-{index}.yaml"
                result = self.run_hardening_fixture(
                    PR_WORKFLOW.read_text(encoding="utf-8"),
                    {filename: workflow},
                )
                self.assertNotEqual(result.returncode, 0)
                self.assertIn(
                    "must publish the required check only from the required_contexts judge", result.stderr
                )
                self.assertIn(filename, result.stderr)

    def test_hardening_rejects_yaml_aliases_by_policy(self) -> None:
        workflow = """\
name: Aliased workflow
on: push
jobs:
  first: &shared_job
    name: Documentation check
    runs-on: ubuntu-24.04
    steps:
      - run: true
  second: *shared_job
"""
        result = self.run_hardening_fixture(
            PR_WORKFLOW.read_text(encoding="utf-8"),
            {"aliased.yaml": workflow},
        )
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("cannot parse YAML", result.stderr)
        self.assertIn("aliased.yaml", result.stderr)

    def test_hardening_rejects_non_string_yaml_job_keys(self) -> None:
        workflow = PR_WORKFLOW.read_text(encoding="utf-8")
        collision = (
            "  yes:\n"
            "    name: Script checks\n"
            "    runs-on: ubuntu-24.04\n"
            "    steps:\n"
            "      - run: true\n\n"
            "  on:\n"
            "    name: harmless schema-collision decoy\n"
            "    runs-on: ubuntu-24.04\n"
            "    steps:\n"
            "      - run: true\n\n"
        )
        mutated = workflow.replace(
            "  required_contexts:\n",
            collision + "  required_contexts:\n",
            1,
        )
        self.assertNotEqual(mutated, workflow)
        result = self.run_hardening_fixture(mutated)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("job IDs must be strings", result.stderr)
        self.assertIn("non-string YAML job keys", result.stderr)

    def test_hardening_rejection_catalog_yaml_11_job_keys(self) -> None:
        workflow = PR_WORKFLOW.read_text(encoding="utf-8")
        for key in ("yes",):
            with self.subTest(key=key):
                probe = (
                    f"  {key}:\n"
                    "    name: harmless key probe\n"
                    "    runs-on: ubuntu-24.04\n"
                    "    steps:\n"
                    "      - run: true\n\n"
                )
                mutated = workflow.replace(
                    "  required_contexts:\n",
                    probe + "  required_contexts:\n",
                    1,
                )
                diagnostic = (
                    f"ambiguous YAML plain job keys must be quoted or renamed: {json.dumps(key)}"
                    if key in ("y", "n") else "non-string YAML job keys"
                )
                self.assert_hardening_fixture_rejected(diagnostic, mutated)
        quoted = workflow.replace(
            "  required_contexts:\n",
            '  "yes":\n    name: quoted-key probe\n    if: ${{ !github.event.pull_request.draft }}\n    runs-on: ubuntu-24.04\n    steps:\n      - run: true\n\n  required_contexts:\n',
            1,
        )
        self.assertEqual(self.run_hardening_fixture(quoted).returncode, 0)

    def test_fixed_surfaces_use_raw_github_scalar_values(self) -> None:
        workflow = PR_WORKFLOW.read_text(encoding="utf-8")
        judge = job_block(workflow, "required_contexts")
        cases = (
            ("plain yes is not the true boolean", judge, "        continue-on-error: true\n", "        continue-on-error: yes\n"),
        )
        for label, job, old, new in cases:
            with self.subTest(case=label):
                mutated = workflow.replace(job, job.replace(old, new, 1), 1)
                self.assertNotEqual(mutated, workflow)
                result = self.run_hardening_fixture(mutated)
                self.assertEqual(result.returncode, 1, result.stderr)

    def test_nightly_notification_suite_is_executable_and_failure_is_fatal(self) -> None:
        aggregate = registry_text(REPO_ROOT)
        start = aggregate.index("# Nightly notification contract (#6006).")
        end = aggregate.index("# End nightly notification contract.", start)
        block = aggregate[start:end]
        with tempfile.TemporaryDirectory() as tmp:
            probe = Path(tmp) / "python-probe"
            journal = Path(tmp) / "argv"
            probe.write_text('#!/bin/bash\nprintf "%s\\n" "$@" > "$JOURNAL"\nexit "$PROBE_RC"\n')
            probe.chmod(0o755)
            for rc in (0, 17):
                result = subprocess.run(["bash", "-c", "set -euo pipefail\n" + block],
                    env={"PATH": os.environ["PATH"], "PYTHON": str(probe),
                         "JOURNAL": str(journal), "PROBE_RC": str(rc)},
                    capture_output=True, text=True)
                self.assertEqual(result.returncode, rc, result.stderr)
                self.assertEqual(journal.read_text().splitlines(),
                                 ["-m", "unittest", "tests.test_nightly_ci_triage"])

    def test_rust_test_source_checks_run_fatally_in_the_contracts_shard(self) -> None:
        title = "Rust test source wiring and PG classification"
        script = REPO_ROOT / "scripts/ci-script-checks.sh"
        env = {k: v for k, v in os.environ.items() if not k.startswith("SCRIPT_CHECK_")}
        listing = subprocess.run(
            ["bash", str(script)], cwd=REPO_ROOT, capture_output=True, text=True,
            env={**env, "SCRIPT_CHECK_LIST": "1", "SCRIPT_CHECK_SHARD": "contracts"},
        )
        self.assertIn(f"contracts\t{title}", listing.stdout.splitlines(), listing.stderr)
        lines = registry_text(REPO_ROOT).splitlines()
        start = lines.index(f'if run_check contracts "{title}"; then') + 1
        after = next(i for i in range(start, len(lines)) if lines[i].startswith("if run_check "))
        block = "\n".join(lines[start:max(i for i in range(start, after) if lines[i] == "fi")])
        with tempfile.TemporaryDirectory() as tmp:
            probe, journal = Path(tmp) / "python-probe", Path(tmp) / "argv"
            probe.write_text('#!/bin/bash\nprintf "%s\\n" "$1" >> "$JOURNAL"\n[ "$1" != "$FAIL_ON" ]\n')
            probe.chmod(0o755)

            def run(fail_on: str = "") -> tuple[int, list[str]]:
                journal.write_text("")
                done = subprocess.run(
                    ["bash", "--noprofile", "--norc", "-c", "set -euo pipefail\n" + block],
                    env={"PATH": os.environ["PATH"], "PYTHON": str(probe), "JOURNAL": str(journal), "FAIL_ON": fail_on},
                    capture_output=True, text=True,
                )
                return done.returncode, journal.read_text().splitlines()

            calls = ["scripts/ci/rust_test_sources.py", "scripts/ci/pg_test_classifier.py"]
            self.assertEqual(run(), (0, calls))
            for index, call in enumerate(calls):
                with self.subTest(failing=call):
                    self.assertEqual(run(call), (1, calls[:index + 1]))

        # #8895 S2-B2: one PR invocation, in contracts, whose failure reaches the required judge.
        sys.path.insert(0, str(REPO_ROOT / "scripts/ci"))
        import nextest_required
        import script_check_inputs
        jobs = yaml.safe_load(PR_WORKFLOW.read_text(encoding="utf-8"))["jobs"]
        placed = [job_id for job_id, job in jobs.items() for step in job.get("steps", [])
                  if "rust_test_sources.py check" in str(step.get("run", ""))]
        self.assertEqual(placed, [])
        self.assertEqual(registry_text(REPO_ROOT).count("rust_test_sources.py check"), 1)
        contracts = jobs["scripts_contracts"]
        self.assertEqual(contracts["if"], MIRROR_IF)
        self.assertEqual(next(s for s in contracts["steps"] if s.get("name") == "Run script checks")["env"]["SCRIPT_CHECK_SHARD"], "contracts")
        self.assertIn("scripts_contracts", jobs["required_contexts"]["needs"])
        for source in ("src/**", "tests/**.rs", "Cargo.toml", "crates/**",
                       "scripts/ci/rust_test_sources.py", "scripts/ci/pg_test_classifier.py"):
            self.assertIn(source, script_check_inputs.SOURCE_SCAN_INPUTS[title])
        judged = {job for gates in nextest_required.CONTEXTS.values() for group, _ in gates for job in group}
        for sweep_cache, outcome, expected in (("", "success", True), ("", "failure", False), ("", "skipped", False),
                                               ("full", "skipped", True)):
            needs = {job: {"result": "skipped" if sweep_cache or job.startswith(("rust", "base", "test", "fake")) else "success"}
                     for job in judged}
            needs["scripts_contracts"] = {"result": outcome}
            needs["changes"] = {"result": "success", "outputs": {
                "sweep_cache": sweep_cache, **dict.fromkeys(("rust_build", "rust_tests", "rust_or_policy", "relay_contract",
                    "high_risk_recovery", "dashboard", "cross_os_rust", "relay_authority_mutations"), "false"), "rust_tests_skip": "true"}}
            with self.subTest(sweep_cache=sweep_cache, contracts=outcome):
                self.assertEqual(nextest_required.gate_verdict(needs, "success")[0], expected)


class StatechartsMatrixWorkflowTests(unittest.TestCase):
    def setUp(self) -> None:
        self.workflow = yaml.safe_load((REPO_ROOT / ".github/workflows/statecharts-tlc.yml").read_text())
        self.tlc = self.workflow["jobs"]["tlc"]
        self.summary = self.workflow["jobs"]["summary"]

    def step(self, job, name):
        return next(step for step in job["steps"] if step.get("name") == name)

    def test_java_setup_preserves_tlc_jdk_and_diagnostics(self) -> None:
        java = next(step for step in self.tlc["steps"] if pinned_action(step.get("uses"), "actions/setup-java"))
        self.assertEqual(java["with"], {"distribution": "temurin", "java-version": "17", "problem-matcher": True})

    def test_matrix_covers_every_shard_and_does_not_cancel_siblings(self) -> None:
        strategy = self.tlc["strategy"]
        self.assertEqual(strategy, {"fail-fast": False, "matrix": {"shard": [0, 1, 2, 3, 4, 5, 6, 7]}})
        self.assertEqual(self.tlc["timeout-minutes"], 45)
        self.assertEqual(self.step(self.tlc, "Checker self-tests").get("if"), "${{ matrix.shard == 0 }}")
        check = self.step(self.tlc, "Check models against per-model expectations")
        self.assertEqual(check["env"]["SHARD_INDEX"], "${{ matrix.shard }}")
        self.assertIn('--shard-index "$SHARD_INDEX" --shard-count 8', check["run"])
        self.assertIn("--timeout 300 --jobs 2", check["run"])
        self.assertIn('--report-json "$RUNNER_TEMP/tlc-${SHARD_INDEX}.json"', check["run"])
        self.assertIn('--summary "$GITHUB_STEP_SUMMARY"', check["run"])
        aggregate = self.step(self.summary, "Verify coverage and summarize all shards")
        shard_counts = re.findall(r"--shard-count\s+(\d+)\b", check["run"] + "\n" + aggregate["run"])
        self.assertEqual(shard_counts, [str(len(strategy["matrix"]["shard"]))] * 2)

    def test_every_shard_uploads_a_distinct_report_even_on_failure(self) -> None:
        upload = self.step(self.tlc, "Upload shard timings and coverage")
        self.assertEqual(upload["if"], "always()")
        self.assertEqual(upload["with"]["name"], "statecharts-tlc-${{ matrix.shard }}-attempt-${{ github.run_attempt }}")
        self.assertEqual(upload["with"]["path"], "${{ runner.temp }}/tlc-${{ matrix.shard }}.json")
        self.assertEqual(upload["with"]["if-no-files-found"], "error")

    def test_report_always_validates_all_artifacts_against_the_same_pr_selection(self) -> None:
        self.assertEqual(self.summary["needs"], "tlc")
        self.assertEqual(self.summary["if"], "always()")
        self.assertEqual(self.summary["permissions"], {"contents": "read"})
        download = self.step(self.summary, "Download all shard reports")
        self.assertEqual(download["with"]["pattern"], "statecharts-tlc-*")
        self.assertFalse(download["with"].get("merge-multiple", False))
        aggregate = self.step(self.summary, "Verify coverage and summarize all shards")
        self.assertEqual(aggregate["if"], "always()")
        self.assertNotIn("continue-on-error", aggregate)
        self.assertIn('--aggregate-reports "$RUNNER_TEMP/tlc-reports" --shard-count 8', aggregate["run"])
        self.assertEqual(aggregate["env"]["TLC_RESULT"], "${{ needs.tlc.result }}")
        self.assertIn('--upstream-result "$TLC_RESULT"', aggregate["run"])
        for job in (self.tlc, self.summary):
            checkout = next(s for s in job["steps"] if pinned_action(s.get("uses"), "actions/checkout"))
            self.assertEqual(checkout["with"]["ref"], "${{ github.event.pull_request.head.sha || github.sha }}")
        for key in ("BASE_SHA", "HEAD_SHA"):
            self.assertEqual(aggregate["env"][key], self.step(self.tlc, "Check models against per-model expectations")["env"][key])
        self.assertIn('args+=(--base "$BASE_SHA" --head "$HEAD_SHA")', aggregate["run"])

    def test_nightly_alert_covers_failed_cancelled_skipped_and_missing_shards(self) -> None:
        report = self.workflow["jobs"]["report"]
        self.assertEqual(report["needs"], ["tlc", "summary"])
        self.assertEqual(report["permissions"], {"issues": "write"})
        states = ("success", "failure", "cancelled", "skipped", "")
        for event in ("pull_request", "schedule", "workflow_dispatch"):
            for result in states:
                for aggregate in states:
                    context = {"github.event_name": event, "needs.tlc.result": result,
                               "needs.summary.result": aggregate}
                    with self.subTest(context=context):
                        self.assertEqual(eval_step_if(report["if"], context), event == "schedule" and
                                         (result != "success" or aggregate != "success"))


if __name__ == "__main__":
    unittest.main()
