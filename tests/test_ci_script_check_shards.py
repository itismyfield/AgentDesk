"""Behavioral contracts for the sharded PR and main Script checks runners.

Every check in ``scripts/ci-script-checks.sh`` must belong to a shard that a PR
job and a main-push job each run once, and the ``Script checks`` required
context must fail unless every shard job succeeds.
"""

from __future__ import annotations

import contextlib
import io
import json
import os
import re
import shlex
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

import yaml

from scripts.ci.script_check_registry import registry_text, runner_prelude


REPO_ROOT = Path(__file__).resolve().parents[1]
SCRIPT = REPO_ROOT / "scripts/ci-script-checks.sh"
PR_WORKFLOW = REPO_ROOT / ".github/workflows/ci-pr.yml"
MAIN_WORKFLOW = REPO_ROOT / ".github/workflows/ci-main.yml"
JUDGE_JOB = "required_contexts"
SHARD_JOBS = {"scripts": "cargo", "scripts_guards": "guards",
              "scripts_census": "census", "scripts_contracts": "contracts",
              "scripts_contracts2": "contracts2", "scripts_contracts3": "contracts3",
              "scripts_e2e": "e2e"}
CENSUS_CHECKS = {
    "Dependency crate test-only cfg ratchet",
    "Destructive call-site per-file ratchet (#5071 T3-A4)",
    "Durable frontier writer per-file call-site allowlist (#5071)",
    "TUI O writer census: Legacy send sites and cutover gates",
    "Dormant boot retirement census",
}


def clean_env(**extra: str) -> dict[str, str]:
    # This suite itself runs inside a sharded job; never inherit that selection.
    env = {k: v for k, v in os.environ.items() if not k.startswith("SCRIPT_CHECK_")}
    env.update(extra)
    return env


def scalar(value: object) -> str:
    # Actions renders YAML booleans as lowercase strings.
    return str(value).lower() if isinstance(value, bool) else str(value)


def load_jobs(workflow: Path = PR_WORKFLOW) -> dict:
    return yaml.safe_load(workflow.read_text(encoding="utf-8"))["jobs"]


def workflow_shards(jobs: dict) -> dict[str, str]:
    """Map each job that runs the aggregate script to its SCRIPT_CHECK_SHARD."""
    shards: dict[str, str] = {}
    for job_id, job in jobs.items():
        for step in job.get("steps", []):
            if "scripts/ci-script-checks.sh" in str(step.get("run", "")):
                env = {**job.get("env", {}), **step.get("env", {})}
                shards[job_id] = str(env.get("SCRIPT_CHECK_SHARD", ""))
    return shards


def list_checks(script: Path, shard: str = "") -> subprocess.CompletedProcess[str]:
    env = clean_env(SCRIPT_CHECK_LIST="1")
    return subprocess.run(
        ["bash", str(script), *(["--shard", shard] if shard else [])], cwd=REPO_ROOT, env=env,
        capture_output=True, text=True, timeout=60,
    )


def listed(result: subprocess.CompletedProcess[str]) -> list[tuple[str, str]]:
    return [tuple(line.split("\t", 1)) for line in result.stdout.splitlines()]


