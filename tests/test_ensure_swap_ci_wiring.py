"""Contracts for the hosted-runner swap safety net and the memory probe."""

from __future__ import annotations

import copy
import json
import os
import re
import stat
import subprocess
import tempfile
import textwrap
import unittest
from functools import cache
from pathlib import Path
from unittest import mock

import yaml
from scripts.ci.check_action_pins import action_pin
from scripts.ci.comment_only_gate import RUNTIME_GUIDES
from scripts.ci.script_check_registry import CHECKS_DIR, RUNNER, check_files, registry_text
from tests.test_fast_check_ci_wiring import eval_expression, eval_step_if


REPO_ROOT = Path(__file__).resolve().parents[1]
ENSURE_SWAP = REPO_ROOT / ".github/actions/ensure-swap/ensure-swap.sh"
SWAP_ACTION = "./.github/actions/ensure-swap"
SCCACHE_ACTION = "./.github/actions/sccache-or-nothing"
MOZILLA_SCCACHE_ACTION = "mozilla-actions/sccache-action"
DUAL_RUNNER_WORKFLOWS = (".github/workflows/ci-main.yml", ".github/workflows/ci-pr.yml")

# Ubuntu jobs that link the lib test binary or run workspace clippy, per workflow.
EXPECTED_SWAP_JOBS = {
    ".github/workflows/ci-pr.yml": {
        "rust_build",
        "pg15_owner_proof",
        "lint",
        "scripts",
        "relay_authority_mutations",
    },
    ".github/workflows/ci-main.yml": {
        "rust_build",
        "lint",
        "scripts",
    },
    ".github/workflows/ci-nightly.yml": {
        "rust_build",
        "relay_authority_mutations_full",
    },
}
LIB_BUILD_MARKERS = (
    re.compile(r"cargo test\b[^\n]*--lib\b"),
    re.compile(r"\bcargo nextest archive\b"),
    re.compile(r"\bnextest_ci\.py archive\b"),
    re.compile(r"\bjust test-postgres"),
    re.compile(r"--observe-selection"),
    re.compile(r"run_relay_authority_mutations\.sh"),
    re.compile(r"\bjust cargo-check\b|\bcargo check\b[^\n]*--all-targets\b"),
)
CLIPPY_MARKER = re.compile(r"\bjust lint\b|\bcargo clippy\b")
# The shared lib producer replaced these duplicate per-job selection observers.
REMOVED_OBSERVER_STEPS = ("Observe curated lane selections", "Require observer summary")


def needs_swap(step: dict, job: dict) -> bool:
    run = str(step.get("run", ""))
    if CLIPPY_MARKER.search(run) or any(marker.search(run) for marker in LIB_BUILD_MARKERS):
        return True
    # The cargo Script checks shard keeps Rust for the lib inventory fallback.
    shard = (step.get("env") or {}).get("SCRIPT_CHECK_SHARD")
    return "ci-script-checks.sh" in run and shard == "cargo"


def runs_on_ubuntu(job: dict) -> bool:
    # A matrix runs-on is resolved from its os list.
    runs_on = str(job.get("runs-on", ""))
    if "matrix.os" in runs_on:
        oses = ((job.get("strategy") or {}).get("matrix") or {}).get("os") or []
        return any("ubuntu" in str(os_name) for os_name in oses)
    return "ubuntu" in runs_on


def memory_observer_problems(jobs: dict, script: str) -> list[str]:
    """Why PR CI's memory observers would no longer report their command's own status."""
    problems = [
        f"{job_id} still runs {step.get('name')!r}"
        for job_id, job in jobs.items() for step in job.get("steps", [])
        if step.get("name") in REMOVED_OBSERVER_STEPS
        or "--observe-selection" in str(step.get("run", ""))
    ]
    lines = [line.strip() for line in script.splitlines()]
    if lines[1:2] != ["set -euo pipefail"]:
        problems.append("ci-script-checks.sh must start with set -euo pipefail")
    problems += [f"relaxed shell option: {line!r}" for line in lines if re.match(r"set \+", line)]
    return problems


