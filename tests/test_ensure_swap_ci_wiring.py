"""Contracts for the hosted-runner swap safety net and the memory probe."""

from __future__ import annotations

import copy
import json
import os
import re
import select
import shlex
import signal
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
from scripts.ci.script_check_registry import CHECKS_DIR, RUNNER, check_files, registry_text
from tests.test_fast_check_ci_wiring import eval_expression, eval_step_if


REPO_ROOT = Path(__file__).resolve().parents[1]
ENSURE_SWAP = REPO_ROOT / ".github/actions/ensure-swap/ensure-swap.sh"
MEM_MEASURE = REPO_ROOT / "scripts/ci/mem-measure.sh"
SAMPLER_KILL_GRACE_SECONDS = 5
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
MEM_PROBE = re.compile(r"mem-measure\.sh \S+ --")
# A memory probe line must be bare so `set -e` sees the command's own status.
BARE_PROBE = re.compile(r"^(?:[A-Z_]+=\S+ )*bash scripts/ci/mem-measure\.sh \S+ -- [^|&]*$")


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
    probes = [line for line in lines if MEM_PROBE.search(line) and not line.startswith("#")]
    problems += [f"memory probe hides its status: {line!r}" for line in probes if not BARE_PROBE.match(line)]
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
        self.assertEqual(["prompts/agentdesk-runtime-guide.md", "prompts/tool-output-efficiency.md"], ignored_paths)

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
        probe = 'bash scripts/ci/mem-measure.sh lib-inventory -- "$PYTHON" scripts/check.py'
        restored = {
            "name": REMOVED_OBSERVER_STEPS[0], "shell": "bash",
            "run": "set -o pipefail\nbash scripts/ci/mem-measure.sh observe-high-risk -- python3 "
                   "scripts/check.py --observe-selection "
                   "--workflow .github/workflows/ci-pr.yml --job high-risk-recovery | tee x.log\n",
        }
        script_mutants = {
            "no-errexit": script.replace("set -euo pipefail", "set -uo pipefail", 1),
            "no-pipefail": script.replace("set -euo pipefail", "set -eu", 1),
            "relaxed-later": f"{script}set +e\n",
            "or-true": f"{script}{probe} || true\n",
            "piped-tee": f'{script}{probe} | tee "$RUNNER_TEMP/inventory.log"\n',
            "backgrounded": f"{script}{probe} &\n",
        }
        self.assertEqual(memory_observer_problems(jobs, f"{script}{probe}\n"), [])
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


