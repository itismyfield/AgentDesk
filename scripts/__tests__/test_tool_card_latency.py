import json
from pathlib import Path
import subprocess
import sys
from tempfile import TemporaryDirectory
import unittest


SCRIPT = Path(__file__).resolve().parents[1] / "ops/tool_card_latency.py"


def row(time, kind, **fields):
    return {"at": f"2026-12-10T00:00:{time}Z", "entry": {"type": kind, **fields}}


def key(channel, provider, native_key):
    return dict(channel_id=channel, provider=provider, native_key=native_key, kind="tool")


def call(time, unit_key, reason="tool_call_card"):
    return row(time, "excluded", unit_key=unit_key, reason=reason)


def prepare(time, serial, unit_key, anchor_id=0):
    return row(
        time, "prepared", unit_key=unit_key, serial=serial, piece_index=0,
        payload="-# ▸ Read  ?", anchor_id=anchor_id, epoch=1,
    )


class ToolCardLatencyTests(unittest.TestCase):
    def run_ledgers(self, ledgers, *args, expected_rc=0):
        with TemporaryDirectory() as directory:
            paths = []
            for channel, rows in ledgers.items():
                path = Path(directory) / str(channel) / "ledger.jsonl"
                path.parent.mkdir()
                path.write_text("".join(json.dumps(entry) + "\n" for entry in rows), encoding="utf-8")
                paths.append(path)
            result = subprocess.run(
                [sys.executable, str(SCRIPT), *paths, *args],
                capture_output=True, text=True, timeout=5,
            )
            self.assertEqual(result.returncode, expected_rc, result.stderr)
            return result.stdout.splitlines()

    def test_withheld_card_never_borrows_the_next_episodes_receipt(self):
        first = key(7, "codex", "call_first")
        second = key(7, "codex", "call_second")
        rows = [
            call("00", first),
            call("01", second),
            prepare("01.250", 0, key(7, "codex", "call_second#card")),
            row("01.500", "posted", serial=0, msg_id=1000),
        ]
        delayed = [
            prepare("09", 1, key(7, "codex", "call_first#card"), anchor_id=1000),
            row("10", "posted", serial=1, msg_id=1001),
        ]
        cases = [
            ([], 2, "n=1 p50=0.500000s p95=0.500000s max=0.500000s unposted=1 ambiguous=1"),
            (delayed, 0, "n=2 p50=5.250000s p95=10.000000s max=10.000000s unposted=0 ambiguous=0"),
        ]
        for tail, rc, summary in cases:
            with self.subTest(delayed=bool(tail)):
                self.assertEqual(self.run_ledgers({7: rows + tail}, expected_rc=rc), [
                    f"channel=7 {summary}", f"total {summary}",
                ])

    def test_reports_posted_percentiles_and_unposted_calls_by_channel(self):
        lines = self.run_ledgers(
            {
                7: [
                    call("00", key(7, "claude", "m1:0")),
                    prepare("03.800", 0, key(7, "claude", "m1:0#card")),
                    row("04", "posted", serial=0, msg_id=1000),
                    call("05", key(7, "claude", "m2:0")),
                    prepare("05.250", 1, key(7, "claude", "m2:0#card"), anchor_id=1000),
                    row("05.500", "posted", serial=1, msg_id=1001),
                    call("06", key(7, "claude", "m3:0")),
                ],
                8: [call("02", key(8, "codex", "call_fixture"))],
            },
            "--since", "2026-12-10T09:00:00+09:00", "--until", "2026-12-10T00:00:05.400Z",
        )
        self.assertEqual(lines, [
            "channel=7 n=2 p50=2.250000s p95=4.000000s max=4.000000s unposted=0 ambiguous=0",
            "channel=8 n=0 p50=- p95=- max=- unposted=1 ambiguous=0",
            "total n=2 p50=2.250000s p95=4.000000s max=4.000000s unposted=1 ambiguous=0",
        ])

    def test_reports_each_call_in_a_multi_call_card(self):
        rows = [
            call("00", key(7, "claude", "m1:0")),
            call("03.500", key(7, "claude", "m2:0")),
            prepare("03.800", 0, key(7, "claude", "m2:0#card")),
            row("04", "posted", serial=0, msg_id=1000, tool_card_members=["m1:0", "m2:0"]),
        ]
        summary = "n=2 p50=2.250000s p95=4.000000s max=4.000000s unposted=0 ambiguous=0"
        self.assertEqual(self.run_ledgers({7: rows}), [f"channel=7 {summary}", f"total {summary}"])

    def test_empty_card_and_retry_preserve_call_attribution(self):
        lines = self.run_ledgers({7: [
            call("00", key(7, "claude", "m1:0")),
            call("01", key(7, "claude", "m1:0#card"), "tool_card_empty"),
            call("02", key(7, "claude", "m2:0"), "tool_call_panel"),
            call("03", key(7, "codex", "call_fixture")),
            prepare("03.250", 0, key(7, "codex", "call_fixture#card")),
            row("03.500", "not_sent", serial=0),
            prepare("04", 1, key(7, "codex", "call_fixture#card")),
            row("05", "posted", serial=1, msg_id=1000),
            call("06", key(7, "claude", "m3:0")),
            prepare("06.250", 2, key(7, "claude", "m3:0#card"), anchor_id=1000),
            row("07", "posted", serial=2, msg_id=1001),
        ]}, "--since", "2026-12-10")
        self.assertEqual(lines, [
            "channel=7 n=2 p50=1.500000s p95=2.000000s max=2.000000s unposted=2 ambiguous=0",
            "total n=2 p50=1.500000s p95=2.000000s max=2.000000s unposted=2 ambiguous=0",
        ])