def expected_df(target: Path) -> str:
    """The df -h line a fake df prints: /, /mnt (or its parent), nearest existing target."""
    mnt = "/mnt" if os.path.exists("/mnt") else "/"
    while not target.exists():
        target = target.parent
    return f"DF-H / {mnt} {target}"


# Prints the paths df -h was asked about; the -Pm free-space probe gets a table.
FAKE_DF_H = '[ "$1" = "-h" ] && { shift; echo "DF-H $*"; exit 0; }\n'


def write_tool(directory: Path, name: str, body: str) -> None:
    path = directory / name
    path.write_text("#!/usr/bin/env bash\n" + textwrap.dedent(body), "utf-8")
    path.chmod(path.stat().st_mode | stat.S_IXUSR)


@cache
def workflow_text(path: Path) -> str:
    return path.read_text(encoding="utf-8")


@cache
def workflow_document(path: Path) -> dict:
    return yaml.safe_load(workflow_text(path))


def ubuntu_build_jobs(path: Path) -> set[str]:
    return {
        job_id for job_id, job in workflow_document(path)["jobs"].items()
        if runs_on_ubuntu(job)
        and any(needs_swap(step, job) for step in job.get("steps", []))
    }


class SwapStepWiring(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        cls.addClassCleanup(workflow_text.cache_clear)
        cls.addClassCleanup(workflow_document.cache_clear)

    def test_ci_main_ignores_runtime_guide_only_pushes(self) -> None:
        path = REPO_ROOT / ".github/workflows/ci-main.yml"
        workflow = yaml.load(workflow_text(path), Loader=yaml.BaseLoader)
        ignored_paths = workflow["on"]["push"].get("paths-ignore", [])
        assets = (REPO_ROOT / "scripts/runtime-assets.txt").read_text(encoding="utf-8").splitlines()
        self.assertCountEqual(RUNTIME_GUIDES, ignored_paths)
        self.assertCountEqual(RUNTIME_GUIDES, [path for path in assets if path.split("/")[0] == "prompts"])

    def test_rust_jobs_route_only_trusted_events_to_self_hosted_runners(self):
        hosted = ["ubuntu-24.04"]
        repo = "owner/project"

        wsl = ["self-hosted", "linux", "x64", "adk-wsl-rust"]
        build_routes = {
            "": hosted,
            "hosted": hosted,
            "self-hosted": hosted,
            "unapproved-runner": hosted,
            "wsl": wsl,
        }

        human = "contributor"
        bot = "dependabot[bot]"
        cases = (
            ("push", "refs/heads/main", None, None, human, True),
            ("push", "refs/heads/topic", None, None, human, False),
            ("workflow_dispatch", "refs/heads/main", None, None, human, True),
            ("pull_request", "refs/pull/1/merge", repo, human, human, True),
            ("pull_request", "refs/pull/1/merge", repo, human, bot, False),
            ("pull_request", "refs/pull/2/merge", "fork/project", human, human, False),
            ("pull_request", "refs/pull/3/merge", None, human, human, False),
            ("pull_request", "refs/pull/4/merge", repo, bot, human, False),
            ("pull_request", "refs/pull/4/merge", repo, bot, bot, False),
            ("pull_request_target", "refs/heads/main", repo, human, human, False),
            ("workflow_run", "refs/heads/main", repo, None, human, False),
        )
        for workflow in DUAL_RUNNER_WORKFLOWS:
            document = workflow_document(REPO_ROOT / workflow)
            jobs = document["jobs"]
            is_main = workflow.endswith("ci-main.yml")
            expected_events = (
                # The only dispatch input is the opt-in cold lib-test build measurement (#8588).
                {"push": {"branches": ["main"]}, "workflow_dispatch": {"inputs": {"cold_build": {
                    "description": "Measure the lib-test build peak from an empty target dir with compiler caches bypassed (#8588)",
                    "type": "boolean", "default": False}}}}
                if is_main
                else {"pull_request": {"types": ["opened", "synchronize", "reopened", "ready_for_review"]}}
            )
            events = document[True]
            if is_main:
                push = {key: value for key, value in events["push"].items() if key != "paths-ignore"}
                events = {**events, "push": push}
            self.assertEqual(events, expected_events, workflow)
            runners = {"rust_build": build_routes}
            self.assertEqual(jobs["test_non_lib"]["runs-on"], "ubuntu-24.04")
            if is_main:
                self.assertEqual(jobs["rust_tests"]["runs-on"], "ubuntu-24.04")
            else:
                worker_routes = {
                    "adk-test": ["self-hosted", "linux", "x64", "adk-test"],
                    "adk-wsl-test": ["self-hosted", "linux", "x64", "adk-wsl-test"],
                    "ubuntu-latest": hosted,
                    "unapproved-runner": hosted,
                }
                for job_id in ("rust_scope", "rust_tests"):
                    runners[job_id] = worker_routes
            for job_id, routes in runners.items():
                expression = re.fullmatch(r"\$\{\{ fromJSON\((.+)\) \}\}", jobs[job_id]["runs-on"])
                self.assertIsNotNone(expression, (workflow, job_id))
                worker = job_id in ("rust_scope", "rust_tests")
                selector = "matrix.runs_on" if worker else "vars.ADK_CI_BUILD_RUNNER"
                for event, ref, head_repo, author, actor, trusted in cases:
                    use_route = trusted and (not worker or event == "pull_request")
                    for option, route in routes.items():
                        with self.subTest(
                            workflow=workflow, job=job_id, event=event, ref=ref,
                            head_repo=head_repo, author=author, actor=actor, option=option,
                        ):
                            selected = eval_expression(expression[1], {
                                "github.event_name": event,
                                "github.ref": ref,
                                "github.event.pull_request.head.repo.full_name": head_repo,
                                "github.event.pull_request.user.login": author,
                                "github.actor": actor,
                                "github.repository": repo,
                                selector: option,
                            })
                            self.assertEqual(json.loads(selected), route if use_route else hosted)

    def test_rust_build_uses_only_the_caches_and_swap_for_its_runner(self):
        for workflow in DUAL_RUNNER_WORKFLOWS:
            job = workflow_document(REPO_ROOT / workflow)["jobs"]["rust_build"]
            actions = {SWAP_ACTION, action_pin(job["steps"], "Swatinem/rust-cache"), SCCACHE_ACTION}
            hosted_steps = [step for step in job["steps"] if step.get("uses") in actions
                            or step.get("uses", "").partition("@")[0] == MOZILLA_SCCACHE_ACTION]
            self.assertEqual({step["uses"] for step in hosted_steps}, actions)
            self.assertEqual(len(hosted_steps), len(actions))
            uncached, = [step for step in job["steps"] if step.get("name") == "Disable remote compiler cache"]
            for environment, hosted in (("github-hosted", True), ("self-hosted", False)):
                with self.subTest(workflow=workflow, environment=environment):
                    context = {"runner.environment": environment}
                    for step in hosted_steps:
                        self.assertEqual(eval_step_if(step.get("if"), context), hosted, step["name"])
                    self.assertEqual(eval_step_if(uncached.get("if"), context), not hosted)
                    if not hosted:
                        self.assertIn('ADK_CARGO_PRIORITY=1\\n\' >> "$GITHUB_ENV"', uncached["run"])
            self.assertLess(job["steps"].index(uncached),
                            next(i for i, step in enumerate(job["steps"]) if needs_swap(step, job)))
            self.assertIn("RUSTC_WRAPPER=\\nSCCACHE_GHA_ENABLED=\\n", uncached["run"])

    def test_lint_always_uses_the_hosted_runner_setup(self):
        for workflow in DUAL_RUNNER_WORKFLOWS:
            with self.subTest(workflow=workflow):
                job = workflow_document(REPO_ROOT / workflow)["jobs"]["lint"]
                self.assertEqual(job["runs-on"], "ubuntu-24.04")
                rust_cache = action_pin(job["steps"], "Swatinem/rust-cache")
                install = action_pin(job["steps"], "taiki-e/install-action")
                actions = {SWAP_ACTION, rust_cache, SCCACHE_ACTION, install}
                hosted_steps = [step for step in job["steps"] if step.get("uses") in actions
                                or step.get("uses", "").partition("@")[0] == MOZILLA_SCCACHE_ACTION]
                self.assertEqual({step["uses"] for step in hosted_steps}, actions)
                self.assertEqual(len(hosted_steps), len(actions))
                for step in hosted_steps:
                    self.assertNotIn("if", step)
                inputs = {step["uses"]: step.get("with") for step in hosted_steps}
                self.assertEqual(inputs[install], {"tool": "just@1.51.0"})
                self.assertEqual(inputs[rust_cache], {
                    "cache-targets": False,
                    "cache-bin": False,
                    "shared-key": "cargo-dependencies-v2",
                    "save-if": "${{ github.ref == 'refs/heads/main' }}",
                })
                self.assertFalse(any(step.get("name") == "Disable remote compiler cache" for step in job["steps"]))

    def test_rust_build_bypasses_cargo_slot_only_for_self_hosted_nextest_queries(self):
        slot = "ADK_CARGO_SLOT_HELD"
        query = re.compile(
            r"(?P<prefix>\$\{\{ [^{}\n]+ \}\})?"
            r"(?P<command>cargo nextest (?:--version\b|(?:list|run) [^|)\n]*?--archive-file\b))"
        )
        for workflow in DUAL_RUNNER_WORKFLOWS:
            with self.subTest(workflow=workflow):
                document = workflow_document(REPO_ROOT / workflow)
                job = document["jobs"]["rust_build"]
                steps = job["steps"]
                for scope in (document, job, *steps):
                    self.assertNotIn(slot, scope.get("env", {}))
                run = "\n".join(step.get("run", "") for step in steps)
                # The archive step lists under the slot itself on self-hosted runners only.
                self.assertIn("python3 scripts/ci/nextest_ci.py archive ", run)
                calls = list(query.finditer(run.replace("\\\n", "")))
                commands = {call["command"] for call in calls}
                self.assertIn("cargo nextest --version", commands)
                for call in calls:
                    prefix = call["prefix"]
                    self.assertIsNotNone(prefix, call["command"])
                    for environment, expected in (("self-hosted", f"{slot}=1 "), ("github-hosted", "")):
                        self.assertEqual(eval_expression(prefix, {"runner.environment": environment}), expected)
                self.assertEqual(run.count(slot), len(calls))

    def test_every_ubuntu_lib_build_job_adds_swap_before_its_first_cargo_step(self) -> None:
        for relative, expected in EXPECTED_SWAP_JOBS.items():
            self.assertEqual(ubuntu_build_jobs(REPO_ROOT / relative), expected, relative)
            jobs = workflow_document(REPO_ROOT / relative)["jobs"]
            for job_id in sorted(expected):
                with self.subTest(workflow=relative, job=job_id):
                    steps = jobs[job_id]["steps"]
                    swaps = [i for i, s in enumerate(steps) if s.get("uses") == SWAP_ACTION]
                    self.assertEqual(len(swaps), 1, "exactly one ensure-swap step")
                    swap = swaps[0]
                    checkout = next(
                        i for i, s in enumerate(steps)
                        if str(s.get("uses", "")).startswith("actions/checkout@")
                    )
                    first_cargo = min(
                        i for i, s in enumerate(steps)
                        if "cargo" in str(s.get("run", "")) or needs_swap(s, jobs[job_id])
                    )
                    self.assertLess(checkout, swap, "local action needs the checkout")
                    self.assertLess(swap, first_cargo, "swap must exist before the build")
                    first_build = next(s for s in steps if needs_swap(s, jobs[job_id]))
                    hosted_only = ((relative in DUAL_RUNNER_WORKFLOWS and job_id == "rust_build")
                                   or (relative.endswith("ci-pr.yml") and job_id == "scripts"))
                    expected_gate = (
                        ("runner.environment == 'github-hosted'",)
                        if hosted_only else (None, first_build.get("if"))
                    )
                    self.assertIn(steps[swap].get("if"), expected_gate)

    def observer_inputs(self, path: Path = REPO_ROOT / ".github/workflows/ci-pr.yml") -> tuple[dict, str]:
        return workflow_document(path)["jobs"], registry_text(REPO_ROOT)

    def test_shared_pr_workflow_detects_a_restored_observer_in_a_copy(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "ci-pr.yml"
            path.write_text(
                "jobs:\n  rust_build:\n    runs-on: ubuntu-24.04\n    steps:\n      - run: cargo test --lib\n",
                encoding="utf-8",
            )
            with (
                mock.patch.object(Path, "read_text", autospec=True, side_effect=Path.read_text) as read,
                mock.patch.object(yaml, "safe_load", wraps=yaml.safe_load) as parse,
            ):
                self.assertEqual(ubuntu_build_jobs(path), {"rust_build"})
                jobs, script = self.observer_inputs(path)
            changed = copy.deepcopy(jobs)
            changed["rust_build"]["steps"].append({"name": REMOVED_OBSERVER_STEPS[0]})
            self.assertEqual(memory_observer_problems(changed, script),
                             [f"rust_build still runs {REMOVED_OBSERVER_STEPS[0]!r}"])
            self.assertEqual(memory_observer_problems(jobs, script), [])
            self.assertEqual(sum(call.args[0] == path for call in read.call_args_list), 1)
            parse.assert_called_once()

    def test_observe_steps_report_memory_without_changing_their_pipeline(self) -> None:
        jobs, script = self.observer_inputs()
        self.assertEqual(memory_observer_problems(jobs, script), [])

    def test_observers_that_change_or_hide_their_status_fail(self) -> None:
        jobs, script = self.observer_inputs()
        restored = {
            "name": REMOVED_OBSERVER_STEPS[0], "shell": "bash",
            "run": "set -o pipefail\npython3 "
                   "scripts/check.py --observe-selection "
                   "--workflow .github/workflows/ci-pr.yml --job high-risk-recovery | tee x.log\n",
        }
        script_mutants = {
            "no-errexit": script.replace("set -euo pipefail", "set -uo pipefail", 1),
            "no-pipefail": script.replace("set -euo pipefail", "set -eu", 1),
            "relaxed-later": f"{script}set +e\n",
        }
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / CHECKS_DIR).mkdir(parents=True)
            (root / RUNNER).write_bytes((REPO_ROOT / RUNNER).read_bytes())
            for path in check_files(REPO_ROOT):
                (root / CHECKS_DIR / path.name).write_bytes(path.read_bytes())
            relaxed = check_files(root)[-1]
            relaxed.write_text(relaxed.read_text("utf-8").replace("\nfi\n", "\nset +e\nfi\n"))
            self.assertNotEqual(memory_observer_problems(jobs, registry_text(root)), [])
        for label, mutant in script_mutants.items():
            with self.subTest(script=label):
                self.assertNotEqual(mutant, script)
                self.assertNotEqual(memory_observer_problems(jobs, mutant), [])
        for job_id in ("rust_build", "rust_tests"):
            with self.subTest(restored_observer=job_id):
                mutant_jobs = copy.deepcopy(jobs)
                mutant_jobs[job_id]["steps"].insert(1, dict(restored))
                self.assertNotEqual(memory_observer_problems(mutant_jobs, script), [])


class EnsureSwapBehavior(unittest.TestCase):
    def run_swap(self, *, os_name="Linux", swap_mib=4096, avail_mib=70000,
                 fail_swapon=False, size_gb="16"):
        scratch = tempfile.TemporaryDirectory()
        self.addCleanup(scratch.cleanup)
        tmp = Path(scratch.name)
        bin_dir = tmp / "bin"
        bin_dir.mkdir()
        log = tmp / "calls.log"
        write_tool(bin_dir, "uname", f'echo "{os_name}"\n')
        write_tool(bin_dir, "free", f"""\
            echo "              total        used        free"
            echo "Mem:          15990        2000       13990"
            echo "Swap:         {swap_mib}           0        {swap_mib}"
        """)
        write_tool(bin_dir, "df", FAKE_DF_H + f"""\
            [ "$1" = "-PT" ] && {{ echo "Filesystem Type 1024-blocks Used Available Capacity Mounted on"; echo "/dev/sdb1 ext4 1 1 1 7% /mnt"; exit 0; }}
            echo "Filesystem 1048576-blocks Used Available Capacity Mounted on"
            echo "/dev/sdb1 75000 5000 {avail_mib} 7% /mnt"
        """)
        write_tool(bin_dir, "sudo", f"""\
            [ "$1" = "-n" ] && shift
            echo "$*" >> "{log}"
            exec "$@"
        """)
        write_tool(bin_dir, "fallocate", ': > "$3"\n')
        write_tool(bin_dir, "mkswap", "exit 0\n")
        write_tool(bin_dir, "swapon", f"""\
            [ "$#" -eq 0 ] || [ "$1" = "--show" ] && {{ echo "NAME TYPE SIZE"; exit 0; }}
            {"exit 1" if fail_swapon else "exit 0"}
        """)
        swap_path = tmp / "mnt" / "agentdesk-swapfile"
        swap_path.parent.mkdir()
        (tmp / "ws").mkdir()
        self.target = tmp / "ws" / "target"
        env = {
            **os.environ,
            "PATH": f"{bin_dir}:{os.environ['PATH']}",
            "ENSURE_SWAP_SIZE_GB": size_gb,
            "ENSURE_SWAP_PATH": str(swap_path),
            "CARGO_TARGET_DIR": str(self.target),
        }
        proc = subprocess.run(["bash", str(ENSURE_SWAP)], env=env, text=True,
                              capture_output=True, check=False)
        calls = log.read_text("utf-8").splitlines() if log.exists() else []
        return proc, calls, swap_path

    def test_short_swap_gets_a_swapfile_of_the_requested_size(self) -> None:
        # A runner image without default swap gets 8G more than the request.
        cases = ((4096, 70000, "16", "16G"), (3071, 70000, "24", "24G"), (0, 70000, "24", "32G"), (0, 30000, "24", "24G"))
        for swap_mib, avail_mib, request, size in cases:
            with self.subTest(swap_mib=swap_mib, avail_mib=avail_mib):
                proc, calls, path = self.run_swap(swap_mib=swap_mib, avail_mib=avail_mib, size_gb=request)
                self.assertEqual(proc.returncode, 0, proc.stderr)
                self.assertEqual(calls, [f"fallocate -l {size} {path}", f"chmod 600 {path}", f"mkswap {path}", f"swapon {path}"])
                self.assertIn("Swap:", proc.stdout)
                self.assertEqual("::warning" in proc.stdout, avail_mib < 34816)
                self.assertIn(f"ensure-swap: start_swap_mib={swap_mib} final_swap_mib={swap_mib} swapfile_fs=/dev/sdb1 ext4 /mnt", proc.stdout)

    def test_enough_swap_is_left_alone(self) -> None:
        proc, calls, path = self.run_swap(swap_mib=16384)
        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertEqual(calls, [])
        self.assertFalse(path.exists())
        self.assertIn("Swap:", proc.stdout)

    def test_memory_and_disk_are_recorded_before_the_build(self) -> None:
        for swap_mib in (4096, 16384):
            with self.subTest(swap_mib=swap_mib):
                proc, _, _ = self.run_swap(swap_mib=swap_mib)
                self.assertEqual(proc.returncode, 0, proc.stderr)
                lines = proc.stdout.splitlines()
                self.assertIn(expected_df(self.target), lines)
                self.assertTrue(any(line.startswith("Swap:") for line in lines))

    def test_failed_swapon_warns_removes_its_file_and_keeps_the_job(self) -> None:
        proc, calls, path = self.run_swap(fail_swapon=True)
        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertIn("::warning title=ensure-swap::", proc.stdout)
        self.assertEqual(calls[-1], f"rm -f {path}")
        self.assertFalse(path.exists())

    def test_short_disk_warns_without_allocating(self) -> None:
        proc, calls, path = self.run_swap(avail_mib=10000)
        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertIn("::warning title=ensure-swap::", proc.stdout)
        self.assertEqual(calls, [])

    def test_non_linux_runner_is_skipped(self) -> None:
        proc, calls, _ = self.run_swap(os_name="Darwin", swap_mib=0)
        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertEqual(calls, [])
        self.assertNotIn("::warning", proc.stdout)


if __name__ == "__main__":
    unittest.main()
