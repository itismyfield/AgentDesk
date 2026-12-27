from argparse import Namespace
import json
from pathlib import Path
import sys
import unittest
from unittest.mock import Mock, patch

import yaml

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import run_tui_relay as driver
from tui_relay import assertions, known_gap as gap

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

    def judge_e68(self, *, inputs=1, marks=1, readable=True):
        """Run the YAML assertions over one run's thread rows and native transcript."""
        import tempfile
        scenario = yaml.safe_load(self.YAML.read_text())
        bot, ours = assertions.provider_bot_id("claude"), assertions.OUR_BOT_ID
        mark, prompt = f"[E2E:E68:MARK:{RUN}]", f"[E2E:E68:{RUN}:INPUT] 응답에 정확히 한 줄로 '[E2E:E68:MA' 와 'RK:{RUN}]'"
        rows = [(101, bot, "-# ⌨️ tui direct input\n```\nE-68 direct terminal turn.\n```"), (102, ours, prompt)]
        rows += [(103 + n, bot, mark) for n in range(marks)] + [(110, bot, "[E2E:E68:DIRECT]")]
        window = assertions.Window(setup_marker_id="100")
        for mid, author, text in rows:  # MARK is posted before DIRECT in the same run.
            window.add({"id": str(mid), "content": text, "author": {"id": author, "bot": True}})
        with tempfile.TemporaryDirectory() as root:
            (Path(root) / "project").mkdir()
            user = {"type": "user", "message": {"role": "user", "content": f"[User: e2e (ID: {ours})] {prompt}"}}
            (Path(root) / "project/native.jsonl").write_text("".join(json.dumps(user) + "\n" for _ in range(inputs)))
            identity = {"agent_id": "adk-claude-tui-e2e", "channel_id": "42", "provider": "claude",
                        "session_key": "claude:42", "raw_provider_session_id": "native" if readable else "absent"}
            context, record = driver.ObservationContext("http://offline.invalid", "42", "claude", Path(root)), {}
            result = {"status": "pass"}
            with patch.object(driver.source_compare, "get_json", return_value=identity):
                try:
                    for spec in scenario["assertions"]:
                        driver.run_assertion(spec, window=window, record=record, run_id=RUN,
                                             observation_context=context, provider="claude")
                except assertions.AssertionError as error:
                    result = {"status": "fail", "reason": str(error), "failure_attribution": {"source": "assertion"}}
        gap.apply_known_failing(scenario, result, RUN)
        return result["status"]

    def test_same_run_input_and_mark_each_count_once_in_any_order(self):
        self.assertEqual(self.judge_e68(), "pass")
        for case in ({"inputs": 0}, {"inputs": 2}, {"marks": 0}, {"marks": 2}, {"readable": False}):
            with self.subTest(**case):
                self.assertEqual(self.judge_e68(**case), "fail")


if __name__ == "__main__":
    unittest.main()
