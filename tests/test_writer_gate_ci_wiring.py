"""Discrimination tests for the external writer-gate wiring checker (#5308)."""

from __future__ import annotations

import importlib.util
import re
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

import yaml

from scripts.ci.script_check_inputs import GATE_EXCLUSIONS
from scripts.ci.script_check_registry import registry_text


REPO_ROOT = Path(__file__).resolve().parents[1]
SCRIPT = REPO_ROOT / "scripts/check_writer_gate_ci_wiring.py"
SPEC = importlib.util.spec_from_file_location("writer_gate_ci_wiring", SCRIPT)
guard = importlib.util.module_from_spec(SPEC)
sys.modules[SPEC.name] = guard
SPEC.loader.exec_module(guard)

EXPECTED_COMMANDS = (
    '"$PYTHON" scripts/check_durable_frontier_writer_call_sites.py',
    '"$PYTHON" -m unittest tests.test_durable_frontier_writer_call_sites',
    '"$PYTHON" scripts/check_intake_outbox_done_writer_call_sites.py',
    '"$PYTHON" -m unittest tests.test_intake_outbox_done_writer_call_sites',
    '"$PYTHON" scripts/check_destructive_call_site_ratchet.py --check',
    "git diff --exit-code HEAD -- scripts/destructive_call_site_baseline.json",
    '"$PYTHON" -m unittest tests.test_destructive_call_site_ratchet',
    '"$PYTHON" scripts/check_config_snapshot_readers.py',
    '"$PYTHON" -m unittest tests.test_config_snapshot_readers',
    'if run_check windows "Windows GNU workspace compile"; then',
    '"$PYTHON" scripts/ci/windows_cross_check.py',
    '"$PYTHON" -m unittest tests.test_writer_gate_ci_wiring',
    '"$PYTHON" -m unittest tests.test_fast_check_ci_wiring',
)

AGGREGATE_SELF_PROTECTION_COMMANDS = EXPECTED_COMMANDS[-2:]

EXPECTED_HARDENING_SNIPPETS = (
    '''unless execution_contract(script_check_execution, expected_script_check_execution)
  expected = JSON.generate(canonical_yaml(expected_script_check_execution))
  found = JSON.generate(canonical_yaml(script_check_execution))
  warn "#{path}: Script checks aggregate effective execution changed; expected #{expected}; found #{found}"
  exit 1
end''',
)


