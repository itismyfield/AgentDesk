"""Offline Unknown health attribution and readiness adapter contracts."""

import sys
import unittest
from pathlib import Path
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import run_tui_relay as driver


TARGET = "41"


def unknown(channel=42, *, provider="claude", agent="other", leaf="none", elapsed=61):
    return dict(channel_id=channel, provider=provider, agent_id=agent,
                reason="session_identity_unresolved", hold_leaf=None if leaf == "none" else leaf,
                unknown_since="2026-10-20T00:00:00Z", elapsed_secs=elapsed)


def encode(agent):
    if agent is None:
        return "~"
    return "".join(chr(b) if chr(b).isascii() and (chr(b).isalnum() or chr(b) in "_.-")
                   else f"%{b:02X}" for b in agent.encode())


def payload(*rows, extra=()):
    groups = {}
    for row in rows:
        key = (row["provider"], encode(row["agent_id"]), row["reason"], row["hold_leaf"] or "none")
        group = groups.setdefault(key, [])
        group.append(row)
    reasons = [f"turn_presence_unknown:{':'.join(key)}:{len(group)}:{max(r['elapsed_secs'] for r in group)}"
               for key, group in groups.items()] + list(extra)
    return dict(status="degraded" if reasons else "healthy", fully_recovered=True,
                ok=not reasons, degraded=bool(reasons), degraded_reasons=reasons,
                turn_presence_unknown=list(rows), mailboxes=[])


class PresenceHealth(unittest.TestCase):
    def setUp(self):
        self.enterContext(patch("urllib.request.urlopen", side_effect=AssertionError("offline only")))

    def scope(self, body, channel=TARGET):
        from tui_relay.health_readiness import classify_degraded_reasons
        return [scope for _, code, scope in classify_degraded_reasons(body, channel) if code == "turn_presence_unknown"]

    def test_foreign_unknown_classified_from_exact_rows(self):
        for agent in ("other", "agent41", "~", "역할:%\n", None):
            body = payload(unknown(agent=agent, leaf="herdr_owner_mismatch"),
                           unknown(43, agent=agent, leaf="herdr_owner_mismatch", elapsed=90))
            with self.subTest(agent=agent):
                self.assertEqual(self.scope(body), ["foreign"])

    def test_target_unknown_classified_even_across_provider(self):
        self.assertIn("target", self.scope(payload(unknown(41), unknown())))
        self.assertIn("target", self.scope(payload(unknown(41, provider="codex"), unknown())))

    def test_inconsistent_rows_do_not_claim_foreign(self):
        valid = payload(unknown())
        for body in ({**valid, "turn_presence_unknown":[]},
                     {**valid, "turn_presence_unknown":[unknown(elapsed=59)]},
                     {**valid, "turn_presence_unknown":[unknown(),unknown(43)]},
                     {**valid, "turn_presence_unknown":[unknown(agent="different")]},
                     {**valid, "degraded_reasons":[valid["degraded_reasons"][0].replace(":1:61",":2:61")]}):
            with self.subTest(body=body):
                self.assertNotIn("foreign", self.scope(body))

    def test_unresolved_target_does_not_claim_foreign(self):
        for channel in (None, False, 0, "0", "041", "invalid", 2**64):
            with self.subTest(channel=channel):
                self.assertNotIn("foreign", self.scope(payload(unknown()), channel))

    def test_health_readiness_ignores_diagnostic_presence_inventory(self):
        from tui_relay.test_driver_health import _idle_mailbox
        for rows in ([unknown()], [unknown(41)], []):
            body = {**payload(*rows), "mailboxes": [_idle_mailbox(TARGET, "claude")]}
            with self.subTest(rows=rows), patch.object(driver, "_read_api_json", return_value=(200, body)) as read:
                driver.wait_for_health("http://offline.invalid", timeout_s=1, poll_interval_s=0,
                                       target_channel=TARGET, cell="claude-herdr")
                driver.assert_health("http://offline.invalid", {}, channel_id=TARGET, cell="claude-herdr")
                self.assertEqual([call.args[1] for call in read.call_args_list],
                                 ["/api/health/detail", "/api/health/detail"])


if __name__ == "__main__":
    unittest.main()