class ScriptCheckShardOwnership(unittest.TestCase):
    def test_relay_ratchets_run_once_per_pr_in_guards(self) -> None:
        # Every mention counts, and only a real Python argv (not `: ...`) in the owning block passes.
        hotfile, inflight = "Hotfile LOC ratchet guard (#3565)", "Inflight blind-save ratchet guard (#4259)"
        blocks = {"check_hotfile_ratchet.py": hotfile, "test_ratchet_admission": hotfile,
                  "check_inflight_blind_save_ratchet.py": inflight, "test_inflight_blind_save_ratchet": inflight}
        pattern = re.compile(r"\b(" + "|".join(map(re.escape, blocks)) + r")\b")

        def runs(args: list[str], name: str) -> bool:
            if args[:1] not in (["$PYTHON"], ["python3"], ["python"]) or {"|", "||", "&", "&&"} & set(args):
                return False
            if name.endswith(".py"):
                return args[1:2] != [] and (args[1] == name or args[1].endswith("/" + name))
            modules = [arg for prev, arg in zip(args[2:], args[3:]) if prev != "-k"]
            return args[1:3] == ["-m", "unittest"] and any(mod == name or mod.endswith("." + name) for mod in modules)

        owner, calls = None, []
        for line in registry_text(REPO_ROOT).splitlines():
            owner = (m := re.match(r'\s*if run_check (\S+) "(.*)"; then', line)) and m.groups() or owner
            names = pattern.findall(re.sub(r"(^|\s)#.*", "", line))
            args, target = [], False
            # Drop redirections; a bare operator such as `>` also consumes its target token.
            for tok in shlex.split(line, comments=True) if names else []:
                op = re.fullmatch(r"(?:\d*|&)[<>]{1,2}(&\d+|&-)?(\S*)", tok)
                if not (op or target):
                    args.append(tok)
                target = bool(op) and not any(op.groups())
            calls += [(name, owner, runs(args, name)) for name in names]
        for job_id, job in load_jobs().items():
            calls += [(name, ("workflow", job_id), False) for step in job.get("steps", [])
                      for name in pattern.findall(str(step.get("run", "")))]
        self.assertEqual(sorted(calls), sorted((name, ("guards", title), True) for name, title in blocks.items()))

    def test_every_check_is_owned_by_a_shard_that_a_pr_job_runs(self) -> None:
        self.assert_shards_cover_every_check_once(PR_WORKFLOW)

    def test_every_check_is_owned_by_a_shard_that_a_main_job_runs(self) -> None:
        self.assert_shards_cover_every_check_once(MAIN_WORKFLOW)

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
                    self.assertEqual(sites, [owner])

    def assert_shards_cover_every_check_once(self, workflow: Path) -> None:
        shards = workflow_shards(load_jobs(workflow))
        self.assertEqual(shards, SHARD_JOBS)
        self.assertNotIn("", shards.values(), shards)
        self.assertEqual(len(set(shards.values())), len(shards), shards)

        everything = list_checks(SCRIPT)
        self.assertEqual(everything.returncode, 0, everything.stderr)
        full = listed(everything)
        self.assertTrue(full)
        titles = [title for _, title in full]
        self.assertEqual(len(titles), len(set(titles)), "duplicate check titles")
        # A shard with checks but no job here would silently drop its checks.
        self.assertEqual({shard for shard, _ in full}, set(shards.values()))

        union: list[tuple[str, str]] = []
        for job_id, shard in sorted(shards.items()):
            with self.subTest(job=job_id, shard=shard):
                result = list_checks(SCRIPT, shard)
                self.assertEqual(result.returncode, 0, result.stderr)
                selected = listed(result)
                self.assertTrue(selected)
                self.assertEqual({owner for owner, _ in selected}, {shard})
                union.extend(selected)
        self.assertEqual(sorted(union), sorted(full))

    def test_cli_and_environment_select_the_same_shard(self) -> None:
        for shard in SHARD_JOBS.values():
            with self.subTest(shard=shard):
                result = subprocess.run(
                    ["bash", str(SCRIPT)], cwd=REPO_ROOT,
                    env=clean_env(SCRIPT_CHECK_LIST="1", SCRIPT_CHECK_SHARD=shard),
                    capture_output=True, text=True, timeout=60,
                )
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(result.stdout, list_checks(SCRIPT, shard).stdout)
        for args in (["--shard"], ["--shard", ""], ["--shard", "nowhere"],
                     ["--shard", "census", "extra"], ["--unknown", "census"]):
            with self.subTest(args=args):
                result = subprocess.run(
                    ["bash", str(SCRIPT), *args], cwd=REPO_ROOT,
                    env=clean_env(SCRIPT_CHECK_LIST="1"), capture_output=True, text=True, timeout=60,
                )
                self.assertNotEqual(result.returncode, 0)
                self.assertNotIn("\t", result.stdout)

    def test_heavy_censuses_run_only_in_census(self) -> None:
        census = list_checks(SCRIPT, "census")
        guards = list_checks(SCRIPT, "guards")
        self.assertEqual(census.returncode, 0, census.stderr)
        self.assertEqual(guards.returncode, 0, guards.stderr)
        self.assertEqual({owner for owner, _ in listed(census)}, {"census"})
        self.assertEqual({title for _, title in listed(census)}, CENSUS_CHECKS)
        self.assertTrue(CENSUS_CHECKS.isdisjoint(title for _, title in listed(guards)))

    def test_main_census_job_skips_shell_tool_setup(self) -> None:
        # #8464: census checks use only Python and Git; shellcheck runs in guards.
        jobs = load_jobs(MAIN_WORKFLOW)

        def shell_installs(job_id: str) -> list[str]:
            return [str(step.get("run", "")) for step in jobs[job_id].get("steps", [])
                    if re.search(r"apt-get install\b.*\b(shellcheck|zsh)\b", str(step.get("run", "")))]

        self.assertEqual(shell_installs("scripts_census"), [])
        self.assertTrue(any("shellcheck" in run for run in shell_installs("scripts_guards")))
        self.assertEqual(workflow_shards(jobs)["scripts_census"], "census")
        census = list_checks(SCRIPT, "census")
        self.assertEqual(census.returncode, 0, census.stderr)
        self.assertEqual({title for _, title in listed(census)}, CENSUS_CHECKS)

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
                        result = list_checks(script, shard)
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
        # The fixture fails on purpose; keep it out of the enclosing CI step summary.
        env.pop("GITHUB_STEP_SUMMARY", None)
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