class WriterGateCiWiringTests(unittest.TestCase):
    def test_required_jobs_reject_inline_script_checks(self) -> None:
        jobs = yaml.safe_load((REPO_ROOT / ".github/workflows/ci-pr.yml").read_text())["jobs"]
        reusable = {
            job["uses"]: yaml.safe_load((REPO_ROOT / job["uses"]).read_text())
            for job in jobs.values() if "uses" in job
        }

        def outside_registry():
            plumbing = re.compile(
                r"^(?:bash scripts/ci/(?:runner-memory|preinstalled-tool|nextest-base-diff|nextest-pr-worker)\.sh "
                r"|(?:timeout 45s )?python3 scripts/ci/(?:comment_only_gate|pr_comparison_history|reuse_pr_sweep|nextest_ci|lib-test-artifact)\.py\b"
                r"|python3? scripts/ci/rust_test_sources\.py compare |python3 scripts/check_relay_authority_contract\.py --nextest-list "
                r"|python3 scripts/run_test_lane\.py |python3 scripts/relay_mutation_wiring_digest\.py$"
                r"|python3 -c 'import yaml' |python3 -m pip install |bash scripts/run_relay_authority_mutations\.sh$"
                r"|\./scripts/ci/(?:postgres-service|run-writer-namespace-windows-targets)\.sh\b"
                r"|bash scripts/ci/prepare-fake-e2e\.sh$)"
            )
            prefetch = {
                'source scripts/ci/nextest-timing-prefetch.sh "$RUNNER_TEMP"',
                'nextest_phase archive-list python3 scripts/ci/nextest_ci.py archive --output "$NEXTEST_DIR" --workspace-remap "$GITHUB_WORKSPACE" \\',
                'nextest_phase plan python3 scripts/ci/nextest_ci.py plan --universe "$NEXTEST_DIR/universe.json" \\',
                'nextest_phase selector python3 scripts/ci/nextest_ci.py selector-audit --plan "$NEXTEST_DIR/plan/plan.json"',
            }
            required = set(jobs["required_contexts"]["needs"])
            pending = list(required)
            while pending:
                needs = jobs[pending.pop()].get("needs", [])
                unseen = ({needs} if isinstance(needs, str) else set(needs)) - required
                pending.extend(unseen)
                required.update(unseen)
            for job in required - {"lint"}:
                if "steps" in jobs[job]:
                    steps = jobs[job]["steps"]
                else:
                    self.assertRegex(jobs[job]["uses"], r"^\./\.github/workflows/[\w-]+\.yml$")
                    steps = [step for called in reusable[jobs[job]["uses"]]["jobs"].values() for step in called["steps"]]
                for step in steps:
                    if job == "scripts" and step == {
                        "name": "Enable remote sccache on exact archive hit",
                        "if": "steps.cargo_cache.outputs.cache-hit == 'true' && env.RUSTC_WRAPPER == 'sccache'",
                        "run": 'echo "SCCACHE_GHA_ENABLED=true" >> "$GITHUB_ENV"',
                    }:
                        continue
                    run = step.get("run", "").strip()
                    if not run or re.fullmatch(r'\./scripts/ci-script-checks\.sh(?: --check "[^"]+")?', run):
                        continue
                    for line in run.splitlines():
                        command = line.strip().removeprefix("env -u AGENTDESK_ROOT_DIR ")
                        if job == "rust_build" and step.get("id") == "plan" and command in prefetch:
                            continue
                        if re.search(r"\b(?:python[0-9.]*|bash)\b|\S+\.sh\b", command) and not plumbing.match(command):
                            yield job, command
                    if job.startswith("scripts") and not plumbing.match(run) and "apt-get install" not in run:
                        yield job, step.get("name")
                    elif step.get("shell", "").startswith(("bash", "python")) and not any(
                        plumbing.match(line.strip()) or
                        (job == "rust_build" and step.get("id") == "plan" and line.strip() in prefetch)
                        for line in run.splitlines()
                    ) and not run.startswith(("deferred=false", "single_wave=0", "printf 'RUSTC_WRAPPER=",
                                              "cargo ", 'version="$(docker exec ', "{\n", "sccache ",
                                              'set -euo pipefail\nbin="$RUNNER_TEMP/fake-e2e-bin"')):
                        yield job, step.get("name")

        self.assertEqual(list(outside_registry()), [])
        jobs["required_contexts"]["needs"].append("parent")
        jobs["parent"] = {"needs": "child", "steps": []}
        jobs["child"] = {"needs": ["leaf"], "steps": []}
        jobs["leaf"] = {"steps": []}
        for job, command in (("scripts", "bash scripts/guard.sh"), ("dashboard", "python3 -m unittest tests.extra"),
                             ("leaf", "python3 scripts/guard.py")):
            jobs[job]["steps"].append({"run": command})
            self.assertIn((job, command), list(outside_registry()))
            jobs[job]["steps"].pop()
        called = reusable[jobs["fake_e2e"]["uses"]]["jobs"]["test"]["steps"]
        called.append({"run": "bash scripts/guard.sh"})
        self.assertIn(("fake_e2e", "bash scripts/guard.sh"), list(outside_registry()))

    def test_gate_inventory_matches_all_ci_shards(self) -> None:
        from tests.test_ci_script_checks_registry import listed, run_runner

        gate = run_runner(REPO_ROOT, "--gate", SCRIPT_CHECK_LIST="1", SCRIPT_CHECK_SHARD="guards")
        self.assertEqual(gate.returncode, 0, gate.stderr)
        self.assertEqual(GATE_EXCLUSIONS, {})
        registry = listed(REPO_ROOT)
        self.assertIn(("cargo", "Shared lib test artifact and PG15 lane gate"), registry)
        expected = [(shard, title) for shard, title in registry if title not in GATE_EXCLUSIONS]
        self.assertEqual([tuple(row.split("\t", 1)) for row in gate.stdout.splitlines()], expected)

    def test_gate_checks_merge_and_reports_all_failures_after_input_selection(self) -> None:
        from tests.test_ci_script_checks_registry import runner_root, run_runner

        with tempfile.TemporaryDirectory() as raw:
            root = Path(raw)
            checks = runner_root(root)
            for rel in ("scripts/ci/script_check_gate.py", ".github/workflows/ci-pr.yml"):
                (root / rel).parent.mkdir(parents=True, exist_ok=True)
                (root / rel).write_bytes((REPO_ROOT / rel).read_bytes())
            (checks / "0010-parents.sh").write_text(
                'if run_check contracts "merge candidate"; then\n'
                'test "$(git rev-parse HEAD^1)" = "$TEST_LANE_BASELINE_REF"\n'
                'test "$(git rev-parse HEAD^2)" = "$GFP_HEAD_SHA"\n'
                'test -z "${GITHUB_ACTIONS:-}${GITHUB_SHA:-}"\n'
                'mkdir -p "${GENERATED_ARTIFACT_REPORT_DIR:?}/user-feature-map"\nfi\n')
            for shard in ("contracts2", "cargo"):
                (checks / f"0015-{shard}.sh").write_text(
                    f'if run_check {shard} "{shard} output"; then\nmkdir target\nfi\n')
                (checks / f"0020-{shard}.sh").write_text(
                    f'if run_check {shard} "{shard} test"; then\n'
                    '# self-test-inputs: changed/**\nfalse\necho unreachable\nfi\n')

            def git(*args):
                return subprocess.check_output(["git", "-c", "user.name=Fixture", "-c", "user.email=fixture@example.invalid",
                                                *args], cwd=root, text=True).strip()

            git("init", "-q")
            git("add", ".")
            git("commit", "-qm", "base")
            base = git("rev-parse", "HEAD")
            block = checks / "0020-contracts2.sh"
            block.write_text(block.read_text().replace("changed/**", "changed/** newly_guarded/**"))
            git("commit", "-qam", "expand inputs on base")
            advanced = git("rev-parse", "HEAD")
            for baseline, path, summary, statuses in (
                (base, "docs/note", "GATE_OK", ["SKIP", "SKIP"]),
                (base, "changed/input", "FAILED_CHECKS: cargo test | contracts2 test", ["FAIL", "FAIL"]),
                (advanced, "newly_guarded/bad.py", "FAILED_CHECKS: contracts2 test", ["SKIP", "FAIL"]),
            ):
                git("switch", "-q", "--detach", base)
                (root / path).parent.mkdir()
                (root / path).touch()
                git("add", path)
                git("commit", "-qm", path)
                result = run_runner(root, "--gate", TEST_LANE_BASELINE_REF=baseline, GFP_EVENT_NAME="pull_request",
                                    GITHUB_ACTIONS="true", GITHUB_SHA=base,
                                    SCRIPT_CHECK_CHANGES_RESULT="success", SCRIPT_CHECK_CHANGED_FILES=f'["{path}"]')
                self.assertEqual(result.returncode, int("FAIL" in statuses), result.stdout + result.stderr)
                *rows, last = result.stdout.splitlines()
                self.assertCountEqual([row.split("\t")[0] for row in rows],
                                      ["PASS"] * 3 + statuses, result.stdout + result.stderr)
                self.assertEqual(last, summary)
                self.assertEqual(git("worktree", "list", "--porcelain").count("worktree "), 1)

    def fixture_text(self) -> str:
        return "\n".join(("#!/usr/bin/env bash", *EXPECTED_COMMANDS, ""))

    def run_process(
        self, text: str, hardening_text: str | None = None
    ) -> subprocess.CompletedProcess[str]:
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            scripts = root / "scripts"
            scripts.mkdir()
            (scripts / "ci-script-checks.sh").write_text(text, encoding="utf-8")
            (scripts / "check-ci-runner-hardening.sh").write_text(
                hardening_text or "\n\n".join(EXPECTED_HARDENING_SNIPPETS) + "\n",
                encoding="utf-8",
            )
            return subprocess.run(
                [sys.executable, str(SCRIPT), "--repo-root", str(root)],
                text=True,
                capture_output=True,
                check=False,
            )

    def test_required_inventory_is_independently_pinned(self) -> None:
        self.assertEqual(
            tuple(invocation.command for invocation in guard.REQUIRED_INVOCATIONS),
            EXPECTED_COMMANDS,
        )
        self.assertEqual(guard.REQUIRED_HARDENING_SNIPPETS, EXPECTED_HARDENING_SNIPPETS)

    def test_real_tree_passes(self) -> None:
        self.assertEqual(guard.check(REPO_ROOT), [])

    def test_effective_execution_assertions_are_independently_pinned(self) -> None:
        self.assertEqual(
            guard.check_hardening_text("\n\n".join(EXPECTED_HARDENING_SNIPPETS)),
            [],
        )
        for snippet in EXPECTED_HARDENING_SNIPPETS:
            with self.subTest(snippet=snippet.splitlines()[0]):
                mutated = "\n\n".join(
                    candidate for candidate in EXPECTED_HARDENING_SNIPPETS if candidate != snippet
                )
                errors = guard.check_hardening_text(mutated)
                self.assertTrue(errors)
                self.assertIn("found 0", errors[0])

    def test_each_required_invocation_deletion_fails(self) -> None:
        baseline = self.fixture_text()
        for command in EXPECTED_COMMANDS:
            with self.subTest(command=command):
                mutated = baseline.replace(f"{command}\n", "", 1)
                self.assertNotEqual(mutated, baseline)
                errors = guard.check_text(mutated)
                self.assertTrue(errors)
                self.assertTrue(
                    any(command in error and "found 0" in error for error in errors),
                    errors,
                )

    def test_process_rejects_each_aggregate_self_protection_deletion(self) -> None:
        baseline = self.fixture_text()
        for command in AGGREGATE_SELF_PROTECTION_COMMANDS:
            with self.subTest(command=command):
                mutated = baseline.replace(f"{command}\n", "", 1)
                self.assertNotEqual(mutated, baseline)
                result = self.run_process(mutated)
                self.assertNotEqual(result.returncode, 0)
                self.assertIn(command, result.stderr)
                self.assertIn("found 0", result.stderr)

    def test_process_rejects_destructive_ratchet_block_deletion(self) -> None:
        text = registry_text(REPO_ROOT)
        header = 'if run_check guards "Destructive call-site per-file ratchet (#5071 T3-A4)"; then\n'
        before, separator, after = text.partition(header)
        self.assertTrue(separator)
        block, separator, after = after.partition("\nfi\n")
        self.assertTrue(separator)
        result = self.run_process(before + after)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn(EXPECTED_COMMANDS[4], result.stderr)
        self.assertIn("found 0", result.stderr)

    def test_process_rejects_each_destructive_ratchet_invocation_deletion(self) -> None:
        for command in EXPECTED_COMMANDS[4:7]:
            with self.subTest(command=command):
                result = self.run_process(self.fixture_text().replace(f"{command}\n", "", 1))
                self.assertNotEqual(result.returncode, 0)
                self.assertIn(command, result.stderr)
                self.assertIn("found 0", result.stderr)

    def test_comment_echo_and_indentation_do_not_count(self) -> None:
        command = EXPECTED_COMMANDS[0]
        decoys = (
            f"# {command}",
            f"echo '{command}'",
            f"  {command}",
        )
        for decoy in decoys:
            with self.subTest(decoy=decoy):
                mutated = self.fixture_text().replace(command, decoy, 1)
                errors = guard.check_text(mutated)
                self.assertTrue(any("found 0" in error for error in errors), errors)

    def test_duplicate_invocation_fails(self) -> None:
        for command in (*EXPECTED_COMMANDS[4:7], EXPECTED_COMMANDS[0]):
            errors = guard.check_text(self.fixture_text() + f"{command}\n")
            self.assertTrue(any("found 2" in error for error in errors), errors)

    def test_aggregate_repin_is_forbidden_even_as_a_decoy(self) -> None:
        baseline = self.fixture_text()
        variants = (
            baseline.replace(
                EXPECTED_COMMANDS[4],
                EXPECTED_COMMANDS[4].replace("--check", "--write-baseline") + "\n" + EXPECTED_COMMANDS[4],
                1,
            ),
            baseline + "# --write-baseline\n",
        )
        for mutated in variants:
            with self.subTest(mutated=mutated.splitlines()[-1]):
                errors = guard.check_text(mutated)
                self.assertTrue(any("must not contain" in error for error in errors), errors)

    def test_each_tested_gate_must_precede_its_unittest(self) -> None:
        pairs = ((0, 1), (2, 3), (4, 6), (7, 8))
        for gate_index, test_index in pairs:
            with self.subTest(gate=EXPECTED_COMMANDS[gate_index]):
                commands = list(EXPECTED_COMMANDS)
                commands[gate_index], commands[test_index] = (
                    commands[test_index],
                    commands[gate_index],
                )
                errors = guard.check_text("\n".join(commands))
                self.assertTrue(any("must run before" in error for error in errors), errors)

    def test_dirty_worktree_guard_must_immediately_follow_check(self) -> None:
        for gate, dirty in ((4, 5),):
            with self.subTest(gate=EXPECTED_COMMANDS[gate]):
                mutated = self.fixture_text().replace(
                    EXPECTED_COMMANDS[gate] + "\n" + EXPECTED_COMMANDS[dirty],
                    EXPECTED_COMMANDS[gate] + "\necho decoy\n" + EXPECTED_COMMANDS[dirty],
                    1,
                )
                errors = guard.check_text(mutated)
                self.assertTrue(any("must run immediately after" in error for error in errors), errors)

    def test_process_exit_code_maps_pass_and_failure(self) -> None:
        passing = self.run_process(self.fixture_text())
        self.assertEqual(passing.returncode, 0, passing.stderr)
        self.assertIn(
            f"{len(EXPECTED_COMMANDS)} exact aggregate invocations and 1 effective-execution assertions protected",
            passing.stdout,
        )

        command = EXPECTED_COMMANDS[3]
        failing = self.run_process(self.fixture_text().replace(f"{command}\n", "", 1))
        self.assertNotEqual(failing.returncode, 0)
        self.assertIn("found 0", failing.stderr)

    def module_wiring_errors(self, extra_ci_text: str, *extra_modules: str) -> list[str]:
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            (root / "scripts").mkdir()
            (root / "tests").mkdir()
            (root / "scripts/ci-script-checks.sh").write_text(
                self.fixture_text() + extra_ci_text, encoding="utf-8"
            )
            for module in ("test_fixture_wiring", *extra_modules):
                (root / "tests" / f"{module}.py").write_text(
                    "import unittest\n\n\nclass Fixture(unittest.TestCase):\n    pass\n",
                    encoding="utf-8",
                )
            return guard.check_test_module_wiring(root)

    def test_check_reads_each_registry_file_once_per_call(self) -> None:
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            checks = root / "scripts/ci/checks.d"
            checks.mkdir(parents=True)
            runner = root / "scripts/ci-script-checks.sh"
            first = checks / "0010-first.sh"
            second = checks / "0020-second.sh"
            registry = [runner, first, second]
            prefix, rest = self.fixture_text().split("scripts/", 1)
            runner.write_text(prefix, encoding="utf-8")
            first.write_text("scripts/" + rest + "# ", encoding="utf-8")
            (root / "scripts/check-ci-runner-hardening.sh").write_text(
                "\n\n".join(EXPECTED_HARDENING_SNIPPETS), encoding="utf-8"
            )
            (root / "tests").mkdir()
            for name in ("test_wired", "test_unwired"):
                (root / "tests" / f"{name}.py").write_text(
                    "import unittest\nclass Fixture(unittest.TestCase): pass\n", encoding="utf-8"
                )
            missing = "test module tests.test_unwired is not run by any CI entry point"
            for marker, expected in (("# ", [missing]), ("", [])):
                second.write_text(
                    '"$PYTHON" -m unittest tests.test_wired\n'
                    f'{marker}"$PYTHON" -m unittest tests.test_unwired\n',
                    encoding="utf-8",
                )
                with mock.patch.object(
                    Path, "read_text", autospec=True, side_effect=Path.read_text
                ) as read:
                    self.assertEqual(guard.check(root), expected)
                self.assertEqual(
                    [call.args[0] for call in read.call_args_list if call.args[0] in registry],
                    registry,
                )

    def test_unwired_test_module_fails(self) -> None:
        for extra in ("", '# "$PYTHON" -m unittest tests.test_fixture_wiring\n'):
            with self.subTest(extra=extra):
                errors = self.module_wiring_errors(extra)
                self.assertTrue(any("tests.test_fixture_wiring" in e for e in errors), errors)

    def test_wired_test_module_passes(self) -> None:
        for extra in (
            '"$PYTHON" -m unittest tests.test_fixture_wiring\n',
            '"$PYTHON" -m unittest tests/test_fixture_wiring.py\n',
        ):
            with self.subTest(extra=extra):
                self.assertEqual(self.module_wiring_errors(extra), [])

    def test_wired_test_module_is_skipped_without_reading(self) -> None:
        with mock.patch.object(Path, "read_text", autospec=True, side_effect=Path.read_text) as read:
            errors = self.module_wiring_errors(
                '"$PYTHON" -m unittest tests.test_fixture_wiring # tests/test_unwired_fixture.py\n',
                "test_unwired_fixture",
            )
        self.assertEqual(errors, ["test module tests.test_unwired_fixture is not run by any CI entry point"])
        self.assertEqual(
            [call.args[0].name for call in read.call_args_list if call.args[0].suffix == ".py"],
            ["test_unwired_fixture.py"],
        )


if __name__ == "__main__":
    unittest.main()
