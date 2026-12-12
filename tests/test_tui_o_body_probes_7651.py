import copy
import hashlib
import importlib.util
import json
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
SPEC = importlib.util.spec_from_file_location("census", ROOT / "scripts/check_tui_o_writer_census.py")
CENSUS = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(CENSUS)


class BodyProbeManifestTests(unittest.TestCase):
    def snapshot(self, data, evidence=None, identity=None):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            (root / "scripts").mkdir()
            raw = json.dumps(data).encode()
            (root / "scripts/tui_o_body_probes.json").write_bytes(raw)
            result = CENSUS.body_probe_snapshot(root, evidence, identity)
            self.assertEqual(result["census_hash"], hashlib.sha256(raw).hexdigest())
            return result

    def test_pending_is_computed_and_uses_the_authoritative_file(self):
        data = json.loads((ROOT / "scripts/tui_o_body_probes.json").read_text())
        self.assertFalse(self.snapshot(data)["coverage"])
        self.assertEqual(self.snapshot(data)["pending"], 0)
        self.assertTrue(self.snapshot(data)["instrumentation_complete"])
        complete = copy.deepcopy(data)
        for row in complete["probes"]:
            row["status"] = "VERIFIED"
        self.assertFalse(self.snapshot(complete)["coverage"])
        self.assertTrue(self.snapshot(complete)["instrumentation_complete"])
        complete["probes"][0]["status"] = "PENDING_0b1"
        self.assertFalse(self.snapshot(complete)["coverage"])
        self.assertFalse(self.snapshot(complete)["instrumentation_complete"])

        fixture = json.loads((ROOT / "tests/fixtures/legacy_body_census_evidence.json").read_text())
        base = copy.deepcopy(data)
        linked = {**base, **{group: [row for row in base[group] if row["verified_by"]]
                             for group in ("probes", "transport_probes", "claim_probes")}}
        names = {name for group in ("probes", "transport_probes", "claim_probes")
                 for row in linked[group] for name in row["verified_by"]}
        def edit(target, edits):
            for path, value in edits:
                keys = path.lstrip("/").split("/")
                for key in keys[:-1]:
                    target = target[int(key)] if isinstance(target, list) else target[key]
                key = int(keys[-1]) if isinstance(target, list) else keys[-1]
                target[key] = value
        identity = dict(fixture["identity"], required_test_ids=sorted(names),
                        binary_sha256=fixture["binary_sha256"])
        for case in fixture["cases"]:
            for source, independent in ((base, False), (linked, True)):
                with self.subTest(case=case["name"], independent=independent):
                    current = copy.deepcopy(source)
                    edit(current, case["manifest_edits"])
                    digest = hashlib.sha256(json.dumps(current).encode()).hexdigest()
                    proof = dict(schema_version=1, policy_version=1, **fixture["identity"],
                                 census_hash=digest,
                                 binary_sha256=fixture["binary_sha256"], required_test_ids=sorted(names),
                                 tests=[dict(id=name, executed=1, failed=0, skipped=0,
                                             binary_sha256=fixture["binary_sha256"]) for name in sorted(names)])
                    edit(proof, case["edits"])
                    proof = None if case["missing"] else proof
                    if independent:
                        self.assertEqual(CENSUS._evidence_linked(current, digest, proof, identity), case["linked"])
                    else:
                        result = self.snapshot(current, proof, identity)
                        self.assertFalse(result["coverage"])
                        self.assertFalse(result.get("evidence_linked", False))

    def test_empty_missing_duplicate_and_unknown_states_fail_closed(self):
        self.assertFalse(self.snapshot({"schema_version": 1, "probes": []})["coverage"])
        data = json.loads((ROOT / "scripts/tui_o_body_probes.json").read_text())
        for row in data["probes"]:
            row["status"] = "VERIFIED"
        for mutate in [
            lambda value: value.update(schema_version=True),
            lambda value: value["probes"].pop(),
            lambda value: value["probes"].append(value["probes"][0]),
            lambda value: value["probes"][0].update(status="READY_MAYBE"),
        ]:
            invalid = copy.deepcopy(data)
            mutate(invalid)
            state = self.snapshot(invalid)
            self.assertFalse(state["coverage"])
            self.assertTrue(state["error"])

        for index in range(3):
            invalid = copy.deepcopy(data)
            invalid["claim_probes"][index]["unexpected"] = "unreviewed"
            state = self.snapshot(invalid)
            self.assertFalse(state["coverage"], index)
            self.assertTrue(state["error"], index)

    def test_rust_expected_probe_rows_matches_the_census_total(self):
        import re
        source = (ROOT / "src/services/legacy_body_census/manifest.rs").read_text()
        expected = int(re.search(r"EXPECTED_PROBE_ROWS: usize = ([0-9]+);", source)[1])
        snapshot = CENSUS.body_probe_snapshot(ROOT)
        self.assertIsNone(snapshot["error"])
        manifest = json.loads((ROOT / "scripts/tui_o_body_probes.json").read_text())
        self.assertEqual(expected, len(manifest["probes"]))

    def test_w02_fallback_post_is_body_and_only_rollover_seed_is_nonbody(self):
        data = json.loads((ROOT / "scripts/tui_o_body_probes.json").read_text())
        prefix = "tmux_watcher/streaming_status_tick.rs:update_streaming_status_tick:"
        rows = {row["id"].removeprefix(prefix): row for row in data["probes"]
                if row["id"].startswith(prefix)}
        self.assertEqual(rows["send_channel_message*:2"]["classification"], "BODY_CAPABLE")
        self.assertEqual(rows["edit_channel_message*:3"]["classification"], "BODY_CAPABLE")
        self.assertEqual(rows["send_channel_message*:1"]["classification"], "NONBODY")


if __name__ == "__main__":
    unittest.main()
