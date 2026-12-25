"""Unit tests for the post-deploy relay continuity smoke wrapper."""

from __future__ import annotations

import copy
import sys
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(ROOT / "scripts" / "e2e"))

import post_deploy_relay_continuity as smoke  # noqa: E402


class ConfigResolution(unittest.TestCase):
    def test_load_channel_id_from_agentdesk_yaml_shape(self):
        yaml = """
agents:
  - id: adk-claude-tui-e2e
    channels:
      claude: {id: "222"}
  - id: adk-codex-tui-e2e
    channels:
      codex: {id: "555"}
"""
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "fixture.yaml"
            path.write_text(yaml, encoding="utf-8")

            self.assertEqual(
                smoke.load_channel_id_from_config(path, "claude-herdr"),
                "222",
            )
            self.assertEqual(
                smoke.load_channel_id_from_config(path, "codex-herdr"),
                "555",
            )

    def test_herdr_mapping_uses_exact_cell_channel_and_one_snapshot(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "fixture.yaml"
            config = "agents: [{id: adk-claude-tui-e2e, channels: {claude: {id: '222'}}}]\n"
            for mapping in ("{222: local}", "{'222': local}"):
                path.write_text(config + "session_hosts: {herdr: {channels: " + mapping + "}}")
                self.assertTrue(smoke.channel_is_herdr(path, "claude-herdr", "222"))
            path.write_text(config + "session_hosts: {herdr: {endpoints: {local: {}}, channels: {333: local}}}")
            self.assertFalse(smoke.channel_is_herdr(path, "claude-herdr", "222"))
            with self.assertRaises(smoke.SmokeConfigError):
                smoke.channel_is_herdr(path, "claude-herdr", "333")
            path.write_text(config + "session_hosts: {herdr: {channels: []}}")
            with self.assertRaises(smoke.SmokeConfigError):
                smoke.channel_is_herdr(path, "claude-herdr", "222")

    def test_default_never_masks_an_invalid_or_ambiguous_explicit_binding(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "fixture.yaml"
            config = "agents: [{id: adk-claude-tui-e2e, channels: {claude: {id: '222'}}}]\n"
            config += "session_hosts: {herdr: {default_endpoint: fallback, channels: %s}}"
            for mapping in ("{222: null}", "{222: primary, '222': primary}", "{'0222': primary}", "[]"):
                path.write_text(config % mapping)
                with self.subTest(mapping=mapping), self.assertRaises(ValueError):
                    smoke.cell_herdr_endpoint(path, "claude-herdr", "222")
            path.write_text(config % "{222: primary}")
            self.assertEqual(smoke.cell_herdr_endpoint(path, "claude-herdr", "222"), "primary")

    def test_strict_self_check_requires_restart_boundary(self):
        with tempfile.TemporaryDirectory() as tmp:
            config = Path(tmp) / "fixture.yaml"
            config.write_text(
                """
agents:
  - id: adk-claude-tui-e2e
    channels:
      claude: {id: "222"}
""",
                encoding="utf-8",
            )
            args = smoke.parse_args(
                [
                    "--self-check",
                    "--strict-live",
                    "--config",
                    str(config),
                    "--scenarios",
                    str(ROOT / "tests" / "e2e" / "tui_relay" / "scenarios"),
                ]
            )

            report = smoke.run_self_check(args, strict_live=True)

        self.assertFalse(report["ok"])
        restart_check = next(
            check for check in report["checks"] if check["name"] == "restart_boundary"
        )
        self.assertFalse(restart_check["ok"])
        self.assertTrue(restart_check["fatal"])

    def test_filter_must_include_required_restart_scenarios(self):
        args = smoke.parse_args(["--filter", "E-9"])

        with self.assertRaises(smoke.SmokeConfigError):
            smoke.required_scenario_ids(args)

    def test_self_check_rejects_deploy_command_and_restart_script_together(self):
        args = smoke.parse_args(
            [
                "--channel-id",
                "222",
                "--deploy-command",
                "scripts/deploy-release.sh --skip-review",
                "--restart-script",
                "/tmp/restart-release.sh",
            ]
        )

        report = smoke.run_self_check(args, strict_live=True)

        self.assertFalse(report["ok"])
        exclusive = next(
            check
            for check in report["checks"]
            if check["name"] == "restart_boundary_exclusive"
        )
        self.assertFalse(exclusive["ok"])
        self.assertTrue(exclusive["fatal"])


class FixtureValidation(unittest.TestCase):
    def test_builtin_pass_fixture_has_no_violations(self):
        evidence = smoke._load_fixture("pass")  # noqa: SLF001

        self.assertEqual(smoke.validate_fixture_evidence(evidence), [])

    def test_restart_evidence_refuses_missing_or_changed_pane_and_nonce(self):
        for field, value in (("pane_id", None), ("pane_id", "replacement"),
                             ("nonce", ""), ("nonce", "another-execution")):
            with self.subTest(field=field, value=value):
                evidence = smoke._load_fixture("pass")
                evidence["herdr_restart_continuity"]["after"]["row"][field] = value
                self.assertTrue(smoke.validate_fixture_evidence(evidence))

    def test_restart_evidence_ignores_node_aggregate_and_refuses_unpublished_target_or_unchanged_boot(self):
        evidence = smoke._load_fixture("pass")
        evidence["herdr_restart_continuity"]["after"]["herdr"]["reconnect"] = {
            "channels": 9, "published": 1, "pending": 3, "unknown": 2, "withheld": 3,
        }
        self.assertEqual(smoke.validate_fixture_evidence(evidence), [])
        for field, value in (("state", "pending"), ("input_hold", {"recorded_at": "now"}),
                             ("pane", "unknown"), ("channel", "999"), ("provider", "codex")):
            with self.subTest(field=field):
                evidence = smoke._load_fixture("pass")
                evidence["herdr_restart_continuity"]["after"]["row"][field] = value
                self.assertTrue(smoke.validate_fixture_evidence(evidence))
        evidence = smoke._load_fixture("pass")
        evidence["herdr_restart_continuity"]["after"]["server_values"]["boot_incarnation"] = "boot-1"
        self.assertIn("dcserver boot incarnation unchanged", smoke.validate_fixture_evidence(evidence))

    def test_restart_evidence_refuses_bad_http_or_missing_foreign_or_changed_endpoint(self):
        for location in ("before", "after"):
            for field, value in (("http_status", 503), ("http_status", None),
                                 ("herdr", {}), ("herdr", {"admission": "open", "configured_channels": ["222"],
                                     "channel_endpoints": {"222": "foreign"},
                                     "endpoints": {"foreign": {"local": False}}}),
                                 ("herdr", {"admission": "open", "configured_channels": ["222"],
                                     "channel_endpoints": {"222": "different"},
                                     "endpoints": {"different": {"local": True}}})):
                with self.subTest(location=location, field=field, value=value):
                    evidence = smoke._load_fixture("pass")
                    evidence["herdr_restart_continuity"][location][field] = value
                    self.assertTrue(smoke.validate_fixture_evidence(evidence))

    def test_relay_missing_fixture_distinguishes_local_output_from_discord_gap(self):
        evidence = smoke._load_fixture("relay-missing")  # noqa: SLF001

        violations = smoke.validate_fixture_evidence(evidence)

        self.assertIn(
            "local output exists after restart but Discord post-restart marker is missing",
            violations,
        )

    def test_bad_state_fixture_reports_known_relay_bad_states(self):
        evidence = smoke._load_fixture("bad-state")  # noqa: SLF001

        violations = smoke.validate_fixture_evidence(evidence)

        self.assertTrue(
            any("relay_health.delivery_active=true" in violation for violation in violations),
            violations,
        )
        self.assertTrue(
            any("relay_stall_state=tmux_alive_relay_dead" in violation for violation in violations),
            violations,
        )
        self.assertTrue(
            any("stale_thread_proof=true" in violation for violation in violations),
            violations,
        )


class DriverReportValidation(unittest.TestCase):
    def test_driver_report_requires_e9_and_e19_evidence(self):
        report = {
            "cell": "claude-herdr",
            "channel_id": "222",
            "real_provider_contacted": True,
            "totals": {"pass": 2, "fail": 0, "skipped": 0},
            "scenarios": [
                {
                    "id": "E-9",
                    "agent_mode": "real_live",
                    "real_provider_contacted": True,
                    "status": "pass",
                    "relay_count": 2,
                    "post_scenario_idle": {"status": "idle"},
                    "herdr_restart_continuity": copy.deepcopy(smoke._FIXTURE_PASS["herdr_restart_continuity"]),
                },
                {
                    "id": "E-19",
                    "agent_mode": "real_live",
                    "real_provider_contacted": True,
                    "status": "pass",
                    "post_scenario_idle": {"status": "idle"},
                    "herdr_restart_continuity": copy.deepcopy(smoke._FIXTURE_PASS["herdr_restart_continuity"]),
                },
            ],
        }

        self.assertEqual(smoke.validate_driver_report(report), [])

    def test_driver_report_fails_when_e19_lacks_session_preservation(self):
        report = {
            "real_provider_contacted": True,
            "totals": {"pass": 2, "fail": 0, "skipped": 0},
            "scenarios": [
                {
                    "id": "E-9",
                    "agent_mode": "real_live",
                    "real_provider_contacted": True,
                    "status": "pass",
                    "relay_count": 2,
                    "post_scenario_idle": {"status": "idle"},
                },
                {
                    "id": "E-19",
                    "agent_mode": "real_live",
                    "real_provider_contacted": True,
                    "status": "pass",
                    "post_scenario_idle": {"status": "idle"},
                },
            ],
        }

        violations = smoke.validate_driver_report(report)

        self.assertIn("E-19: Herdr restart continuity evidence missing", violations)


if __name__ == "__main__":
    unittest.main()