class MemMeasureBehavior(unittest.TestCase):
    def measure_env(self, *, gnu_time: bool, proc_root: Path | None = None,
                    tools: dict[str, str] | None = None) -> tuple[Path, dict[str, str]]:
        scratch = tempfile.TemporaryDirectory()
        self.addCleanup(scratch.cleanup)
        tmp = Path(scratch.name)
        bin_dir = tmp / "bin"
        bin_dir.mkdir()
        write_tool(bin_dir, "free", 'echo "Swap:  16384  512  15872"\n')
        write_tool(bin_dir, "df", FAKE_DF_H)
        for name, body in (tools or {}).items():
            write_tool(bin_dir, name, body)
        self.target = tmp / "target"
        runner_temp = tmp / "runner-temp"
        runner_temp.mkdir()
        fake_time = bin_dir / "gnu-time"
        # Mirrors GNU time: -v -o FILE [--] CMD, exit status of CMD.
        write_tool(bin_dir, "gnu-time", """\
            [ "$1" = "-v" ] && [ "$2" = "-o" ] || exit 64
            out="$3"; shift 3; [ "$1" = "--" ] && shift
            "$@"; rc=$?
            echo "	Maximum resident set size (kbytes): 4242" > "$out"
            exit "$rc"
        """)
        env = {
            **os.environ,
            "PATH": f"{bin_dir}:{os.environ['PATH']}",
            "MEM_MEASURE_TIME_BIN": str(fake_time) if gnu_time else str(tmp / "missing"),
            "RUNNER_TEMP": str(runner_temp),
            "CARGO_TARGET_DIR": str(self.target),
        }
        if proc_root is not None:
            env["MEM_MEASURE_PROC_ROOT"] = str(proc_root)
        return runner_temp, env

    def run_measure(self, command: str, *, gnu_time: bool, proc_root: Path | None = None,
                    tools: dict[str, str] | None = None, pass_fds: tuple[int, ...] = ()):
        self.runner_temp, env = self.measure_env(gnu_time=gnu_time, proc_root=proc_root, tools=tools)
        # Observe completion, with a generous watchdog and cleanup of this fixture's group.
        with subprocess.Popen(
            ["bash", str(MEM_MEASURE), "probe", "--", "bash", "-c", command],
            env=env, stdout=subprocess.PIPE, stderr=subprocess.PIPE, start_new_session=True, pass_fds=pass_fds,
        ) as wrapper:
            try:
                stdout, stderr = wrapper.communicate(timeout=120)
            except subprocess.TimeoutExpired:
                os.killpg(wrapper.pid, signal.SIGKILL)
                stdout, stderr = wrapper.communicate()
                self.fail(f"memory wrapper did not complete: pid={wrapper.pid} stdout={stdout!r} stderr={stderr!r}")
            return subprocess.CompletedProcess(wrapper.args, wrapper.returncode, stdout, stderr)

    def fake_proc(self, rows: tuple[tuple[int, str, int], ...]) -> Path:
        scratch = tempfile.TemporaryDirectory()
        self.addCleanup(scratch.cleanup)
        proc = Path(scratch.name) / "proc"
        for pid, name, hwm in rows:
            (proc / str(pid)).mkdir(parents=True)
            (proc / str(pid) / "status").write_text(
                f"Name:\t{name}\nPid:\t{pid}\nVmHWM:\t{hwm} kB\n", "utf-8")
        return proc

    def test_stdout_and_status_are_the_commands_own(self) -> None:
        for gnu_time in (True, False):
            for status in (0, 3):
                with self.subTest(gnu_time=gnu_time, status=status):
                    proc = self.run_measure(
                        f"printf 'evidence line\\n'; exit {status}", gnu_time=gnu_time
                    )
                    self.assertEqual(proc.stdout, b"evidence line\n")
                    self.assertEqual(proc.returncode, status)
                    self.assertIn(f"mem-measure probe: rc={status}".encode(), proc.stderr)
                    self.assertIn(b"Swap:", proc.stderr)

    def test_memory_and_disk_are_recorded_after_the_build_even_when_it_fails(self) -> None:
        for status in (0, 3):
            with self.subTest(status=status):
                proc = self.run_measure(f"exit {status}", gnu_time=True)
                self.assertEqual(proc.returncode, status)
                lines = proc.stderr.decode().splitlines()
                summary = lines.index(next(l for l in lines if l.startswith("mem-measure probe:")))
                self.assertIn(expected_df(self.target), lines[summary + 1:])

    def test_peak_rss_is_reported_from_gnu_time(self) -> None:
        proc = self.run_measure("exit 0", gnu_time=True)
        self.assertIn(b"max_rss_kib=4242", proc.stderr)
        fallback = self.run_measure("exit 0", gnu_time=False)
        self.assertIn(b"max_rss_kib=unavailable", fallback.stderr)

    def test_peak_processes_are_named_largest_first_with_the_rustc_crate(self) -> None:
        proc = self.fake_proc(((101, "rustc", 2097152), (102, "rust-lld", 3000),
                               (103, "cargo", 500), (104, "rustc", 40)))
        (proc / "101" / "cmdline").write_bytes(b"rustc\0--crate-name\0agentdesk\0--test\0")
        # A dangling status link reads like a process that exits between the glob and the read.
        (proc / "105").mkdir()
        (proc / "105" / "status").symlink_to(proc / "105" / "exited")
        globbed = subprocess.run(
            ["bash", "-c", 'cat "$1"/[0-9]*/status >/dev/null 2>&1', "_", str(proc)], check=False)
        self.assertNotEqual(globbed.returncode, 0, "the fixture must make one status read fail")
        sampled = self.run_measure("exit 0", gnu_time=True, proc_root=proc)
        self.assertIn(b"peak_sampler=ok peak_procs=rustc/agentdesk+test=2097152,"
                      b"rust-lld=3000,cargo=500\n", sampled.stderr)
        missing = self.run_measure("exit 0", gnu_time=True, proc_root=proc / "missing")
        self.assertIn(b"peak_sampler=off peak_procs=unavailable\n", missing.stderr)

    def test_names_keep_spaces_and_a_later_crate_read_replaces_an_unknown_rustc(self) -> None:
        proc = self.fake_proc(((101, "rustc", 2097152), (102, "worker with spc", 3000)))
        cmdline = shlex.quote(str(proc / "101" / "cmdline"))
        ready = proc.parent / "sample-recorded"
        os.mkfifo(ready)
        ready_path = shlex.quote(str(ready))
        announced = shlex.quote(str(proc.parent / "announced"))
        # Supplies the cmdline only after a sample has recorded the rustc as unresolved.
        move = (
            '/bin/mv "$@" || exit $?\n'
            'case "$2" in */mem-measure-peaks.*) '
            f'if [ ! -e {announced} ] && grep -qF "rustc/?" "$2"; then '
            f': > {announced}; printf "seen\\n" > {ready_path}; fi ;; esac\n'
        )
        command = (
            f"read -r line < {ready_path} && printf '%s\\n' \"$line\" && "
            f"printf 'rustc\\0--crate-name\\0agentdesk\\0--test\\0' > {cmdline}"
        )
        result = self.run_measure(command, gnu_time=True, proc_root=proc, tools={"mv": move})
        self.assertEqual(result.stdout, b"seen\n")
        self.assertIn(b"peak_procs=rustc/agentdesk+test=2097152,worker with spc=3000\n",
                      result.stderr)

    def test_a_stop_file_that_cannot_be_created_does_not_hold_the_command_status(self) -> None:
        proc = self.fake_proc(((101, "cargo", 500),))
        # touch failing as on ENOSPC must not keep the wrapper from returning.
        result = self.run_measure("printf 'command-done\\n'; exit 3", gnu_time=True,
                                  proc_root=proc, tools={"touch": "exit 1\n"})
        self.assertEqual(result.stdout, b"command-done\n")
        self.assertEqual(result.returncode, 3)
        self.assertIn(b"mem-measure probe: rc=3 ", result.stderr)

    def test_losing_the_temp_dir_mid_run_still_returns_the_command_status(self) -> None:
        proc = self.fake_proc(((101, "cargo", 500),))
        # Renaming works as root too, unlike dropping write permission.
        result = self.run_measure('mv "$RUNNER_TEMP" "$RUNNER_TEMP.gone"; exit 3',
                                  gnu_time=True, proc_root=proc)
        self.assertEqual(result.returncode, 3)
        self.assertIn(b"mem-measure probe: rc=3 ", result.stderr)
        self.assertIn(b" peak_sampler=incomplete ", result.stderr)

    def test_a_sampler_that_will_not_stop_is_killed_with_its_children_in_bounded_time(self) -> None:
        proc = self.fake_proc(((101, "cargo", 500),))
        ready = proc.parent / "stuck-ready"
        os.mkfifo(ready)
        ready_path = shlex.quote(str(ready))
        delays = proc.parent / "stop-delays"
        sleep = (
            f'case "$1" in 0.1) printf "%s\\n" "$1" >> {shlex.quote(str(delays))} ;; esac\n'
            'exec /bin/sleep "$@"\n'
        )
        reader, writer = os.pipe()
        try:
            # The blocked child holds the inherited writer until it exits.
            child = (
                f"import os, threading; os.fstat({writer}); "
                f"open({str(ready)!r}, 'w').close(); threading.Event().wait(600)"
            )
            stuck_cat = (
                f'case "$*" in */status*) exec python3 -c {shlex.quote(child)} ;; esac\n'
                'exec /bin/cat "$@"\n'
            )
            try:
                result = self.run_measure(
                    f'read -r _ < {ready_path}; exit 0', gnu_time=True, proc_root=proc,
                    tools={"cat": stuck_cat, "sleep": sleep}, pass_fds=(writer,),
                )
            finally:
                os.close(writer)
            self.assertEqual(result.returncode, 0)
            self.assertIn(b" peak_sampler=killed ", result.stderr)
            # Count requested shutdown delays; scheduler stalls belong to the watchdog.
            self.assertLessEqual(sum(float(delay) for delay in delays.read_text().split()), SAMPLER_KILL_GRACE_SECONDS)
            self.assertTrue(select.select([reader], [], [], 30)[0], "sampler child outlived the wrapper")
            self.assertEqual(os.read(reader, 1), b"")
        finally:
            os.close(reader)

    def test_a_signal_to_the_wrapper_is_passed_on_after_the_command_and_cleanup(self) -> None:
        proc = self.fake_proc(((101, "cargo", 500),))
        runner_temp, env = self.measure_env(gnu_time=True, proc_root=proc)
        command = "printf 'ready\\n'; read -r release; printf 'done\\n'"
        with subprocess.Popen(
            ["bash", str(MEM_MEASURE), "probe", "--", "bash", "-c", command],
            env=env, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE, start_new_session=True,
        ) as wrapper:
            try:
                self.assertTrue(select.select([wrapper.stdout], [], [], 30)[0], "wrapped command did not start")
                self.assertEqual(wrapper.stdout.readline(), b"ready\n")
                wrapper.send_signal(signal.SIGTERM)
                stdout, stderr = wrapper.communicate(input=b"release\n", timeout=30)
                self.assertEqual(wrapper.returncode, -signal.SIGTERM)
            finally:
                if wrapper.poll() is None:
                    os.killpg(wrapper.pid, signal.SIGKILL)
        self.assertEqual(stdout, b"done\n")
        self.assertIn(b"mem-measure probe: rc=0 ", stderr)
        self.assertEqual(sorted(os.listdir(runner_temp)), [])

if __name__ == "__main__":
    unittest.main()
