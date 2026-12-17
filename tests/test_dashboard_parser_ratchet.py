from pathlib import Path
from subprocess import CompletedProcess
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch

from scripts.check_dashboard_parser_ratchet import increases, read_previous
from scripts.check_dashboard_response_contract import ContractError, GENERATED, ROOT, SOURCES, generate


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

    def generate_with_change(self, path, old, replacement):
        with TemporaryDirectory() as temporary:
            sandbox = Path(temporary)
            for name in (*SOURCES, "src/server/routes/campaigns.rs"):
                target = sandbox / name
                target.parent.mkdir(parents=True, exist_ok=True)
                source = (ROOT / name).read_text()
                if name == path:
                    self.assertEqual(source.count(old), 1)
                    source = source.replace(old, replacement)
                target.write_text(source)
            return generate(sandbox)

    def test_rust_only_field_rename_invalidates_the_dashboard_response_contract(self):
        canonical = (ROOT / GENERATED).read_text()
        self.assertEqual(generate(ROOT), canonical)
        stale = "    pub stale: CampaignStaleResponse,\n"
        old = "    pub limit: i64,"
        mutant = self.generate_with_change(
            "src/db/campaigns/dashboard_response.rs",
            stale + old,
            stale + '    #[serde(rename = "page_size")]\n' + old,
        )
        self.assertNotEqual(mutant, canonical)
        self.assertIn('"page_size": z.number()', mutant)
        self.assertNotIn('"limit": z.number()', mutant)

    def test_health_projection_rejects_providers_wire_name_type_and_skip_drift(self):
        path = "src/services/discord/health/snapshot.rs"
        field = "    providers: Vec<ProviderHealthSnapshot>,"
        for replacement in (
            '    #[serde(rename = "discord_providers")]\n' + field,
            field.replace("Vec<ProviderHealthSnapshot>", "Vec<String>"),
            "    #[serde(skip_serializing)]\n" + field,
            '    #[serde(skip_serializing_if = "Vec::is_empty")]\n' + field,
        ):
            with self.subTest(replacement=replacement), self.assertRaisesRegex(
                ContractError, r"DiscordHealthSnapshot.*providers"
            ):
                self.generate_with_change(path, field, replacement)

    def test_projections_validate_struct_serialization_names(self):
        for path, declaration, error in (
            ("src/services/discord/health/provider_probe.rs",
             "pub(super) struct ProviderHealthSnapshot {", "ProviderHealthSnapshot"),
            ("src/services/discord/health/snapshot.rs",
             "pub struct DiscordHealthSnapshot {", "DiscordHealthSnapshot"),
        ):
            with self.subTest(declaration=declaration), self.assertRaisesRegex(ContractError, error):
                self.generate_with_change(path, declaration, '#[serde(rename_all = "camelCase")]\n' + declaration)

    def test_nullable_fields_and_fully_absent_flattened_restart_fields_stay_distinct(self):
        schema = generate(ROOT)
        self.assertIn('"head_sha": z.string().nullable()', schema)
        wire = (ROOT / "dashboard/src/api/generated/runtime.ts").read_text()
        self.assertIn("session_key: string | null,", wire)
        self.assertIn("channel_id?: string | null,", wire)
        self.assertIn("restart_gate_local_tmux?: boolean,", wire)
        health = (ROOT / "dashboard/src/api/generated/server.ts").read_text()
        self.assertIn("latest_startup_doctor: JsonValue,", health)
        self.assertIn("delivery_record_rollout?: JsonValue,", health)
