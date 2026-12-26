"""CLI-boundary tests for the D4-B acceptance manifest gate.

Each negative takes a complete synthetic manifest and results set and applies one regression the
gate must see: a deleted required row, a missing slow or case result, a TIMEOUT reported as a kill,
or a blocked row with passing results.
"""

from __future__ import annotations

import importlib.util
import json
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

from scripts.check_hosted_s3_d4b_manifest import structure_errors

ROOT = Path(__file__).resolve().parents[1]
SCRIPT = ROOT / "scripts/check_hosted_s3_d4b_manifest.py"
MANIFEST = ROOT / "scripts/hosted_s3_d4b_manifest.json"
TEST = "a::b::t_pg"
# The committed required rosters; a deliberate roster change edits these in the same review.
REQUIRED_CASES = {"H6-6b"}
REQUIRED_MUTANTS = {"ordinary_writer_joins_registry"}
_SPEC = importlib.util.spec_from_file_location("check_hosted_s3_d4b_manifest", SCRIPT)
GATE = importlib.util.module_from_spec(_SPEC)
_SPEC.loader.exec_module(GATE)


def complete() -> dict:
    case = lambda cid, profile, piece: {
        "id": cid, "profile": profile, "piece": piece, "status": "implemented", "tests": [TEST]
    }
    return {
        "required_cases": ["N", "S", "A"],
        "required_mutants": ["m_now", "m_slow"],
        "cases": [case("N", "now", 1), case("S", "slow", 5), case("A", "after", 6)],
        "mutants": [{"name": "m_now", "cases": ["N"]}, {"name": "m_slow", "cases": ["S"]}],
    }


def passing() -> dict:
    return {
        "cases": {"N": "PASS", "S": "PASS", "A": "PASS"},
        "mutants": {"m_now": "KILLED", "m_slow": "KILLED"},
    }


