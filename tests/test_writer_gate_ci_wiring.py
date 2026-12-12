"""Discrimination tests for the external writer-gate wiring checker (#5308)."""

from __future__ import annotations

import importlib.util
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

from scripts.ci.script_check_registry import registry_text


REPO_ROOT = Path(__file__).resolve().parents[1]
SCRIPT = REPO_ROOT / "scripts/check_writer_gate_ci_wiring.py"
SPEC = importlib.util.spec_from_file_location("writer_gate_ci_wiring", SCRIPT)
guard = importlib.util.module_from_spec(SPEC)
sys.modules[SPEC.name] = guard
SPEC.loader.exec_module(guard)

EXPECTED_COMMANDS = (
    '"$PYTHON" scripts/check_delivery_journal_raw_writer.py',
    '"$PYTHON" scripts/check_durable_frontier_writer_call_sites.py',
    '"$PYTHON" -m unittest tests.test_durable_frontier_writer_call_sites',
    '"$PYTHON" scripts/check_intake_outbox_done_writer_call_sites.py',
    '"$PYTHON" -m unittest tests.test_intake_outbox_done_writer_call_sites',
    '"$PYTHON" scripts/check_destructive_call_site_ratchet.py --check',
    "git diff --exit-code HEAD -- scripts/destructive_call_site_baseline.json",
    '"$PYTHON" -m unittest tests.test_destructive_call_site_ratchet',
    '"$PYTHON" scripts/check_config_snapshot_readers.py',
    '"$PYTHON" -m unittest tests.test_config_snapshot_readers',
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
        header = 'if run_check census "Destructive call-site per-file ratchet (#5071 T3-A4)"; then\n'
        before, separator, after = text.partition(header)
        self.assertTrue(separator)
        block, separator, after = after.partition("\nfi\n")
        self.assertTrue(separator)
        result = self.run_process(before + after)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn(EXPECTED_COMMANDS[5], result.stderr)
        self.assertIn("found 0", result.stderr)

    def test_process_rejects_each_destructive_ratchet_invocation_deletion(self) -> None:
        for command in EXPECTED_COMMANDS[5:8]:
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
        for command in (*EXPECTED_COMMANDS[5:8], EXPECTED_COMMANDS[1]):
            errors = guard.check_text(self.fixture_text() + f"{command}\n")
            self.assertTrue(any("found 2" in error for error in errors), errors)

    def test_aggregate_repin_is_forbidden_even_as_a_decoy(self) -> None:
        baseline = self.fixture_text()
        variants = (
            baseline.replace(
                EXPECTED_COMMANDS[5],
                EXPECTED_COMMANDS[5].replace("--check", "--write-baseline") + "\n" + EXPECTED_COMMANDS[5],
                1,
            ),
            baseline + "# --write-baseline\n",
        )
        for mutated in variants:
            with self.subTest(mutated=mutated.splitlines()[-1]):
                errors = guard.check_text(mutated)
                self.assertTrue(any("must not contain" in error for error in errors), errors)

    def test_each_tested_gate_must_precede_its_unittest(self) -> None:
        pairs = ((1, 2), (3, 4), (5, 7), (8, 9))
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
        for gate, dirty in ((5, 6),):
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
            "12 exact aggregate invocations and 1 effective-execution assertions protected",
            passing.stdout,
        )

        command = EXPECTED_COMMANDS[4]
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