GIANT_DEADLINE_CHECK = "Giant deadline warning reporter contract"
GIANT_DEADLINE_ACS = [f"c1_{number:02d}" for number in range(1, 14)]


def check_block(shard: str, title: str) -> str:
    lines = registry_text(REPO_ROOT).splitlines()
    start = lines.index(f'if run_check {shard} "{title}"; then') + 1
    return "\n".join(lines[start:lines.index("fi", start)])


class GiantDeadlineReporterRegistration(unittest.TestCase):
    """The reporter suite must stay registered and actually execute every acceptance test."""

    def test_reporter_suite_is_a_contracts_check(self) -> None:
        self.assertIn(("contracts", GIANT_DEADLINE_CHECK), listed(list_checks(SCRIPT)))

    def test_registered_block_runs_every_acceptance_test_unskipped(self) -> None:
        done = subprocess.run(
            ["bash", "--noprofile", "--norc", "-euo", "pipefail", "-c", check_block("contracts", GIANT_DEADLINE_CHECK)],
            cwd=REPO_ROOT, env=clean_env(PYTHON=sys.executable), capture_output=True, text=True, timeout=300,
        )
        output = done.stdout + done.stderr
        self.assertEqual(done.returncode, 0, output[-4000:])
        ran = re.search(r"^Ran (\d+) tests?", output, re.MULTILINE)
        self.assertTrue(ran and int(ran.group(1)) > 0, output[-4000:])
        results = re.findall(r"^(test_\w+) \([^)]*\) \.\.\. (\w+)", output, re.MULTILINE)
        for ac in GIANT_DEADLINE_ACS:
            with self.subTest(ac=ac):
                outcomes = [outcome for name, outcome in results if name.startswith(f"test_{ac}_")]
                self.assertTrue(outcomes, f"no {ac} test ran")
                self.assertEqual(set(outcomes), {"ok"})


RETIRED_WATCHDOG_SUITE = "tests/test_deploy_retired_relay_watchdog_6597.sh"
SHELL_SUITES_CHECK = "Shell test suites (tests/*.sh)"


