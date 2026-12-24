import io
import json
import sys
import threading
import unittest
from contextlib import redirect_stdout
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from unittest.mock import patch

import post_deploy_turn_smoke as turn_smoke
import run_tui_relay as driver


class GatewayReadyTest(unittest.TestCase):
    def setUp(self):
        self.details = []
        self.foreign_connected = True
        self.detail_status = 200
        self.now = self.read_duration = 0.0
        self.calls = {"detail": 0, "read": 0}
        self.writer_states = [[{"provider": "claude", "channel_id": "222", "accepts": True,
                                "hold_reason": None}]]
        self.server_errors = []
        fixture = self

        class Server(ThreadingHTTPServer):
            daemon_threads = False

            def handle_error(self, request, client_address):
                fixture.server_errors.append(sys.exc_info()[1])

        class Handler(BaseHTTPRequestHandler):
            def log_message(self, *_args):
                pass

            def reply(self, payload, status=200):
                body = json.dumps(payload).encode()
                self.send_response(status)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)

            def do_GET(self):
                if self.path == "/api/health/detail":
                    fixture.calls["detail"] += 1
                    recovered, connected = (fixture.details.pop(0) if len(fixture.details) > 1
                                            else fixture.details[0])
                    payload = {"fully_recovered": recovered, "providers": [
                        {"name": "claude", "runtime_role": "gateway", "connected": connected},
                        {"name": "codex", "runtime_role": "gateway", "connected": fixture.foreign_connected}]}
                    writers = fixture.writer_states.pop(0) if len(fixture.writer_states) > 1 else fixture.writer_states[0]
                    if writers is not None:
                        payload["tui_o_writer_readiness"] = writers
                    self.reply(payload, fixture.detail_status)
                elif self.path.startswith("/api/discord/channels/222/messages?"):
                    fixture.calls["read"] += 1
                    fixture.advance(fixture.read_duration)
                    self.reply([])
                else:
                    self.send_error(404)

        self.server = Server(("127.0.0.1", 0), Handler)
        thread = threading.Thread(target=self.server.serve_forever, kwargs={"poll_interval": 0.05}, daemon=True)
        thread.start()
        self.addCleanup(lambda: self.assertEqual(self.server_errors, []))
        self.addCleanup(self.server.server_close)
        self.addCleanup(thread.join)
        self.addCleanup(self.server.shutdown)
        self.base_url = f"http://127.0.0.1:{self.server.server_port}"

    def advance(self, seconds):
        self.now += seconds

    def wait(self, deadline_s):
        with redirect_stdout(io.StringIO()):
            return turn_smoke.wait_gateway_ready(base_url=self.base_url, cell="claude-herdr", channel_id="222",
                                                 deadline_s=deadline_s, interval_s=1,
                                                 clock=lambda: self.now, sleep=self.advance)

    def test_ready_only_after_target_connection_and_a_channel_read(self):
        self.details = [(False, False), (True, False), (False, True)]
        self.foreign_connected = False
        ready, detail = self.wait(10)
        self.assertTrue(ready, detail)
        self.assertEqual(self.calls, {"detail": 3, "read": 1})

    def test_healthy_detail_body_on_non_200_is_not_gateway_ready(self):
        self.details = [(True, True)]
        self.detail_status = 202
        ready, detail = self.wait(3)
        self.assertFalse(ready)
        self.assertIn("HTTP 202", detail)
        self.assertEqual(self.calls["read"], 0)

    def test_gateway_rows_must_uniquely_prove_the_target_provider(self):
        own = {"name": "claude", "runtime_role": "gateway", "connected": True}
        for rows in ([], [dict(own, name="codex")], [dict(own, runtime_role="worker")], [own, own]):
            with self.subTest(rows=rows):
                reason = turn_smoke.gateway_observation({"providers": rows,
                    "tui_o_writer_readiness": self.writer_states[0]},
                    provider="claude", channel_id="222")
                self.assertIn("missing or ambiguous", reason)

    def test_a_gateway_that_never_connects_is_not_ready_at_the_deadline(self):
        self.details = [(True, False)]
        ready, detail = self.wait(3)
        self.assertFalse(ready)
        self.assertIn("gateway not connected: claude", detail)
        self.assertEqual(self.calls["read"], 0)

    def test_target_writer_must_accept_before_the_discord_probe(self):
        self.details = [(True, True)]
        ready = self.writer_states[0]
        self.writer_states = [[dict(ready[0], accepts=False, hold_reason="writer boot replay")], [], ready]
        accepted, detail = self.wait(10)
        self.assertTrue(accepted, detail)
        self.assertEqual(self.calls, {"detail": 3, "read": 1})

    def test_missing_or_unready_or_foreign_writer_fails_at_the_existing_deadline(self):
        self.details = [(True, True)]
        own = self.writer_states[0][0]
        for state, reason in [(None, "unavailable"), ([], "missing"),
                              ([dict(own, channel_id="333")], "missing"),
                              ([dict(own, provider="codex")], "missing"),
                              ([dict(own, accepts=False, hold_reason="writer boot replay")], "writer boot replay"),
                              ([dict(own, accepts="true")], "not accepting")]:
            with self.subTest(state=state):
                self.writer_states = [state]
                accepted, detail = self.wait(3)
                self.assertFalse(accepted, detail)
                self.assertIn(reason, detail)
        self.assertEqual(self.calls["read"], 0)

    def test_a_channel_read_that_outlasts_the_deadline_is_not_ready(self):
        self.details = [(True, True)]
        self.read_duration = 15
        ready, detail = self.wait(10)
        self.assertEqual((ready, self.calls["read"]), (False, 1), detail)
        self.assertIn("Discord read answered after the deadline", detail)

    def test_ready_only_after_the_deadline_is_not_ready(self):
        clock, timeouts = [0.0], []

        def slow_detail(base_url, path, *, timeout):
            timeouts.append(timeout)
            clock[0] += 0.8
            return 200, {"fully_recovered": True,
                         "tui_o_writer_readiness": self.writer_states[0],
                         "providers": [{"name": "claude", "runtime_role": "gateway", "connected": True}]}

        class SlowClient:
            def __init__(self, *, base_url, timeout_s):
                timeouts.append(timeout_s)

            def fetch_messages(self, channel_id, *, limit):
                clock[0] += 0.8
                return []

        with patch.object(turn_smoke.cell_driver, "_read_api_json", slow_detail), \
             patch.object(turn_smoke.cell_driver.discord, "DiscordClient", SlowClient), \
             redirect_stdout(io.StringIO()):
            ready, detail = turn_smoke.wait_gateway_ready(
                base_url=self.base_url, cell="claude-herdr", channel_id="222", deadline_s=1.0,
                clock=lambda: clock[0], sleep=lambda seconds: clock.__setitem__(0, clock[0] + seconds))
        self.assertFalse(ready, detail)
        self.assertIn("not ready after 1.6s", detail)
        self.assertEqual(timeouts[0], 1.0)
        self.assertAlmostEqual(timeouts[1], 0.2, places=6)

    def test_ready_health_after_the_deadline_cannot_start_the_discord_probe(self):
        clock = [0.0]
        def late_detail(*args, **kwargs):
            clock[0] = 2.0
            return 200, {"fully_recovered": True, "tui_o_writer_readiness": self.writer_states[0],
                         "providers": [{"name": "claude", "runtime_role": "gateway", "connected": True}]}
        with patch.object(driver, "_read_api_json", side_effect=late_detail), \
             patch.object(driver.discord, "DiscordClient") as client, redirect_stdout(io.StringIO()):
            ready, detail = turn_smoke.wait_gateway_ready(
                base_url=self.base_url, cell="claude-herdr", channel_id="222", deadline_s=1.0,
                clock=lambda: clock[0])
        self.assertFalse(ready)
        self.assertIn("health detail answered after the deadline", detail)
        client.assert_not_called()

    def test_cli_exits_1_with_one_fail_line_when_not_ready(self):
        self.details = [(False, False)]
        output = io.StringIO()
        wait = turn_smoke.wait_gateway_ready
        with redirect_stdout(output), patch.object(turn_smoke, "wait_gateway_ready",
                side_effect=lambda **kwargs: wait(**kwargs, clock=lambda: self.now, sleep=self.advance)):
            rc = turn_smoke.main(["gateway-ready", "--base-url", self.base_url, "--cell", "claude-herdr",
                                  "--channel-id", "222", "--deadline-s", "3"])
        self.assertEqual(rc, 1)
        lines = output.getvalue().splitlines()
        self.assertEqual([line for line in lines if line.startswith("gateway-ready FAIL")], [lines[-1]])
        self.assertIn("gateway not connected: claude", lines[-1])
