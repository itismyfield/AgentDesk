import importlib.util
from pathlib import Path
import unittest


SCRIPT = Path(__file__).resolve().parents[1] / "launchd-migrated/token-daily-report.py"
spec = importlib.util.spec_from_file_location("token_daily_report", SCRIPT)
report = importlib.util.module_from_spec(spec)
spec.loader.exec_module(report)


class TokenDailyReportTests(unittest.TestCase):
    def test_weekly_resets_compare_snapshots_of_the_same_account(self):
        snapshots = [
            {"epoch": 1800, "accounts": [
                {"n": 1, "label": "#1", "d7": 70},
                {"n": 2, "label": "#2", "d7": 20},
            ]},
            {"epoch": 3600, "accounts": [
                {"n": 2, "label": "#2", "d7": 21},
                {"n": 1, "label": "#1", "d7": 71},
            ]},
        ]
        self.assertEqual(report.detect_resets_from_snapshots(snapshots), [])

        legacy_snapshot = {"epoch": 0, "accounts": [
            {"n": 1, "email": "first@example.invalid", "d7": 90},
            {"n": 2, "email": "second@example.invalid", "d7": 19},
        ]}
        resets = report.detect_resets_from_snapshots([legacy_snapshot, *snapshots])
        self.assertEqual(
            [(r["who"], r["bucket"], r["from_pct"], r["to_pct"]) for r in resets],
            [("#1", "7d", 90, 70)],
        )