def contracts_blocks() -> dict[str, str]:
    """Every contracts-family block body, keyed by title; nested `fi` lines stay in the body."""
    blocks, title, body = {}, None, []
    for line in registry_text(REPO_ROOT).splitlines() + ["if run_check end"]:
        if line.startswith("if run_check "):
            if title is not None:
                while body and body[-1].strip() in ("", "fi"):
                    if body.pop().strip() == "fi":
                        break
                blocks[title] = "\n".join(body)
            match = re.fullmatch(r'if run_check contracts\d* "(.+)"; then', line)
            title, body = (match.group(1) if match else None), []
        elif title is not None:
            body.append(line)
    return blocks


class RetiredRelayWatchdogRunsOnce(unittest.TestCase):
    """#8464: the contracts shards must execute the retired watchdog suite exactly once."""

    def test_contracts_blocks_execute_retired_watchdog_suite_once(self) -> None:
        blocks = contracts_blocks()
        chosen = [body for title, body in blocks.items()
                  if title == SHELL_SUITES_CHECK or RETIRED_WATCHDOG_SUITE in body]
        with tempfile.TemporaryDirectory() as tmp:
            log = Path(tmp) / "bash.log"
            stub = f'bash() {{ printf "%s\\n" "$1" >> "{log}"; }}\n'
            for body in chosen:
                done = subprocess.run(
                    ["bash", "--noprofile", "--norc", "-euo", "pipefail", "-c", stub + body],
                    cwd=REPO_ROOT, env=clean_env(PYTHON="true"), capture_output=True, text=True, timeout=60,
                )
                self.assertEqual(done.returncode, 0, done.stdout + done.stderr)
            runs = log.read_text(encoding="utf-8").splitlines() if log.exists() else []
        self.assertEqual(runs.count(RETIRED_WATCHDOG_SUITE), 1, runs)
        self.assertIn(RETIRED_WATCHDOG_SUITE, blocks[SHELL_SUITES_CHECK].split("required_shell_suites=(", 1)[1].split(")", 1)[0])


class ScratchGuardTrackedLookup(unittest.TestCase):
    """#8895: the nested scratch lookup asks Git only for the forbidden basenames."""

    def test_nested_scratch_lookup_reports_violation_without_listing_ordinary_paths(self) -> None:
        block = contracts_blocks()["Scratch file guard"]
        with tempfile.TemporaryDirectory() as tmp:
            repo, log = Path(tmp) / "repo", Path(tmp) / "git.out"
            (repo / "dir with space").mkdir(parents=True)
            (repo / "ordinary.txt").write_text("keep\n", encoding="utf-8")
            (repo / "dir with space/pr-body.md").write_text("body\n", encoding="utf-8")
            subprocess.run(["git", "init", "-q", str(repo)], check=True)
            subprocess.run(["git", "-C", str(repo), "add", "-A"], check=True)
            stub = f'git() {{ command git "$@" | tee -a "{log}"; }}\n'
            done = subprocess.run(
                ["bash", "--noprofile", "--norc", "-euo", "pipefail", "-c", stub + block],
                cwd=repo, env=clean_env(), capture_output=True, text=True, timeout=60,
            )
            listed_paths = log.read_bytes().split(b"\0") if log.exists() else []
        self.assertEqual(done.returncode, 1, done.stdout + done.stderr)
        self.assertEqual(done.stdout, "ERROR: Scratch file detected below repository root: dir with space/pr-body.md\n")
        self.assertNotIn(b"ordinary.txt", listed_paths)


PORTABLE_PATH_CHECK = "Portable deployable path lint"
LIVE_TREE_PROBE = """\
import os, sys
from pathlib import Path
script, args = Path(sys.argv[0]), sys.argv[1:]
if script.name == "check-portable-paths.py":
    root = args[args.index("--root") + 1] if "--root" in args else "."
    if Path(root).resolve() == Path(os.environ["LIVE_TREE_ROOT"]) and args in ([], ["--root", root]):
        with open(os.environ["LIVE_TREE_LOG"], "a", encoding="utf-8") as log:
            log.write("scan\\n")
        if os.environ.get("LIVE_TREE_FAIL"):
            print("injected-stdout")
            print("injected-stderr", file=sys.stderr, flush=True)
            sys.stdout.flush()
            os._exit(1)
"""


