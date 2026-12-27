import json
import sys
import unittest
from pathlib import Path
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import run_tui_relay as driver
from tui_relay import http_auth


class Response:
    def __init__(self, payload, code=200, raw=None):
        self.status, self.headers = code, {}
        self.raw = json.dumps(payload).encode() if raw is None else raw

    def read(self):
        return self.raw

    def __enter__(self):
        return self

    def __exit__(self, *_):
        pass


class DiscordOrigin(unittest.TestCase):
    def setUp(self):
        self.http = self.enterContext(patch("urllib.request.urlopen", side_effect=AssertionError("offline only")))

    def test_origin_shared_by_health_send_control_fetch(self):
        bases = ("http://127.0.0.1:8797", "https://localhost:9443", "http://[::1]:8797", "http://localhost",
                 "http://localhost.evil:8797", "http://127.0.0.1.evil", "http://192.168.0.1", "http://remote.invalid")
        for base in bases:
            with self.subTest(base=base):
                self.http.reset_mock()
                self.http.side_effect = [Response({}), Response({}), Response({}), Response([])]
                driver._read_api_json(base, "/api/health")
                client = driver.discord.DiscordClient(base)
                client.send("41", "prompt")
                client.send_control("41", "setup")
                client.fetch_messages("41")
                expected = base if base in bases[:4] else None
                self.assertEqual([c.args[0].get_header("Origin") for c in self.http.call_args_list], [expected] * 4)
                self.assertEqual([c.args[0].get_method() for c in self.http.call_args_list], ["GET", "POST", "POST", "GET"])
        for invalid in ("http://localhost@evil", "http://evil@localhost", "http://[::1]:bad", "file://localhost"):
            self.assertIsNone(http_auth.loopback_origin(invalid))

    def test_origin_on_every_mutating_discord_request(self):
        for base, expected in (("http://127.0.0.1:8797", "http://127.0.0.1:8797"), ("http://remote.invalid", None)):
            with self.subTest(base=base):
                self.http.reset_mock()
                self.http.side_effect = lambda *_, **__: Response({"ok": True, "delivery": "started"})
                client = driver.discord.DiscordClient(base, handoff_to_agent="agent", handoff_from_agent="source")
                client.deliver("agent", "text", "1", "source", "origin")
                client.delete_message("41", "100", provider="claude")
                client.inject_failure("41", provider="claude", operation="send")
                client.clear_failure("41", provider="claude", operation="send")
                client.send_prompt("41", "prompt")
                requests = [c.args[0] for c in self.http.call_args_list]
                self.assertEqual([r.get_method() for r in requests], ["POST", "DELETE", "POST", "DELETE", "POST"])
                self.assertEqual([r.get_header("Origin") for r in requests], [expected] * 5)
