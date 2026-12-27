from __future__ import annotations

import importlib.util
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[1]
SCRIPT = ROOT / "scripts/check_durable_frontier_writer_call_sites.py"
SPEC = importlib.util.spec_from_file_location("durable_frontier_writer_guard", SCRIPT)
guard = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(guard)
INTAKE_SCRIPT = ROOT / "scripts/check_intake_outbox_done_writer_call_sites.py"
INTAKE_SPEC = importlib.util.spec_from_file_location(
    "intake_outbox_done_writer_guard_for_skip_tests", INTAKE_SCRIPT
)
intake_guard = importlib.util.module_from_spec(INTAKE_SPEC)
INTAKE_SPEC.loader.exec_module(intake_guard)


def write(root: Path, rel: str, body: str) -> None:
    path = root / rel
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(body, encoding="utf-8")


class DiscriminationTests(unittest.TestCase):
    def run_both_skip_gates(
        self, root: Path, pinned: frozenset[str] | set[str]
    ) -> tuple[tuple[bool, str], tuple[bool, str]]:
        zero = {symbol: {} for symbol in guard.EXPECTED_CALL_SITES}
        with patch.object(guard, "EXPECTED_CALL_SITES", zero):
            return (
                guard.check(root, pinned_test_only_files=pinned),
                intake_guard.check(root, {}, pinned_test_only_files=pinned),
            )

    def test_test_only_writers_do_not_move_counts_but_production_writers_fail(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        root = Path(temp.name)
        write(root, "src/main.rs", "fn main() {}\n")
        body = (
            "fn probe() { crate::record_merged_alias(); "
            "crate::db::intake_outbox::mark_done(); }\n"
        )
        write(root, "src/hidden_tests.rs", body)
        for ok, message in self.run_both_skip_gates(root, frozenset()):
            self.assertTrue(ok, message)
        write(root, "src/production.rs", body)
        for ok, message in self.run_both_skip_gates(root, frozenset()):
            self.assertFalse(ok, message)
            self.assertIn("UNLISTED", message)