class PortablePathLiveTreeScannedOnce(unittest.TestCase):
    """#8895: the portable path block scans the live tree once and keeps CLI output on failure."""

    def test_block_scans_live_tree_once_and_reports_cli_output_on_failure(self) -> None:
        body = contracts_blocks()[PORTABLE_PATH_CHECK]
        with tempfile.TemporaryDirectory() as tmp:
            (Path(tmp) / "sitecustomize.py").write_text(LIVE_TREE_PROBE, encoding="utf-8")
            for fail in ("", "1"):
                log = Path(tmp) / f"scans{fail}.log"
                done = subprocess.run(
                    ["bash", "--noprofile", "--norc", "-euo", "pipefail", "-c", body],
                    cwd=REPO_ROOT, capture_output=True, text=True, timeout=300,
                    env=clean_env(PYTHON=sys.executable, PYTHONPATH=tmp, LIVE_TREE_ROOT=str(REPO_ROOT.resolve()),
                                  LIVE_TREE_LOG=str(log), LIVE_TREE_FAIL=fail),
                )
                output = done.stdout + done.stderr
                with self.subTest(fail=bool(fail)):
                    self.assertEqual(done.returncode != 0, bool(fail), output[-4000:])
                    self.assertEqual(log.read_text(encoding="utf-8").splitlines(), ["scan"], output[-4000:])
                    if fail:
                        self.assertIn("test_default_deployable_surfaces_have_no_specific_user_home_literals", output)
                        self.assertIn("injected-stdout", output)
                        self.assertIn("injected-stderr", output)


class ScriptChecksJudgeAggregation(unittest.TestCase):
    """Replay the workflow's judge step for Script checks against upstream shard results."""

    def run_judge(self, job: dict, results: dict[str, str | None]) -> str:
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
            cwd=REPO_ROOT, env={**clean_env(), **env, "NEEDS_JSON": json.dumps(needs), "PINS_OUTCOME": "success"},
            capture_output=True, text=True, timeout=60,
        )
        passed = "Script checks: PASS" in done.stdout.splitlines()
        self.assertTrue(passed or done.returncode != 0, done.stdout)
        return "success" if passed else "failure"

    def test_required_context_passes_only_when_every_shard_succeeds(self) -> None:
        jobs = load_jobs()
        job = jobs[JUDGE_JOB]
        sys.path.insert(0, str(REPO_ROOT / "scripts/ci"))
        import nextest_required
        sys.path.pop(0)
        self.assertIn("Script checks", nextest_required.CONTEXTS)
        self.assertEqual(job["name"], nextest_required.GATE)
        self.assertEqual(workflow_shards(jobs), SHARD_JOBS)
        shard_jobs = sorted(SHARD_JOBS)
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
        e2e, guards = list_checks(SCRIPT, "e2e"), list_checks(SCRIPT, "guards")
        for result in (full, e2e, guards):
            self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(listed(e2e), [("e2e", title)])
        self.assertEqual([check for check in listed(full) if check[1] == title], [("e2e", title)])
        self.assertNotIn(title, [t for _, t in listed(guards)])
        self.assertEqual(workflow_shards(load_jobs(MAIN_WORKFLOW)).get("scripts_e2e"), "e2e")
        jobs = load_jobs()
        self.assertEqual(workflow_shards(jobs).get("scripts_e2e"), "e2e")
        judge = jobs[JUDGE_JOB]
        self.assertIn("scripts_e2e", judge["needs"])
        baseline = {name: "success" for name in judge["needs"]}
        self.assertEqual(self.run_judge(judge, {**baseline, "scripts_e2e": "failure"}), "failure")


