from argparse import Namespace
from pathlib import Path
import sys
import unittest
from unittest.mock import Mock, patch

import yaml

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import run_tui_relay as driver
from tui_relay import assertions

RUN = "offline-c5"


class ScenarioKnownFailingContract(unittest.TestCase):
    YAML = (Path(__file__).resolve().parents[3]
            / "tests/e2e/tui_relay/scenarios/retired/E-68-claude-tui-discord-during-terminal-turn.yaml")

    @staticmethod
    def e68_marker(template):
        return driver.wait_timeout.expand_markers(template, RUN).replace("{run_id}", RUN)

    def run_e68(self, needle):
        scenario = yaml.safe_load(self.YAML.read_text())
        args = Namespace(cell="claude-hc", channel_id="42", thread_channel_id="42", queue_runtime_root="unused", dry_run=False, allow_destructive=False,
                         base_url="http://offline.invalid", reset_before_each=False, final_refetches=1)
        waits = [step for step in scenario["steps"] if step.get("relay_author") == "provider"]
        client = Mock()
        client.send_control.return_value = {"id": "100"}
        client.send.return_value = {"id": "101"}
        author = {"id": assertions.provider_bot_id("claude"), "bot": True}
        rows = [{"id": str(i), "author": author, "content": self.e68_marker(marker)}
                for i, marker in enumerate((step["wait_for_discord_text"] for step in waits), 102) if marker != needle]
        client.fetch_messages.side_effect = lambda *a, **kw: rows if client.send.called else []
        client.wait_for_message.side_effect = lambda channel, predicate, **kw: (
            next((row for row in rows if predicate(row)), None), rows)
        prompt = next(step for step in scenario["steps"] if "{run_id}" in step.get("send_discord_prompt", ""))
        checks = [spec for spec in scenario["assertions"] if "provider_text_present" in spec or "no_duplicate_marker" in spec]
        scenario.update(cells=[args.cell], steps=[prompt, *waits], assertions=checks)
        with patch.object(driver, "assert_cell_idle", return_value={"status":"idle"}), patch.object(driver.time, "sleep"), patch.object(driver, "_read_api_json", return_value=(200, {"mailboxes": []})):
            result = driver.run_scenario(scenario, args=args, client=client, run_id=RUN)
        if needle:
            self.assertIn(self.e68_marker(needle), result["reason"])
        return result

    def test_a_missing_marker_fails_without_a_known_gap(self):
        mark, direct = "[E2E:E68:MARK:{run_id}]", "[E2E:E68:DIRECT]"
        for needle, status in ((mark, "fail"), (direct, "fail"), (None, "pass")):
            with self.subTest(needle=needle):
                result = self.run_e68(needle)
                self.assertEqual(result["status"], status, result.get("reason"))
                self.assertEqual(driver.feature_accounting.totals([result])["fail"], int(status == "fail"))


if __name__ == "__main__":
    unittest.main()
