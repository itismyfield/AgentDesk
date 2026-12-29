"""Tool cards remain visible to leak checks without satisfying answer markers."""

import importlib
import sys
import unittest
from argparse import Namespace
from pathlib import Path
from unittest.mock import Mock, patch

ROOT = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(ROOT / "scripts" / "e2e"))

import run_tui_relay as driver  # noqa: E402
from tui_relay import assertions  # noqa: E402


def message(content, message_id="1", author_id="999"):
    return {"id": message_id, "content": content, "type": 0,
            "author": {"id": author_id, "bot": True}}


class ToolCardRelayTests(unittest.TestCase):
    MARKER = "[E2E:TOOL-CARD:ANSWER]"

    def test_card_marker_cannot_satisfy_body_assertions(self):
        card = message(f"-# ▸ Bash  echo {self.MARKER}  ✓")
        window = assertions.Window("0")
        window.add(card)
        self.assertIsNone(assertions.relay_body(card))
        self.assertEqual(assertions.relay_marker_hits(window, marker=self.MARKER), 0)
        with self.assertRaises(assertions.AssertionError):
            assertions.text_present(window, needle=self.MARKER)
        window.add(message(self.MARKER, "2"))
        assertions.text_present(window, needle=self.MARKER)
        self.assertEqual(assertions.relay_marker_hits(window, marker=self.MARKER), 1)

    def test_classifier_accepts_only_nonempty_all_card_messages(self):
        cards = importlib.import_module("tui_relay.tool_cards")
        for content in ["-# ▸ Bash  cargo test  ✓", "-# ▸ 도구 14개",
                        "\n-# ▸ Read  a.rs  ?\n\n-# ▸ Edit  b.rs  ✗\n"]:
            with self.subTest(content=content):
                self.assertTrue(cards.is_tool_card(content))
                self.assertEqual(cards.tool_card_body(message(content)), content)
        for content in ["", " \n\t", "ordinary answer", "-# ordinary subtext",
                        "-# ▸ Bash  test  ✓\nactual answer", "```\n-# ▸ Read  a.rs  ✓\n```"]:
            with self.subTest(content=content):
                self.assertFalse(cards.is_tool_card(content))
                self.assertIsNone(cards.tool_card_body(message(content)))

    def test_banner_card_is_bodyless_but_mixed_prose_is_preserved(self):
        card = f"-# ▸ Bash  echo {self.MARKER}  ✓"
        self.assertIsNone(assertions.relay_body(message(f"기존 세션 복원\n\n{card}")))
        mixed = f"An example:\n{card}\nThe answer follows."
        self.assertEqual(assertions.relay_body(message(mixed)), mixed)

    def test_parallel_shell_card_requires_three_visible_calls(self):
        cards = importlib.import_module("tui_relay.tool_cards")
        batch = "-# ▸ Bash  Bash · printf one · Bash · Bash  ·"
        for complete in (batch, "-# ▸ Bash ×3  ✓", "-# ▸ REPL  (Bash 3)  ✓"):
            self.assertEqual(cards.tool_card_body(message(complete), min_calls=3), complete)
        for incomplete in ("-# ▸ Bash  Bash · printf one · Bash  ·",
                           "-# ▸ REPL  task 3 · next (Bash 2)  ✓",
                           "-# ▸ Bash  printf one ×3  ✓", batch + "\nanswer"):
            self.assertIsNone(cards.tool_card_body(message(incomplete), min_calls=3))

    def test_card_leaks_are_checked_even_when_status_words_hide_the_relay_body(self):
        for chrome in ("No response requested.", "Continue from where you left off."):
            window = assertions.Window("0")
            window.add(message(f"-# ▸ Bash  echo {chrome} 진행 중  ✓"))
            with self.assertRaisesRegex(assertions.AssertionError, "auto-resume prompt chrome"):
                assertions.no_resume_prompt_chrome(window)

    def test_driver_and_human_card_shaped_prompts_do_not_trigger_leak_checks(self):
        window = assertions.Window("0")
        window.add(message("-# ▸ Bash  No response requested.  ✓", author_id=assertions.OUR_BOT_ID))
        human = message("-# ▸ Bash  Continue from where you left off.  ✓", "2")
        human["author"]["bot"] = False
        window.add(human)
        assertions.no_resume_prompt_chrome(window)

    def test_runner_wait_ignores_card_markers_until_the_actual_body(self):
        provider = assertions.provider_bot_id("claude")
        for relay_author, author in ({}, "999"), ({"relay_author": "provider"}, provider):
            with self.subTest(author=author):
                card = message(f"-# ▸ Bash  echo {self.MARKER}  ✓", "101", author)
                pages = [[card]] * 6 + [[card, message(self.MARKER, "102", author)]]
                client = Mock(base_url="http://unused.invalid")
                client.send_control.return_value = {"id": "100"}
                client.fetch_messages.side_effect = lambda *_a, **_k: pages.pop(0) if len(pages) > 1 else pages[0]
                client.wait_for_message = driver.discord.DiscordClient.wait_for_message.__get__(client)
                clock = [0.0]
                def sleep(seconds):
                    clock[0] += seconds
                scenario = {"id": "tool-card", "agent_mode": "none", "coverage_class": "live",
                            "steps": [{"wait_for_discord_text": self.MARKER, "timeout_s": 60, **relay_author}],
                            "assertions": [{"text_present": self.MARKER}, {"no_duplicate_marker": self.MARKER}]}
                with patch.object(driver.time, "monotonic", side_effect=lambda: clock[0]), \
                     patch.object(driver.time, "sleep", side_effect=sleep), \
                     patch.object(driver, "assert_cell_idle", return_value={"status": "idle"}):
                    record = driver.run_one_cell(
                        scenario=scenario, cell="claude-hc", channel_id="99", client=client, run_id="run",
                        dry_run=False, args=Namespace(queue_runtime_root="/offline-denied", final_refetches=1))
                self.assertTrue(all(item["passed"] for item in record["assertions"]))


if __name__ == "__main__":
    unittest.main()
