"""Unit tests for the post-deploy relay continuity smoke wrapper."""

from __future__ import annotations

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
                smoke.load_channel_id_from_config(path, "claude-hc"),
                "222",
            )
            self.assertEqual(
                smoke.load_channel_id_from_config(path, "codex-hc"),
                "555",
            )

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


class DriverReportValidation(unittest.TestCase):
    def report(self):
        session = {"provider": "claude", "session_id": "session", "address": "term", "adk_op": "op"}
        return {
            "cell": "claude-hc", "channel_id": "222", "real_provider_contacted": True,
            "totals": {"pass": 2, "fail": 0, "skipped": 0},
            "scenarios": [
                {"id": scenario, "agent_mode": "real_live", "real_provider_contacted": True,
                 "status": "pass", "relay_count": 2, "post_scenario_idle": {"status": "idle"},
                 "restart_incarnations": [{"before": "boot-1", "after": "boot-2"}],
                 "session_continuity": {"channel_id": "222", "before": session.copy(), "after": session.copy()}}
                for scenario in ("E-9", "E-19")
            ],
        }

    def test_restart_requires_the_same_session_and_a_new_boot(self):
        for scenario in ("E-9", "E-19"):
            for field in ("session_id", "address", "adk_op", "boot"):
                with self.subTest(scenario=scenario, field=field):
                    report = self.report()
                    proof = next(row for row in report["scenarios"] if row["id"] == scenario)
                    if field == "boot":
                        proof["restart_incarnations"][0]["after"] = "boot-1"
                        self.assertIn(f"{scenario}: dcserver boot incarnation unchanged", smoke.validate_driver_report(report))
                    else:
                        continuity = proof["session_continuity"]
                        continuity["after"][field] = "other"
                        reason = f"{scenario}: native session changed or missing"
                        self.assertIn(reason, smoke.validate_driver_report(report))
                        for point in ("before", "after"):
                            del continuity[point][field]
                        self.assertIn(reason, smoke.validate_driver_report(report))

    def test_driver_report_requires_e9_and_e19_evidence(self):
        self.assertEqual(smoke.validate_driver_report(self.report()), [])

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

        self.assertIn("E-19: hc restart continuity evidence missing", violations)


if __name__ == "__main__":
    unittest.main()
