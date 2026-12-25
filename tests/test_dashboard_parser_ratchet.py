from subprocess import CompletedProcess
import unittest
from unittest.mock import patch

from scripts.check_dashboard_parser_ratchet import increases, read_previous


class DashboardParserRatchetTests(unittest.TestCase):
    def test_accepts_a_reduction_or_deleted_file(self):
        old = {"files": {"a.ts": 2, "b.ts": 1}, "total": 3}
        new = {"files": {"a.ts": 1}, "total": 1}
        self.assertEqual(increases(old, new), [])

    def test_does_not_trade_reductions_for_new_parserless_calls(self):
        old = {"files": {"a.ts": 1, "b.ts": 4}, "total": 5}
        new = {"files": {"a.ts": 2, "c.ts": 1}, "total": 3}
        self.assertEqual(increases(old, new), ["a.ts: 1 -> 2", "c.ts: 0 -> 1"])

    def test_rejects_an_inconsistent_total(self):
        with self.assertRaises(ValueError):
            increases({"files": {}, "total": 0}, {"files": {"a.ts": 2}, "total": 1})

    def test_migrates_the_base_refs_typescript_baseline_without_increasing_it(self):
        with patch("scripts.check_dashboard_parser_ratchet.read_git", side_effect=[
            CompletedProcess([], 128, "", "missing JSON"),
            CompletedProcess([], 0, 'const unparsedRequestBaseline = {files: {"a.ts": 2,}, total: 2,};'),
        ]):
            base = read_previous("main")
        self.assertEqual(increases(base, {"files": {"a.ts": 3}, "total": 3}), ["a.ts: 2 -> 3"])
