from pathlib import Path
from subprocess import CompletedProcess
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch

from scripts.check_dashboard_parser_ratchet import increases, read_previous
from scripts.check_dashboard_response_contract import GENERATED, ROOT, SOURCES, generate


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

    def test_rust_only_field_rename_invalidates_the_dashboard_response_contract(self):
        canonical = (ROOT / GENERATED).read_text()
        self.assertEqual(generate(ROOT), canonical)
        health = "src/server/routes/health_api/dashboard_response.rs"
        with TemporaryDirectory() as temporary:
            sandbox = Path(temporary)
            for name in (*SOURCES, "src/server/routes/campaigns.rs"):
                target = sandbox / name
                target.parent.mkdir(parents=True, exist_ok=True)
                source = (ROOT / name).read_text()
                if name == health:
                    old = "    pub(super) fully_recovered: bool,"
                    self.assertEqual(source.count(old), 1)
                    source = source.replace(
                        old,
                        '    #[serde(rename = "recovery_complete")]\n' + old,
                    )
                target.write_text(source)
            mutant = generate(sandbox)
            self.assertNotEqual(mutant, canonical)
            self.assertIn('"recovery_complete": z.boolean()', mutant)
            self.assertNotIn('"fully_recovered": z.boolean()', mutant)

    def test_nullable_fields_and_fully_absent_flattened_restart_fields_stay_distinct(self):
        schema = generate(ROOT)
        self.assertIn('"session_key": z.string().nullable()', schema)
        self.assertIn('"channel_id": z.string().nullable()', schema)
        self.assertIn('...sessionRestartGateSchema.partial().shape', schema)
        self.assertIn('"latest_startup_doctor": z.json()', schema)
        self.assertIn('"delivery_record_rollout": z.json().optional()', schema)
