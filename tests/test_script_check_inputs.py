"""Exercise the PR skip selector through its real CLI and fixture metadata."""

from __future__ import annotations

import json
import os
import re
import shutil
import shlex
import subprocess
import sys
import tempfile
import unittest
from io import StringIO
from pathlib import Path
from unittest.mock import patch

import yaml

from scripts.ci import script_check_inputs as selector
from scripts.ci.check_action_pins import action_pin
from scripts.ci.nextest_required import SCRIPT_JOBS
from scripts.ci.script_check_registry import check_files, registry_text, runner_prelude


ROOT = Path(__file__).resolve().parents[1]
BASH = shutil.which("bash") or "/bin/bash"
HELPER = ROOT / "scripts/ci/script_check_inputs.py"
TIMING = "scripts/ci/script_check_timing.sh"
QUALITY = "Python source quality"
SRC_SCAN_CHECKS = {
    "hrot transition sender surface",
    "Destructive call-site per-file ratchet (#5071 T3-A4)",
    "Durable frontier writer per-file call-site allowlist (#5071)",
    "Input thread mapping census",
    "Dependency crate test-only cfg ratchet",
    "Production-only Rust cfg ratchet (#9106)",
    "TUI O activation and retired panel boot wiring",
    "Config snapshot disk-reader zero guard",
    "Dormant boot retirement census",
    "Intake-outbox done writer per-file call-site allowlist (#5071 T2)",
    "Rust test source wiring and PG classification",
    "Process-global Mutex<()> poison-recovery gate (#5185)",
}
MUTEX_TITLE = "Process-global Mutex<()> poison-recovery gate (#5185)"