class ManifestGateTests(unittest.TestCase):
    linux_inventory: Path | None = None

    @classmethod
    def committed_inventory(cls) -> Path:
        if cls.linux_inventory is None:
            temp = tempfile.TemporaryDirectory()
            cls.addClassCleanup(temp.cleanup)
            path = Path(temp.name) / "linux_inventory.txt"
            path.write_text("".join(f"{test}\n" for test in sorted(GATE.linux_lib_tests(ROOT))))
            cls.linux_inventory = path
        return cls.linux_inventory

    def setUp(self) -> None:
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.dir = Path(temp.name)
        (self.dir / "inventory.txt").write_text(f"# generated\n{TEST}\n")

    def run_gate(self, manifest: dict, results: dict | None, require: str = "full") -> tuple[int, str]:
        (self.dir / "manifest.json").write_text(json.dumps(manifest))
        args = [sys.executable, str(SCRIPT), "--manifest", str(self.dir / "manifest.json"),
                "--inventory", str(self.dir / "inventory.txt")]
        if results is None:
            args.append("--structure-only")
        else:
            (self.dir / "results.json").write_text(json.dumps(results))
            args += ["--require", require, "--results", str(self.dir / "results.json")]
        done = subprocess.run(args, capture_output=True, text=True, check=False)
        return done.returncode, done.stdout + done.stderr

    def test_complete_evidence_passes_now_and_full(self) -> None:
        for require in ("now", "full"):
            self.assertEqual(self.run_gate(complete(), passing(), require)[0], 0, require)

    def test_deleted_required_row_fails(self) -> None:
        manifest = complete()
        manifest["cases"] = [case for case in manifest["cases"] if case["id"] != "S"]
        rc, out = self.run_gate(manifest, None)
        self.assertEqual(rc, 1)
        self.assertIn("required case S has no row", out)

    def test_missing_slow_result_fails_full_only(self) -> None:
        results = passing()
        del results["cases"]["S"]
        rc, out = self.run_gate(complete(), results)
        self.assertEqual(rc, 1)
        self.assertIn("S: result missing", out)
        self.assertEqual(self.run_gate(complete(), results, "now")[0], 0)

    def test_missing_case_result_fails_now_and_full(self) -> None:
        results = passing()
        del results["cases"]["N"]
        for require in ("now", "full"):
            self.assertEqual(self.run_gate(complete(), results, require)[0], 1, require)

    def test_timeout_is_not_a_kill(self) -> None:
        results = passing()
        results["mutants"]["m_now"] = "TIMEOUT"
        rc, out = self.run_gate(complete(), results)
        self.assertEqual(rc, 1)
        self.assertIn("mutant m_now: TIMEOUT", out)

    def test_blocked_row_fails_full_even_with_passing_results(self) -> None:
        manifest = complete()
        manifest["cases"][2]["status"] = "blocked:feature"
        rc, out = self.run_gate(manifest, passing())
        self.assertEqual(rc, 1)
        self.assertIn("A: blocked:feature", out)
        self.assertEqual(self.run_gate(manifest, passing(), "now")[0], 0)

    def test_implemented_test_must_be_registered(self) -> None:
        manifest = complete()
        manifest["cases"][0]["tests"] = ["a::b::unregistered_pg"]
        self.assertEqual(self.run_gate(manifest, None)[0], 1)

    def test_empty_or_repeated_roster_fails(self) -> None:
        empty = complete()
        empty["required_cases"] = []
        rc, out = self.run_gate(empty, None)
        self.assertEqual(rc, 1)
        self.assertIn("required_cases is empty", out)
        repeated = complete()
        repeated["required_mutants"].append("m_now")
        rc, out = self.run_gate(repeated, None)
        self.assertEqual(rc, 1)
        self.assertIn("required_mutants lists m_now twice", out)
        for key in ("required_cases", "required_mutants"):
            with self.subTest(key=key):
                mapped = complete()
                mapped[key] = dict.fromkeys(mapped[key], 1)
                rc, out = self.run_gate(mapped, None)
                self.assertEqual(rc, 1)
                self.assertIn(f"{key} must be an array", out)

    def test_sorted_roster_duplicates_without_count_calls(self) -> None:
        class Roster(list):
            count_calls = 0

            def count(self, name):
                self.count_calls += 1
                return super().count(name)

        manifest = complete()
        cases = Roster(["S", "A", "S", "N", "A", "S"])
        mutants = Roster(["m_slow", "m_now", "m_slow", "m_now", "m_now"])
        manifest.update(required_cases=cases, required_mutants=mutants)
        self.assertEqual(structure_errors(manifest, {TEST}), [
            "required_cases lists A twice",
            "required_cases lists S twice",
            "required_mutants lists m_now twice",
            "required_mutants lists m_slow twice",
        ])
        self.assertEqual((cases.count_calls, mutants.count_calls), (0, 0))

    def test_require_without_results_accepts_nothing(self) -> None:
        (self.dir / "manifest.json").write_text(json.dumps(complete()))
        base = [sys.executable, str(SCRIPT), "--manifest", str(self.dir / "manifest.json"),
                "--inventory", str(self.dir / "inventory.txt")]
        for require in ("now", "full"):
            done = subprocess.run(base + ["--require", require], capture_output=True, check=False)
            self.assertNotEqual(done.returncode, 0, require)
        done = subprocess.run(base + ["--structure-only"], capture_output=True, check=False)
        self.assertEqual(done.returncode, 0)

    def test_structure_only_refuses_results(self) -> None:
        (self.dir / "manifest.json").write_text(json.dumps(complete()))
        (self.dir / "results.json").write_text(json.dumps(passing()))
        args = [sys.executable, str(SCRIPT), "--manifest", str(self.dir / "manifest.json"),
                "--inventory", str(self.dir / "inventory.txt"), "--structure-only",
                "--results", str(self.dir / "results.json")]
        done = subprocess.run(args, capture_output=True, text=True, check=False)
        self.assertNotEqual(done.returncode, 0)
        self.assertIn("--structure-only takes no --results", done.stderr)

    def test_mutant_on_a_required_now_case_counts_for_now(self) -> None:
        manifest = complete()
        manifest["mutants"][0]["cases"] = ["N", "S"]
        results = passing()
        del results["mutants"]["m_now"]
        rc, out = self.run_gate(manifest, results, "now")
        self.assertEqual(rc, 1)
        self.assertIn("mutant m_now: missing", out)

    def test_committed_required_rosters_are_pinned(self) -> None:
        manifest = json.loads(MANIFEST.read_text())
        self.assertEqual(sorted(manifest["required_cases"]), sorted(REQUIRED_CASES))
        self.assertEqual(sorted(manifest["required_mutants"]), sorted(REQUIRED_MUTANTS))

    def run_committed(self, cases: dict, mutants: dict, require: str) -> tuple[int, str]:
        (self.dir / "r.json").write_text(json.dumps({"cases": cases, "mutants": mutants}))
        args = [sys.executable, str(SCRIPT), "--inventory", str(self.committed_inventory()),
                "--require", require, "--results", str(self.dir / "r.json")]
        done = subprocess.run(args, capture_output=True, text=True, check=False)
        return done.returncode, done.stdout

    def test_committed_manifest_is_well_formed_and_complete_only_with_every_result(self) -> None:
        manifest = json.loads(MANIFEST.read_text())
        args = [sys.executable, str(SCRIPT), "--inventory", str(self.committed_inventory())]
        done = subprocess.run(args + ["--structure-only"], capture_output=True, check=False)
        self.assertEqual(done.returncode, 0)
        self.assertFalse([row for row in manifest["cases"] if row["status"] != "implemented"])
        cases = {cid: "PASS" for cid in manifest["required_cases"]}
        mutants = {name: "KILLED" for name in manifest["required_mutants"]}
        self.assertEqual(self.run_committed(cases, mutants, "full")[0], 0)
        for name in ("ordinary_writer_joins_registry",):
            for got in (None, "SURVIVED", "TIMEOUT"):
                broken = {k: v for k, v in mutants.items() if k != name}
                if got:
                    broken[name] = got
                rc, out = self.run_committed(cases, broken, "full")
                self.assertEqual(rc, 1, f"{name} {got}")
                self.assertIn(f"mutant {name}: {got or 'missing'}", out)

    def test_committed_manifest_walks_linux_lib_sources_once(self) -> None:
        cached = self.linux_inventory is not None
        with mock.patch.object(GATE, "linux_lib_tests", wraps=GATE.linux_lib_tests) as walk, \
                mock.patch.object(subprocess, "run", wraps=subprocess.run) as run:
            self.test_committed_manifest_is_well_formed_and_complete_only_with_every_result()
        self.assertEqual(walk.call_count, 0 if cached else 1)
        inventory = self.committed_inventory()
        self.assertEqual(run.call_count, 5)
        for call in run.call_args_list:
            argv = call.args[0]
            self.assertEqual(argv[argv.index("--inventory") + 1], str(inventory))


if __name__ == "__main__":
    unittest.main()