class CrossOsConsumerWalkOnce(unittest.TestCase):
    TREE = {
        "src/lib.rs": "pub mod services;\n#[cfg(unix)]\nmod unix_only;\npub mod util;\n",
        "src/util.rs": "#[cfg(windows)]\npub fn shim() {}\n",
        "src/unix_only.rs": "pub fn pty() {}\n",
        "src/orphan.rs": "pub fn lost() {}\n",
        "src/services/mod.rs": "pub mod discord;\n",
        "src/services/discord/mod.rs": "pub mod relay;\npub mod plain;\n",
        "src/services/discord/relay.rs": "pub fn go() { crate::unix_only::pty(); }\n",
        "src/services/discord/plain.rs": "pub fn idle() {}\n",
        "src/services/discord/stray.rs": "#[cfg(unix)]\npub fn stray() {}\n",
    }

    def cli(self, root: Path, output_format: str, scope: str) -> list[str]:
        done = subprocess.run(
            [sys.executable, str(REPO_ROOT / "scripts/cross_os_consumer_paths.py"), "--root", str(root),
             "--format", output_format, "--scope", scope],
            capture_output=True, text=True, timeout=60,
        )
        self.assertEqual(done.returncode, 0, done.stderr)
        return done.stdout.split()

    def test_combined_format_walks_module_tree_once(self) -> None:
        with tempfile.TemporaryDirectory(prefix="cross-os-walk-") as tmp:
            root = Path(tmp)
            for rel, text in self.TREE.items():
                (root / rel).parent.mkdir(parents=True, exist_ok=True)
                (root / rel).write_text(text, encoding="utf-8")
            relay = "src/services/discord"
            expected = {
                "src_paths": self.cli(root, "paths", "src"),
                "relay_paths": self.cli(root, "paths", relay),
                "relay_globs": self.cli(root, "globs", relay),
                "src_unreachable": self.cli(root, "unreachable", "src"),
            }
            self.assertEqual(expected["src_paths"], ["src/lib.rs", "src/services/discord/relay.rs", "src/util.rs"])
            self.assertEqual(expected["src_unreachable"], ["src/orphan.rs", "src/services/discord/stray.rs"])
            sys.path.insert(0, str(REPO_ROOT / "scripts"))
            try:
                import cross_os_consumer_paths as walk
            finally:
                sys.path.pop(0)
            out = io.StringIO()
            argv = ["cross_os_consumer_paths.py", "--root", str(root), "--format", "combined", "--scope", relay]
            with mock.patch.object(walk, "scan", wraps=walk.scan) as scan, \
                    mock.patch.object(sys, "argv", argv), contextlib.redirect_stdout(out):
                self.assertEqual(walk.main(), 0)
        self.assertEqual(scan.call_count, 1)
        self.assertEqual(json.loads(out.getvalue()), expected)


class DirectDiscordReactionCandidates(unittest.TestCase):
    def test_only_marker_files_are_stripped_and_split_calls_still_report(self) -> None:
        sys.path.insert(0, str(REPO_ROOT / "scripts"))
        import audit_maintainability.common as common
        from audit_maintainability.checks import direct_discord_reactions as check

        sender = "fn send() {\n    let _ = 1;\n    ch.add_reac/* split */tion(&http);\n}\n"
        with tempfile.TemporaryDirectory(prefix="direct-reaction-") as tmp:
            root = Path(tmp)
            (root / "src").mkdir()
            (root / "src/idle.rs").write_text("fn idle() {\n    // quiet\n}\n", encoding="utf-8")
            (root / "src/sender.rs").write_text(sender, encoding="utf-8")
            with mock.patch.object(common, "REPO_ROOT", root), \
                    mock.patch.object(common, "SRC_ROOT", root / "src"), \
                    mock.patch.object(check, "strip_rust_comments",
                                      wraps=common.strip_rust_comments) as strip:
                findings = list(check.CHECK.runner(set()))
        stripped = common.strip_rust_comments(sender)
        offset = stripped.index("add_reaction(")
        key = common.stable_finding_key(
            "direct_discord_reactions", "src/sender.rs",
            check._snippet_context(stripped, offset, "add_reaction("))
        self.assertEqual(strip.call_count, 1)
        self.assertEqual([(f.file, f.line, f.extra["allowlist_key"]) for f in findings],
                         [("src/sender.rs", 3, key)])


if __name__ == "__main__":
    unittest.main()