class ScriptCheckInputSelection(unittest.TestCase):
    def env(self, **extra: str) -> dict[str, str]:
        env = {key: value for key, value in os.environ.items()
               if not key.startswith("SCRIPT_CHECK_")
               and key not in {"GITHUB_EVENT_NAME", "GFP_EVENT_NAME"}}
        env.update(GITHUB_EVENT_NAME="pull_request", SCRIPT_CHECK_CHANGES_RESULT="success",
                   SCRIPT_CHECK_CHANGED_FILES=json.dumps(["src/unrelated.txt"]))
        env.update(extra)
        return env

    def cli(self, **extra: str) -> dict[str, tuple[str, ...]]:
        done = subprocess.run([sys.executable, str(HELPER)], cwd=ROOT,
                              env=self.env(**extra), capture_output=True, text=True, timeout=30)
        self.assertEqual(done.returncode, 0, done.stdout + done.stderr)
        self.assertEqual(done.stderr, "")
        return {title: tuple(inputs.split())
                for title, inputs in (line.split("\t", 1) for line in done.stdout.splitlines())}

    def test_unrelated_pr_reports_every_self_test_with_its_inputs(self) -> None:
        skipped = self.cli(SCRIPT_CHECK_CHANGED_FILES=json.dumps(["docs/unrelated.md"]))
        self.assertTrue(skipped)
        registered = selector.SELF_TEST_INPUTS | selector.SOURCE_SCAN_INPUTS
        self.assertEqual(set(skipped), set(registered))
        for title, inputs in registered.items():
            self.assertEqual(skipped[title], selector.COMMON_INPUTS + inputs)

    def test_skip_tsv_matches_each_shared_glob_once_per_path(self) -> None:
        paths = ["README.md", "src/unrelated.rs", "README.md"]
        env = self.env(SCRIPT_CHECK_CHANGED_FILES=json.dumps(paths))
        selected = {"User feature map static check", "User feature map generation contract"}
        expected = "".join(
            f"{title}\t{' '.join(selector.COMMON_INPUTS + inputs)}\n"
            for title, inputs in (selector.SELF_TEST_INPUTS | {QUALITY: selector.SOURCE_SCAN_INPUTS[QUALITY]}).items()
            if title not in selected
        )
        with (
            patch.dict(os.environ, env),
            patch.object(sys, "argv", [str(HELPER)]),
            patch.object(sys, "stdout", new_callable=StringIO) as output,
            patch.object(selector, "fnmatchcase", wraps=selector.fnmatchcase) as match,
        ):
            selector.main()
        self.assertEqual(output.getvalue(), expected)
        pairs = [call.args for call in match.call_args_list]
        self.assertIn(("src/unrelated.rs", "*.rs"), pairs)
        self.assertIn(("src/unrelated.rs", "src/**"), pairs)
        self.assertEqual(len(pairs), len(set(pairs)))

    def test_self_test_inventory_is_nonempty_and_independent_of_pr_selection(self) -> None:
        done = subprocess.run([sys.executable, str(HELPER), "--list-self-tests"], cwd=ROOT,
                              env=self.env(GITHUB_EVENT_NAME="schedule"),
                              capture_output=True, text=True, timeout=30)
        self.assertEqual(done.returncode, 0, done.stderr)
        self.assertTrue(done.stdout.strip())
        self.assertEqual(done.stdout.splitlines(), list(selector.SELF_TEST_INPUTS))

    def test_every_bundles_own_input_change_selects_it(self) -> None:
        for title, inputs in (selector.SELF_TEST_INPUTS | selector.SOURCE_SCAN_INPUTS).items():
            with self.subTest(title=title):
                changed = inputs[0].replace("**", "nested/changed.py")
                self.assertNotIn(title, self.cli(SCRIPT_CHECK_CHANGED_FILES=json.dumps([changed])))

    def test_python_source_quality_and_dashboard_follow_their_inputs(self) -> None:
        self.assertNotIn(QUALITY, selector.SELF_TEST_INPUTS)
        for path in ("scripts/abc.py", "scripts/ci/nested/file.py", "tests/a/b/test_nested.py",
                     "scripts/ci/ruff.toml", "scripts/ci/mypy.ini", "scripts/ci/python-quality-requirements.txt",
                     "scripts/ci/ruff-baseline.json", "dashboard/eslint-baseline.json"):
            with self.subTest(path=path):
                self.assertNotIn(QUALITY, selector.skipped_checks(self.env(SCRIPT_CHECK_CHANGED_FILES=json.dumps([path]))))
        for path, python_skipped, dashboard_skipped in (("docs/notes.md", True, True), ("defaults.json", True, False),
                ("dashboard/src/app.tsx", True, False), ("scripts/new.py", False, True),
                ("dashboard/eslint-baseline.json", False, False)):
            with self.subTest(path=path):
                skipped = selector.gate_skips(self.env(SCRIPT_CHECK_CHANGED_FILES=json.dumps([path])))
                self.assertEqual(QUALITY in skipped, python_skipped)
                self.assertEqual("dashboard build/test" in skipped, dashboard_skipped)

    def test_common_input_changes_select_every_bundle(self) -> None:
        for path in ("scripts/ci-script-checks.sh", "scripts/ci/script_check_inputs.py",
                     "tests/test_script_check_inputs.py", ".github/workflows/nested/ci.yml"):
            with self.subTest(path=path):
                self.assertEqual(self.cli(SCRIPT_CHECK_CHANGED_FILES=json.dumps([path])), {})

    def test_live_source_fixture_changes_select_their_bundles(self) -> None:
        cases = {
            "tests/test_dev_instance_runtime.py":
                "Isolated instance credential binary tests",
            "src/config/test_instance.rs":
                "Isolated instance credential binary tests",
            "src/config/test_instance/child.rs":
                "Isolated instance credential binary tests",
            "src/services/claude_tui/hook_relay/ordered_queue.rs":
                "Isolated instance credential binary tests",
            "src/services/discord/tui_prompt_relay/tests/scenario_census_e2e.rs":
                "Comment-only change checker self-tests",
            "src/services/discord/session_notice/injected_prompt_policy.rs":
                "TUI relay e2e harness unit tests (#5065/#5997)",
            "src/services/discord/commands/control/native.rs":
                "TUI relay e2e harness unit tests (#5065/#5997)",
            ".config/nextest.toml":
                "PR infrastructure failure rerun classifier (#4392/#5207)",
            ".github/actions/ensure-swap/nested/helper.sh":
                "Lib test build and clippy swap + memory probe contract",
            ".github/actions/nested/action.yml":
                "GitHub Actions are pinned to commit SHAs",
            "src/services/claude_tui/input.rs":
                "Claude login binding tests",
            ".github/dependabot.yml":
                "External toolchain draft/approval/smoke tests (#4555)",
            ".github/PULL_REQUEST_TEMPLATE.md":
                "Comment-only change checker self-tests",
            ".github/actions/sccache-or-nothing/action.yml":
                "Script checks input selection contract",
        }
        for path, title in cases.items():
            with self.subTest(path=path):
                self.assertNotIn(title, self.cli(SCRIPT_CHECK_CHANGED_FILES=json.dumps([path])))

    def test_user_feature_map_inputs_select_both_checks(self) -> None:
        titles = {"User feature map static check", "User feature map generation contract"}
        self.assertTrue(titles <= selector.SELF_TEST_INPUTS.keys())
        self.assertNotIn("User feature map source contract", selector.SELF_TEST_INPUTS)
        paths = (
            "docs/user-feature-map.rows.yaml", "docs/user-feature-map.md",
            "docs/source-of-truth.md", "scripts/ci/user_feature_map_report.py",
            "docs/test-infra.design.md", "docs/e2e/multi-provider-e2e.md",
            "tests/e2e/tui_relay/scenarios/README.md",
            "tests/e2e/tui_relay/scenarios/E-50-claude-clear-and-turns.yaml",
            "tests/e2e/tui_relay/scenarios/retired/E-retired.yaml",
            "scripts/e2e/tui_relay/assertion_registry.py", "scripts/e2e/run_tui_relay.py",
            "scripts/generate_user_feature_map.py", "tests/test_generate_user_feature_map.py",
            "tests/test_user_feature_map_static.py",
        )
        for path in paths:
            with self.subTest(path=path):
                skipped = self.cli(SCRIPT_CHECK_CHANGED_FILES=json.dumps([path]))
                self.assertTrue(titles.isdisjoint(skipped), skipped)

    def test_named_test_source_changes_select_both_feature_map_checks(self) -> None:
        titles = {"User feature map static check", "User feature map generation contract"}
        paths = (
            "src/services/discord/tui_prompt_relay/tests/scenario_census_e2e.rs",
            "scripts/e2e/tui_relay/test_driver_health.py",
            "tests/test_dev_instance.py",
        )
        for path in paths:
            with self.subTest(path=path):
                skipped = self.cli(SCRIPT_CHECK_CHANGED_FILES=json.dumps([path]))
                self.assertTrue(titles.isdisjoint(skipped), f"feature map checks skipped for {path}")

    def test_user_feature_map_unknown_selection_executes_both_checks(self) -> None:
        titles = {"User feature map static check", "User feature map generation contract"}
        self.assertTrue(titles <= selector.SELF_TEST_INPUTS.keys())
        for changes in ("", "[]", "malformed"):
            with self.subTest(changes=changes):
                done = self.fixture_runner(SCRIPT_CHECK_CHANGED_FILES=changes)
                self.assertTrue(titles <= self.executed(done))

    def test_added_deleted_and_renamed_paths_need_no_file_to_exist(self) -> None:
        fixture = {"alpha": ("tools/alpha/**",), "beta": ("tools/beta/**",)}
        with patch.object(selector, "SELF_TEST_INPUTS", fixture), patch.object(selector, "SOURCE_SCAN_INPUTS", {}):
            for paths in (["tools/alpha/new/deep.sh"], ["tools/alpha/deleted.sh"],
                          ["tools/alpha/old.sh", "renamed/new.sh"]):
                with self.subTest(paths=paths):
                    skipped = selector.skipped_checks(self.env(SCRIPT_CHECK_CHANGED_FILES=json.dumps(paths)))
                    self.assertEqual(set(skipped), {"beta"})

    def test_main_nightly_dispatch_unknown_and_missing_events_run_every_bundle(self) -> None:
        for event in ("push", "schedule", "workflow_dispatch", "pull_request_target", "", "unknown"):
            with self.subTest(event=event):
                self.assertEqual(self.cli(GITHUB_EVENT_NAME=event), {})

    def test_unavailable_changes_results_run_every_bundle(self) -> None:
        for result in ("", "failure", "skipped", "cancelled", "unknown", "Success", "full-sweep"):
            with self.subTest(result=result):
                self.assertEqual(self.cli(SCRIPT_CHECK_CHANGES_RESULT=result), {})

    def test_missing_empty_or_malformed_changed_files_run_every_bundle(self) -> None:
        for raw in ("", "not-json", "null", "{}", '"src/a.rs"', "[]", "[1]", "[true]",
                    '[""]', '["/src/a.rs"]', '["../src/a.rs"]', '["src//a.rs"]',
                    '["src/./a.rs"]', '["src/a\\nb.rs"]', '["src\\\\a.rs"]',
                    '["src/unrelated.rs", null]'):
            with self.subTest(raw=raw):
                self.assertEqual(self.cli(SCRIPT_CHECK_CHANGED_FILES=raw), {})

    def test_event_fallback_and_github_event_precedence(self) -> None:
        self.assertEqual(set(self.cli(GITHUB_EVENT_NAME="", GFP_EVENT_NAME="pull_request")),
                         set(selector.SELF_TEST_INPUTS) | {QUALITY})
        self.assertEqual(self.cli(GITHUB_EVENT_NAME="push", GFP_EVENT_NAME="pull_request"), {})

    def test_every_self_test_is_registered_with_a_real_runner_shard(self) -> None:
        done = subprocess.run([BASH, str(ROOT / "scripts/ci-script-checks.sh")],
                              cwd=ROOT, env=self.env(PYTHON=sys.executable, SCRIPT_CHECK_LIST="1"),
                              capture_output=True, text=True, timeout=30)
        self.assertEqual(done.returncode, 0, done.stdout + done.stderr)
        titles = [line.split("\t", 1)[1] for line in done.stdout.splitlines()]
        self.assertEqual(set(selector.SELF_TEST_INPUTS) - set(titles), set())
        self.assertEqual(set(selector.SOURCE_SCAN_INPUTS) - set(titles), set())
        self.assertTrue(set(titles) - set(selector.SELF_TEST_INPUTS))

    def test_pr_workflow_passes_all_changed_paths_and_the_changes_outcome(self) -> None:
        from tests.test_high_risk_recovery_path_filter import select

        jobs = yaml.safe_load((ROOT / ".github/workflows/ci-pr.yml").read_text())["jobs"]
        changes = jobs["changes"]
        step = next(step for step in changes["steps"] if step.get("id") == "filter")
        self.assertEqual(step["with"]["list-files"], "json")
        filters = yaml.safe_load(step["with"]["filters"])
        for path in ("README.md", ".gitignore", "src/new/mod.rs", ".new/nested/deep/file",
                     "new-top-level/a", "new dir/file with spaces.sh"):
            with self.subTest(path=path):
                self.assertIn("script_check_files", select(filters, [path]))
        self.assertEqual(changes["outputs"]["script_check_files"],
                         "${{ steps.filter.outputs.script_check_files_files }}")
        for job_id in SCRIPT_JOBS:
            job = jobs[job_id]
            self.assertEqual(job["needs"], "changes")
            self.assertEqual(job["if"], "${{ !github.event.pull_request.draft && needs.changes.outputs.sweep_cache != 'full' && !cancelled() && needs.changes.result != 'skipped' }}")
            run = next(step for step in job["steps"] if step.get("name") == "Run script checks")
            self.assertNotIn("if", run)
            self.assertEqual(run["env"]["SCRIPT_CHECK_CHANGES_RESULT"], "${{ needs.changes.outputs.sweep_proof == 'true' && 'full-sweep' || needs.changes.result }}")
            self.assertEqual(run["env"]["SCRIPT_CHECK_CHANGED_FILES"],
                             "${{ needs.changes.outputs.script_check_files }}")
            self.assertNotIn("SCRIPT_CHECK_SELF_TESTS_ONLY", run["env"])

    def test_main_and_nightly_call_every_self_test_without_pr_path_inputs(self) -> None:
        for name in ("ci-main.yml", "ci-nightly.yml"):
            jobs = yaml.safe_load((ROOT / ".github/workflows" / name).read_text())["jobs"]
            runners = [(job, step) for job in jobs.values() for step in job.get("steps", [])
                       if step.get("run") == "./scripts/ci-script-checks.sh"]
            self.assertTrue(runners)
            for job, step in runners:
                if name == "ci-main.yml":
                    self.assertEqual(job["needs"], "reuse_pr_sweep")
                    self.assertEqual(job["if"], "${{ !cancelled() && needs.reuse_pr_sweep.outputs.reused != 'true' }}")
                else:
                    self.assertNotIn("if", job)
                    self.assertNotIn("needs", job)
                self.assertNotIn("if", step)
                env = step["env"]
                self.assertEqual(env["GFP_EVENT_NAME"], "${{ github.event_name }}")
                self.assertNotIn("SCRIPT_CHECK_CHANGES_RESULT", env)
                self.assertNotIn("SCRIPT_CHECK_CHANGED_FILES", env)
            if name == "ci-nightly.yml":
                self.assertEqual(len(runners), 1)
                self.assertEqual(runners[0][1]["env"]["SCRIPT_CHECK_SELF_TESTS_ONLY"], "1")

    def test_nightly_runs_source_only_shell_and_path_checks_through_the_registry(self) -> None:
        nightly = yaml.safe_load((ROOT / ".github/workflows/ci-nightly.yml").read_text())
        job = nightly["jobs"]["scripts"]
        for title, prerequisite in (("shellcheck scripts", "command -v shellcheck >/dev/null && "),
                                    ("Path integrity check", "")):
            steps = [step for step in job["steps"] if step.get("name") == title]
            self.assertEqual(steps, [{
                "name": title, "shell": "bash", "env": {"BASH_ENV": "/dev/null", "PYTHON": "python3"},
                "run": f'{prerequisite}./scripts/ci-script-checks.sh --check "{title}"',
            }])
            self.assertNotIn(title, selector.SELF_TEST_INPUTS)

    def test_nightly_credential_bundle_has_the_pr_cargo_shards_rust_setup(self) -> None:
        pr = yaml.safe_load((ROOT / ".github/workflows/ci-pr.yml").read_text())
        nightly = yaml.safe_load((ROOT / ".github/workflows/ci-nightly.yml").read_text())
        title = "Isolated instance credential binary tests"
        listed = subprocess.run(
            [BASH, str(ROOT / "scripts/ci-script-checks.sh")], cwd=ROOT,
            env=self.env(PYTHON=sys.executable, SCRIPT_CHECK_LIST="1"),
            capture_output=True, text=True, timeout=30)
        self.assertEqual(listed.returncode, 0, listed.stdout + listed.stderr)
        owners = [shard for shard, name in (line.split("\t", 1)
                  for line in listed.stdout.splitlines()) if name == title]
        self.assertEqual(owners, ["cargo"])
        self.assertIn(title, selector.SELF_TEST_INPUTS)
        self.assertEqual(selector.skipped_checks(self.env(GITHUB_EVENT_NAME="schedule")), {})

        pr_job = pr["jobs"]["scripts"]
        pr_run = next(step for step in pr_job["steps"]
                      if step.get("run") == "./scripts/ci-script-checks.sh")
        self.assertEqual(pr_run["env"]["SCRIPT_CHECK_SHARD"], owners[0])
        job = nightly["jobs"]["scripts"]
        run = next(step for step in job["steps"]
                   if step.get("run") == "./scripts/ci-script-checks.sh")
        self.assertNotIn("if", job)
        self.assertNotIn("if", run)
        self.assertNotIn("continue-on-error", run)
        self.assertNotIn("SCRIPT_CHECK_SHARD", run["env"])
        self.assertEqual(run["env"]["SCRIPT_CHECK_SELF_TESTS_ONLY"], "1")
        self.assertEqual(nightly["env"]["RUSTC_WRAPPER"], "sccache")
        sccache_action = "./.github/actions/sccache-or-nothing"
        rust_action = action_pin(pr_job["steps"], "dtolnay/rust-toolchain")
        for action in (rust_action, sccache_action):
            with self.subTest(action=action):
                setup = [step for step in job["steps"] if step.get("uses") == action]
                self.assertEqual(len(setup), 1, f"nightly credential bundle needs {action}")
                self.assertNotIn("if", setup[0])
                self.assertNotIn("continue-on-error", setup[0])
                self.assertLess(job["steps"].index(setup[0]), job["steps"].index(run))
                reference = next(step for step in pr_job["steps"] if step.get("uses") == action)
                if action == sccache_action:
                    action_config = yaml.safe_load((ROOT / sccache_action / "action.yml").read_text())
                    default = action_config["inputs"]["enabled"]["default"]
                    self.assertEqual(job["runs-on"], "ubuntu-24.04")
                    self.assertEqual(setup[0].get("with", {}).get("enabled", default), "true")
                    self.assertEqual(reference["with"]["enabled"], "${{ runner.environment == 'github-hosted' }}")
                else:
                    self.assertEqual(setup[0].get("with"), reference.get("with"))
        for profile in ("CARGO_PROFILE_DEV_DEBUG", "CARGO_PROFILE_TEST_DEBUG"):
            self.assertEqual(run["env"].get(profile), "0")

    def fixture_runner(self, *, remove_helper: bool = False, child_probe: bool = False,
                       **extra: str) -> subprocess.CompletedProcess[str]:
        prefix = runner_prelude(ROOT)
        bodies = []
        for title in ("fixture current source", *selector.SELF_TEST_INPUTS):
            child = ('/bin/bash -c \'test -z "${SCRIPT_CHECK_SELF_TESTS_ONLY:-}"\'\n'
                     if child_probe else "")
            bodies.append(f'if run_check guards "{title}"; then\n'
                          f'{child}printf "%s\\n" {shlex.quote("executed: " + title)}\nfi\n')
        with tempfile.TemporaryDirectory(prefix="script-check-selector-runner-") as directory:
            root = Path(directory)
            (root / "scripts/ci").mkdir(parents=True)
            helper = root / "scripts/ci/script_check_inputs.py"
            if not remove_helper:
                helper.write_bytes(HELPER.read_bytes())
                shutil.copytree(ROOT / "scripts/ci/checks.d", root / "scripts/ci/checks.d")
            (root / TIMING).write_bytes((ROOT / TIMING).read_bytes())
            runner = root / "scripts/ci-script-checks.sh"
            runner.write_text(prefix + "\n".join(bodies))
            return subprocess.run([BASH, str(runner)], cwd=root,
                                  env=self.env(PYTHON=sys.executable, SCRIPT_CHECK_SHARD="guards", **extra),
                                  capture_output=True, text=True, timeout=30)

    def test_shellcheck_batches_file_arguments_and_propagates_failure(self) -> None:
        aggregate = registry_text(ROOT)
        marker = 'if run_check guards "shellcheck scripts"; then\n'
        prefix, remainder = runner_prelude(ROOT), aggregate.split(marker, 1)[1]
        block = remainder.split("\nif run_check ", 1)[0]
        files = ("./plain.sh", "./nested/two words.sh", "./nested/line\nbreak.sh")
        with tempfile.TemporaryDirectory(prefix="shellcheck-batch-") as directory:
            root = Path(directory)
            for name in (*files, "./target/ignored.sh", "./.git/ignored.sh", "./ignored.txt"):
                path = root / name
                path.parent.mkdir(parents=True, exist_ok=True)
                path.touch()
            helper = root / "scripts/ci/script_check_inputs.py"
            helper.parent.mkdir(parents=True)
            helper.write_bytes(HELPER.read_bytes())
            (root / TIMING).write_bytes((ROOT / TIMING).read_bytes())
            runner = root / "checks"
            runner.write_text(prefix + marker + block)
            fake = root / "shellcheck"
            fake.write_text(
                f"#!{sys.executable}\n"
                "import json, os, sys\n"
                "args = sys.argv[1:]\n"
                "status = 7 if os.environ['SHELLCHECK_FAIL_FILE'] in args[2:] else 0\n"
                "with open(os.environ['SHELLCHECK_LOG'], 'a') as log:\n"
                "    print(json.dumps([args, status]), file=log)\n"
                "raise SystemExit(status)\n"
            )
            fake.chmod(0o755)
            log = root / "invocations.jsonl"
            for fail_file, expected_status in (("", 0), (files[2], 7)):
                with self.subTest(fail_file=fail_file):
                    log.write_text("")
                    done = subprocess.run(
                        [BASH, str(runner)], cwd=root,
                        env=self.env(PYTHON=sys.executable, SCRIPT_CHECK_SHARD="guards",
                                     PATH=f"{root}{os.pathsep}{os.defpath}", BASH_ENV="/dev/null",
                                     GITHUB_STEP_SUMMARY="", SHELLCHECK_LOG=str(log),
                                     SHELLCHECK_FAIL_FILE=fail_file),
                        capture_output=True, text=True, timeout=10,
                    )
                    calls = [json.loads(line) for line in log.read_text().splitlines()]
                    self.assertEqual(len(calls), 1, calls)
                    (args, status), = calls
                    self.assertEqual(args[:2], ["-S", "warning"])
                    self.assertCountEqual(args[2:], (*files, f"./{TIMING}"))
                    self.assertEqual(status, expected_status)
                    self.assertEqual(done.returncode == 0, expected_status == 0,
                                     done.stdout + done.stderr)

    def test_shellcheck_respects_concurrency_override_and_rejects_invalid_values(self) -> None:
        aggregate = registry_text(ROOT)
        marker = 'if run_check guards "shellcheck scripts"; then\n'
        prefix, remainder = runner_prelude(ROOT), aggregate.split(marker, 1)[1]
        block = remainder.split("\nif run_check ", 1)[0]
        with tempfile.TemporaryDirectory(prefix="shellcheck-jobs-") as directory:
            root = Path(directory)
            for idx in range(9):
                (root / f"script_{idx}.sh").touch()
            helper = root / "scripts/ci/script_check_inputs.py"
            helper.parent.mkdir(parents=True)
            helper.write_bytes(HELPER.read_bytes())
            (root / TIMING).write_bytes((ROOT / TIMING).read_bytes())
            runner = root / "checks"
            runner.write_text(prefix + marker + block)
            active_dir = root / "active"
            active_dir.mkdir()
            counts = root / "counts.log"
            fake = root / "shellcheck"
            fake.write_text(
                f"#!{sys.executable}\n"
                "import os, time\n"
                "from pathlib import Path\n"
                "slot = Path(os.environ['SHELLCHECK_ACTIVE_DIR']) / str(os.getpid())\n"
                "slot.mkdir()\n"
                "with open(os.environ['SHELLCHECK_COUNTS'], 'a') as log:\n"
                "    print(len(list(slot.parent.iterdir())), file=log, flush=True)\n"
                "time.sleep(0.05)\n"
                "with open(os.environ['SHELLCHECK_COUNTS'], 'a') as log:\n"
                "    print(len(list(slot.parent.iterdir())), file=log, flush=True)\n"
                "slot.rmdir()\n"
            )
            fake.chmod(0o755)
            base_env = self.env(
                PYTHON=sys.executable, SCRIPT_CHECK_SHARD="guards",
                PATH=f"{root}{os.pathsep}{os.defpath}", BASH_ENV="/dev/null",
                GITHUB_STEP_SUMMARY="", SHELLCHECK_ACTIVE_DIR=str(active_dir),
                SHELLCHECK_COUNTS=str(counts), SHELLCHECK_JOBS="",
            )
            for extra in ({"SCRIPT_CHECK_INNER_JOBS": "1"},
                          {"SCRIPT_CHECK_INNER_JOBS": "4", "SHELLCHECK_JOBS": "1"}):
                with self.subTest(serial=extra):
                    counts.write_text("")
                    done = subprocess.run(
                        [BASH, str(runner)], cwd=root, env={**base_env, **extra},
                        capture_output=True, text=True, timeout=15,
                    )
                    self.assertEqual(done.returncode, 0, done.stdout + done.stderr)
                    observed = [int(line) for line in counts.read_text().splitlines()]
                    self.assertEqual(len(observed), 6, observed)
                    self.assertEqual(max(observed), 1, observed)
            for extra in ({"SCRIPT_CHECK_INNER_JOBS": "0"},
                          {"SCRIPT_CHECK_INNER_JOBS": "abc"},
                          {"SCRIPT_CHECK_INNER_JOBS": "4", "SHELLCHECK_JOBS": "0"},
                          {"SCRIPT_CHECK_INNER_JOBS": "4", "SHELLCHECK_JOBS": "abc"}):
                with self.subTest(invalid=extra):
                    counts.write_text("")
                    done = subprocess.run(
                        [BASH, str(runner)], cwd=root, env={**base_env, **extra},
                        capture_output=True, text=True, timeout=15,
                    )
                    self.assertNotEqual(done.returncode, 0, done.stdout + done.stderr)
                    self.assertEqual(counts.read_text(), "")

    def test_tui_o_activation_block_keeps_activation_and_boot_wiring(self) -> None:
        aggregate = registry_text(ROOT)
        sections = re.split(r"(?=^if run_check )", aggregate, flags=re.MULTILINE)
        blocks = [block for block in sections[1:]
                  if '"TUI O activation and retired panel boot wiring' in block.splitlines()[0]]
        self.assertEqual(len(blocks), 1)
        self.assertIn("run_check census ", blocks[0].splitlines()[0])
        calls = [line.strip() for line in blocks[0].split("\nfi", 1)[0].splitlines()[1:]
                 if line.startswith('"$PYTHON"')]
        self.assertEqual(calls.count('"$PYTHON" -m unittest tests.test_retired_panel_boot_wiring'), 1)
        self.assertEqual(calls.count('"$PYTHON" scripts/check_tui_o_admission.py'), 1)
        self.assertEqual(calls.count('"$PYTHON" -m unittest tests.test_check_tui_o_admission'), 1)
        self.assertEqual(aggregate.count("Legacy restart replay activation validator (#5925)"), 0)
        self.assertEqual(calls.count('"$PYTHON" -m unittest tests.test_check_p5925_activation'), 1)
        self.assertEqual(aggregate.count("p5925_activation"), 1)
        self.assertEqual([call for call in calls if "legacy_body_gate" in call], [])

    def test_isolated_guards_execute_real_declarations_without_rust_tools(self) -> None:
        aggregate = registry_text(ROOT)
        sections = re.split(r"(?=^if run_check )", aggregate, flags=re.MULTILINE)
        blocks = [block for block in sections[1:]
                  if ' "Isolated instance ' in block.splitlines()[0]]
        self.assertTrue(blocks, "isolated instance checks must be registered")
        expected = sum(unittest.defaultTestLoader.loadTestsFromName(name).countTestCases()
                       for name in ("tests.test_dev_instance", "tests.test_dev_instance_files"))
        self.assertGreater(expected, 0)
        with tempfile.TemporaryDirectory(prefix="isolated-guards-without-rust-") as directory:
            root = Path(directory)
            tools = root / "bin"
            tools.mkdir()
            for name in ("awk", "cat", "mktemp", "rm", "tee"):
                target = shutil.which(name)
                self.assertIsNotNone(target)
                (tools / name).symlink_to(target)
            runner = root / "checks.sh"
            runner.write_text(runner_prelude(ROOT) + "".join(blocks))
            done = subprocess.run(
                [BASH, str(runner)], cwd=ROOT,
                env={"PATH": str(tools), "PYTHON": sys.executable, "BASH_ENV": "/dev/null",
                     "GITHUB_EVENT_NAME": "pull_request", "SCRIPT_CHECK_SHARD": "guards",
                     "SCRIPT_CHECK_CHANGES_RESULT": "success",
                     "SCRIPT_CHECK_CHANGED_FILES": json.dumps(["scripts/dev_instance/files.py"])},
                capture_output=True, text=True, timeout=60)
        self.assertEqual(done.returncode, 0, done.stdout + done.stderr)
        counts = [int(value) for value in re.findall(r"^Ran (\d+) tests? in ", done.stderr,
                                                    flags=re.MULTILINE)]
        self.assertEqual(sum(counts), expected, done.stdout + done.stderr)
        self.assertNotRegex(done.stderr, r"skipped=|FAILED|BLOCKED_BINARY")

    def executed(self, done: subprocess.CompletedProcess[str]) -> set[str]:
        self.assertEqual(done.returncode, 0, done.stdout + done.stderr)
        return {line.removeprefix("executed: ") for line in done.stdout.splitlines()
                if line.startswith("executed: ")}

    def test_runner_keeps_source_checks_and_logs_every_unrelated_skip(self) -> None:
        done = self.fixture_runner()
        self.assertEqual(self.executed(done), {"fixture current source"})
        self.assertEqual(done.stdout.count("skipped: 입력 변경 없음 ("), len(selector.SELF_TEST_INPUTS))

    def test_runner_changed_fixture_input_executes_only_its_self_test_bundle(self) -> None:
        done = self.fixture_runner(SCRIPT_CHECK_CHANGED_FILES=json.dumps([
            "src/services/discord/session_notice/injected_prompt_policy.rs",
        ]))
        self.assertEqual(self.executed(done), {
            "fixture current source", "TUI relay e2e harness unit tests (#5065/#5997)",
            "User feature map static check", "User feature map generation contract",
        })
        self.assertEqual(done.stdout.count("skipped: 입력 변경 없음 ("), len(selector.SELF_TEST_INPUTS) - 3)

    def test_src_scan_checks_skip_without_rust_and_run_on_rust_script_baseline_or_lexer(self) -> None:
        self.assertEqual(SRC_SCAN_CHECKS | {QUALITY}, set(selector.SOURCE_SCAN_INPUTS))
        self.assertTrue(SRC_SCAN_CHECKS.isdisjoint(selector.SELF_TEST_INPUTS))
        skipped = self.cli(SCRIPT_CHECK_CHANGED_FILES=json.dumps(["docs/notes.md", "scripts/other.sh"]))
        self.assertLessEqual(SRC_SCAN_CHECKS, skipped.keys())
        for path in ("src/lib.rs", "src/services/new/violation.rs", "src/services/tui_input/ledger/notes.md"):
            with self.subTest(path=path):
                self.assertTrue(SRC_SCAN_CHECKS.isdisjoint(
                    self.cli(SCRIPT_CHECK_CHANGED_FILES=json.dumps([path]))))
        lexer_users = SRC_SCAN_CHECKS - {MUTEX_TITLE}
        for path in ("scripts/rust_lex.py", "scripts/rust_cfg.py", "scripts/rust_production.py",
                     "scripts/test_only_module_skip_pin.d/new.txt"):
            with self.subTest(path=path):
                self.assertTrue(lexer_users.isdisjoint(
                    self.cli(SCRIPT_CHECK_CHANGED_FILES=json.dumps([path]))))
        owned = {
            "scripts/ci/tmux_boundary.py": "Destructive call-site per-file ratchet (#5071 T3-A4)",
            "scripts/destructive_call_site_baseline.json": "Destructive call-site per-file ratchet (#5071 T3-A4)",
            "scripts/crate_cfg_test_baseline.txt": "Dependency crate test-only cfg ratchet",
            "scripts/production_cfg_baseline.json": "Dependency crate test-only cfg ratchet",
            "crates/adk-base/Cargo.toml": "Dependency crate test-only cfg ratchet",
            "scripts/cfg_not_test_baseline.json": "Production-only Rust cfg ratchet (#9106)",
            "scripts/ci/rust_include_reads.py": "Production-only Rust cfg ratchet (#9106)",
            "tests/test_cfg_not_test_ratchet.py": "Production-only Rust cfg ratchet (#9106)",
            "tests/test_ci_script_checks_registry.py": "Production-only Rust cfg ratchet (#9106)",
            "scripts/config_snapshot_reader_exceptions.json": "Config snapshot disk-reader zero guard",
            "scripts/check_p5925_activation.py": "TUI O activation and retired panel boot wiring",
            "tests/test_check_p5925_activation.py": "TUI O activation and retired panel boot wiring",
            "scripts/ci/test_wait_allowlist.txt": "Rust test source wiring and PG classification",
            "tests/runtime_root.rs": "Rust test source wiring and PG classification",
            "scripts/check_test_mutex_poison_recovery.py": MUTEX_TITLE,
            "Cargo.toml": "Durable frontier writer per-file call-site allowlist (#5071)",
            "tests/new_proof.rs": "Config snapshot disk-reader zero guard",
        }
        for path, title in owned.items():
            with self.subTest(path=path):
                self.assertNotIn(title, self.cli(SCRIPT_CHECK_CHANGED_FILES=json.dumps([path])))

    def test_src_scan_violation_fails_the_real_block_unless_rust_is_unchanged(self) -> None:
        aggregate = registry_text(ROOT)
        sections = re.split(r"(?=^if run_check )", aggregate, flags=re.MULTILINE)
        block, = [section for section in sections[1:] if f'"{MUTEX_TITLE}"' in section.splitlines()[0]]
        with tempfile.TemporaryDirectory(prefix="src-scan-violation-") as directory:
            root = Path(directory)
            for rel in ("scripts/ci/script_check_inputs.py", TIMING,
                        "scripts/check_test_mutex_poison_recovery.py"):
                (root / rel).parent.mkdir(parents=True, exist_ok=True)
                (root / rel).write_bytes((ROOT / rel).read_bytes())
            (root / "src").mkdir()
            (root / "src/lib.rs").write_text(
                "static GATE: std::sync::Mutex<()> = std::sync::Mutex::new(());\n"
                "fn hold() { let _guard = GATE.lock().unwrap(); }\n")
            runner = root / "checks.sh"
            runner.write_text(runner_prelude(ROOT) + block)
            for changed, failed in ((["src/lib.rs"], True), (["docs/notes.md"], False)):
                with self.subTest(changed=changed):
                    done = subprocess.run(
                        [BASH, str(runner)], cwd=root,
                        env=self.env(PYTHON=sys.executable, SCRIPT_CHECK_SHARD=block.split(maxsplit=3)[2],
                                     BASH_ENV="/dev/null", GITHUB_STEP_SUMMARY="",
                                     SCRIPT_CHECK_CHANGED_FILES=json.dumps(changed)),
                        capture_output=True, text=True, timeout=60)
                    output = done.stdout + done.stderr
                    self.assertEqual(done.returncode != 0, failed, output)
                    self.assertEqual(f"FAIL: {MUTEX_TITLE}" in output, failed, output)
                    self.assertEqual(f"skipped: 입력 변경 없음" in done.stdout, not failed, output)

    def test_runner_continuous_manifest_input_executes_tui_relay_harness(self) -> None:
        path = "docs/e2e-continuous/bundles.schema1.json"
        title = "TUI relay e2e harness unit tests (#5065/#5997)"
        self.assertNotIn(title, self.cli(SCRIPT_CHECK_CHANGED_FILES=json.dumps([path])))
        done = self.fixture_runner(SCRIPT_CHECK_CHANGED_FILES=json.dumps([path]))
        self.assertEqual(self.executed(done), {"fixture current source", title})
        self.assertNotIn(f"skipped: 입력 변경 없음 ({title})", done.stdout)

    def test_runner_main_nightly_dispatch_and_unknown_changes_execute_every_bundle(self) -> None:
        cases = ({"GITHUB_EVENT_NAME": event} for event in ("push", "schedule", "workflow_dispatch"))
        for case in (*cases, {"SCRIPT_CHECK_CHANGES_RESULT": "skipped"},
                     {"SCRIPT_CHECK_CHANGED_FILES": "[]"}, {"SCRIPT_CHECK_CHANGED_FILES": "malformed"}):
            with self.subTest(case=case):
                done = self.fixture_runner(**case)
                self.assertEqual(self.executed(done), {"fixture current source", *selector.SELF_TEST_INPUTS})
                self.assertNotIn("skipped: 입력 변경 없음", done.stdout)

    def test_runner_helper_failure_executes_every_bundle(self) -> None:
        done = self.fixture_runner(remove_helper=True)
        self.assertEqual(self.executed(done), {"fixture current source", *selector.SELF_TEST_INPUTS})
        self.assertIn("Script check inputs unavailable; running every check", done.stdout)

    def test_runner_nightly_self_tests_only_executes_all_registered_bundles(self) -> None:
        done = self.fixture_runner(child_probe=True, GITHUB_EVENT_NAME="schedule", SCRIPT_CHECK_SELF_TESTS_ONLY="1")
        self.assertEqual(self.executed(done), set(selector.SELF_TEST_INPUTS))
        self.assertIn("skipped: current-source check in self-test-only run (fixture current source)", done.stdout)
        self.assertNotIn("skipped: 입력 변경 없음", done.stdout)

    def test_runner_list_mode_preserves_inventory_without_selection_helper(self) -> None:
        done = self.fixture_runner(remove_helper=True, SCRIPT_CHECK_LIST="1")
        self.assertEqual(self.executed(done), set())
        self.assertEqual(done.stderr, "")
        self.assertEqual(done.stdout.splitlines(),
                         [f"guards\t{title}" for title in ("fixture current source", *selector.SELF_TEST_INPUTS)])

    def test_maintenance_gate_reuses_inventory_refreshed_earlier_in_the_same_run(self) -> None:
        (refresh,), (gate,) = (
            [path for path in check_files(ROOT) if f'if run_check census "{title}' in path.read_text()]
            for title in ("Generate inventory docs", "Agent maintenance freshness gate")
        )
        with tempfile.TemporaryDirectory(prefix="maintenance-inventory-reuse-") as directory:
            root = Path(directory)
            checks = root / "scripts/ci/checks.d"
            checks.mkdir(parents=True)
            runner = root / "scripts/ci-script-checks.sh"
            shutil.copyfile(ROOT / "scripts/ci-script-checks.sh", runner)
            shutil.copyfile(HELPER, checks.parent / HELPER.name)
            shutil.copyfile(ROOT / TIMING, root / TIMING)
            shutil.copyfile(gate, checks / gate.name)
            checker = root / "scripts/check_agent_maintenance_docs.py"
            checker.write_bytes((ROOT / "scripts/check_agent_maintenance_docs.py").read_bytes())
            log = root / "generations.log"
            writer = ("from pathlib import Path\n"
                      "def record(target):\n"
                      f"    open({str(log)!r}, 'a').write('generated\\n')\n"
                      "    target.parent.mkdir(parents=True, exist_ok=True)\n"
                      "    target.write_text('# Module inventory\\n')\n")
            (root / "scripts/generate_inventory_docs.py").write_text(
                writer + "GENERATED_DOCS_DIR = Path(__file__).resolve().parents[1] / 'docs/generated'\n"
                "collect_modules = list\nrender_module_inventory = str\n"
                "def write_documents(documents, check):\n    [record(path) for path in documents]\n")
            (root / "scripts/giant_file_progress.py").write_text(
                writer + "import os, sys\nif os.environ.get('GFP_FAIL'):\n    sys.exit(2)\n"
                f"record(Path({str(root / 'docs/generated/module-inventory.md')!r}))\n")
            python = root / "python"
            python.write_text(f'#!/bin/sh\n[ "$1 $2" = "-m unittest" ] && exit 0\nexec {sys.executable} "$@"\n')
            python.chmod(0o755)
            for run_refresh, fail, status, generations in ((True, "", 0, 1),
                                                           (False, "", 0, 1),
                                                           (True, "1", 2, 1)):
                with self.subTest(run_refresh=run_refresh, fail=fail):
                    log.write_text("")
                    if run_refresh:
                        shutil.copyfile(refresh, checks / refresh.name)
                    else:
                        (checks / refresh.name).unlink(missing_ok=True)
                    done = subprocess.run([BASH, str(runner)], cwd=root,
                                          env=self.env(PYTHON=str(python), SCRIPT_CHECK_SHARD="census",
                                                       BASH_ENV="/dev/null", GFP_FAIL=fail),
                                          capture_output=True, text=True, timeout=60)
                    self.assertEqual(done.returncode, status, done.stdout + done.stderr)
                    self.assertEqual(log.read_text().count("generated"), generations,
                                     done.stdout + done.stderr)

if __name__ == "__main__":
    unittest.main()
