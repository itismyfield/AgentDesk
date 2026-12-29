"""Unit tests for the E2E Discord API client."""

from __future__ import annotations

import json
import sys
import unittest
import urllib.error
from contextlib import nullcontext
from email.message import Message
from io import BytesIO
from pathlib import Path
from unittest import mock

ROOT = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(ROOT / "scripts" / "e2e"))

from tui_relay.discord import DiscordClient  # noqa: E402


class _Response:
    status = 200

    def __init__(self, payload, *, status=200, headers=None, raw=None):
        self.status = status
        self.headers = Message()
        for name, value in (headers or {}).items():
            self.headers[name] = value
        self._payload = json.dumps(payload).encode("utf-8") if raw is None else raw

    def __enter__(self):
        return self

    def __exit__(self, *_args):
        return False

    def read(self) -> bytes:
        return self._payload


class DiscordClientTurnActivityRetry(unittest.TestCase):
    def run_activity_transition(self, *, known_at, budget, status=409, body=None, oversleep=0, latency=0.25):
        clock = [0.0]
        health = {"activity": "unknown"}
        attempts, sleeps = [], []
        body = body if body is not None else {"reason": "turn_activity_unknown"}
        raw = body if isinstance(body, bytes) else json.dumps(body).encode()

        def urlopen(request, timeout):
            self.assertTrue(request.full_url.endswith("/api/agents/smoke/turn/start"))
            self.assertEqual(json.loads(request.data)["channel_id"], "222")
            attempts.append((clock[0], timeout))
            health["activity"] = "idle" if clock[0] >= known_at else "unknown"
            clock[0] += latency
            if health["activity"] == "unknown":
                error = urllib.error.HTTPError(request.full_url, status, "refused", {}, BytesIO(raw))
                self.addCleanup(error.close)
                raise error
            return _Response({"status": "started", "turn_id": "discord:222:1000"})

        def sleep(seconds):
            sleeps.append(seconds)
            clock[0] += seconds + oversleep

        client = DiscordClient(base_url="http://offline.invalid", timeout_s=budget,
                               handoff_to_agent="smoke", handoff_from_agent="orchestrator")
        response, error = None, None
        with mock.patch("urllib.request.urlopen", side_effect=urlopen), \
             mock.patch("tui_relay.discord.time.monotonic", side_effect=lambda: clock[0]), \
             mock.patch("tui_relay.discord.time.sleep", side_effect=sleep):
            try:
                response = client.send_prompt("222", "smoke prompt")
            except RuntimeError as caught:
                error = caught
        return response, error, attempts, sleeps, clock[0]

    def test_unknown_activity_retries_until_delayed_idle(self):
        response, error, attempts, sleeps, elapsed = self.run_activity_transition(known_at=1.5, budget=3)
        self.assertIsNone(error, "unknown activity must be retried until idle within the budget")
        self.assertEqual(response["turn_id"], "discord:222:1000")
        self.assertEqual([at for at, _ in attempts], [0, 1.25, 2.5])
        self.assertEqual(sleeps, [1, 1])
        self.assertLess(elapsed, 3)
        for at, timeout in attempts:
            self.assertGreater(timeout, 0)
            self.assertLessEqual(timeout, 3 - at, "request timeout must fit the remaining budget")

    def test_unknown_activity_deadline_fails_without_late_post(self):
        for known_at, oversleep in ((2, 0), (3, 0), (float("inf"), 0), (2, 2)):
            with self.subTest(known_at=known_at, oversleep=oversleep):
                response, error, attempts, sleeps, elapsed = self.run_activity_transition(
                    known_at=known_at, budget=2, oversleep=oversleep)
                self.assertIsNone(response, "expired activity wait must never start a late turn")
                self.assertIsInstance(error, RuntimeError)
                self.assertIn("turn/start HTTP 409:", str(error))
                self.assertIn("turn_activity_unknown", str(error))
                self.assertIsInstance(error.__cause__, urllib.error.HTTPError)
                self.assertEqual([at for at, _ in attempts], [0] if oversleep else [0, 1.25])
                self.assertEqual(sleeps, [1] if oversleep else [1, 0.5],
                                 "activity retry sleep must stop at the deadline")
                self.assertGreaterEqual(elapsed, 2)
                if not oversleep:
                    self.assertEqual(elapsed, 2, "activity wait must not overshoot its budget")

        with self.subTest(budget=2, latency=2.0):
            response, error, attempts, sleeps, elapsed = self.run_activity_transition(
                known_at=float("inf"), budget=2, latency=2.0)
            self.assertEqual(sleeps, [], "exhausted request budget must not schedule a retry sleep")
            self.assertEqual(len(attempts), 1)
            self.assertIsNone(response)
            self.assertIsInstance(error, RuntimeError)
            self.assertIn("turn/start HTTP 409:", str(error))
            self.assertIn("turn_activity_unknown", str(error))
            self.assertIsInstance(error.__cause__, urllib.error.HTTPError)
            self.assertEqual(elapsed, 2)

    def test_other_refusals_fail_immediately(self):
        cases = [(409, {"reason": reason}) for reason in
                 ("external_turn_active", "session_transition", "turn_activity_unknown extra", None,
                  ["turn_activity_unknown"])]
        cases += [(409, {"error": "turn_activity_unknown"}), (409, ["turn_activity_unknown"]),
                  (409, "turn_activity_unknown"), (409, b"{broken turn_activity_unknown"),
                  (503, {"reason": "turn_activity_unknown"})]
        for status, body in cases:
            with self.subTest(status=status, body=body):
                response, error, attempts, sleeps, elapsed = self.run_activity_transition(
                    known_at=1, budget=3, status=status, body=body)
                self.assertIsNone(response, "unrelated refusal must not be retried into a pass")
                self.assertIsInstance(error, RuntimeError)
                self.assertIn(f"turn/start HTTP {status}:", str(error))
                self.assertEqual(len(attempts), 1, "unrelated refusal must fail on its first attempt")
                self.assertEqual(sleeps, [])
                self.assertEqual(elapsed, 0.25)


class DiscordClientInputGate(unittest.TestCase):
    def test_every_provider_input_path_asks_the_gate_first_and_bookkeeping_does_not(self):
        client = DiscordClient(base_url="http://127.0.0.1:1", handoff_to_agent="agent", handoff_from_agent="e2e")
        asked = []

        def gate(content):
            asked.append(content)
            raise RuntimeError("held")

        with mock.patch("tui_relay.discord.input_gate", gate), \
                mock.patch("urllib.request.urlopen", return_value=_Response({"ok": True})) as http:
            for send in (lambda: client.send("1", "post"), lambda: client.send_prompt("1", "handoff"),
                         lambda: DiscordClient(base_url="http://127.0.0.1:1").send_prompt("1", "plain"),
                         lambda: client.deliver("agent", "deliver", "7", "src", "o1")):
                self.assertRaisesRegex(RuntimeError, "held", send)
            self.assertEqual((asked, http.call_count), (["post", "handoff", "plain", "deliver"], 0))
            client.send_control("1", "### E2E SETUP")
            self.assertEqual((len(asked), http.call_count), (4, 1))


class DiscordClientSendPrompt(unittest.TestCase):
    def test_control_marker_uses_notify_bot(self):
        captured = {}

        def fake_urlopen(request, timeout):  # noqa: ANN001
            captured["url"] = request.full_url
            captured["timeout"] = timeout
            captured["body"] = json.loads(request.data.decode("utf-8"))
            return _Response({"ok": True, "message_id": "m-1"})

        client = DiscordClient(base_url="http://127.0.0.1:8791", timeout_s=12)

        with mock.patch("urllib.request.urlopen", side_effect=fake_urlopen):
            response = client.send_control("1000000000000000001", "### E2E SETUP E-1")

        self.assertEqual(response["ok"], True)
        self.assertEqual(captured["url"], "http://127.0.0.1:8791/api/discord/send")
        self.assertEqual(captured["timeout"], 12)
        self.assertEqual(captured["body"]["target"], "channel:1000000000000000001")
        self.assertEqual(captured["body"]["bot"], "notify")
        self.assertEqual(captured["body"]["source"], "adk-claude-tui-e2e")

    def test_handoff_prompt_starts_headless_codex_turn(self):
        captured = {}

        def fake_urlopen(request, timeout):  # noqa: ANN001
            captured["url"] = request.full_url
            captured["timeout"] = timeout
            captured["body"] = json.loads(request.data.decode("utf-8"))
            return _Response({"ok": True, "turn_id": "turn-1", "status": "started"})

        client = DiscordClient(
            base_url="http://127.0.0.1:8791",
            timeout_s=12,
            handoff_to_agent="adk-codex-tui-e2e",
            handoff_from_agent="adk-claude-tui-e2e",
        )

        with mock.patch("urllib.request.urlopen", side_effect=fake_urlopen):
            response = client.send_prompt("1000000000000000002", "hello", channel_kind="cdx")

        self.assertEqual(response["ok"], True)
        self.assertEqual(
            captured["url"],
            "http://127.0.0.1:8791/api/agents/adk-codex-tui-e2e/turn/start",
        )
        self.assertEqual(captured["timeout"], 10.0)
        self.assertEqual(captured["body"]["prompt"], "hello")
        self.assertEqual(captured["body"]["source"], "adk-claude-tui-e2e")
        self.assertEqual(captured["body"]["provider"], "codex")
        self.assertEqual(captured["body"]["channel_id"], "1000000000000000002")

    def test_handoff_prompt_starts_headless_claude_turn(self):
        captured = {}

        def fake_urlopen(request, timeout):  # noqa: ANN001
            captured["body"] = json.loads(request.data.decode("utf-8"))
            return _Response({"ok": True})

        client = DiscordClient(
            base_url="http://127.0.0.1:8791",
            handoff_to_agent="adk-claude-tui-e2e",
            handoff_from_agent="adk-claude-tui-e2e",
        )

        with mock.patch("urllib.request.urlopen", side_effect=fake_urlopen):
            client.send_prompt("1000000000000000001", "hello", channel_kind="cc")

        self.assertEqual(captured["body"]["provider"], "claude")

    def test_handoff_prompt_retries_busy_mailbox(self):
        attempts = []

        def busy_error() -> urllib.error.HTTPError:
            error = urllib.error.HTTPError(
                url="http://127.0.0.1:8791/api/agents/adk-claude-tui-e2e/turn/start",
                code=409,
                msg="Conflict",
                hdrs={},
                fp=BytesIO(b'{"error":"agent mailbox is busy for channel 1"}'),
            )
            self.addCleanup(error.close)
            return error

        def fake_urlopen(_request, timeout):  # noqa: ANN001, ARG001
            attempts.append(1)
            if len(attempts) == 1:
                raise busy_error()
            return _Response({"ok": True, "turn_id": "turn-2"})

        client = DiscordClient(
            base_url="http://127.0.0.1:8791",
            timeout_s=30,
            handoff_to_agent="adk-claude-tui-e2e",
            handoff_from_agent="adk-claude-tui-e2e",
        )

        with (
            mock.patch("urllib.request.urlopen", side_effect=fake_urlopen),
            mock.patch("time.sleep") as sleep,
        ):
            response = client.send_prompt("1000000000000000001", "hello", channel_kind="cc")

        self.assertEqual(response["turn_id"], "turn-2")
        self.assertEqual(len(attempts), 2)
        sleep.assert_called_once_with(1.0)

    def test_wait_for_message_evaluates_same_id_edits(self):
        class EditingClient(DiscordClient):
            def __init__(self):
                super().__init__(base_url="http://127.0.0.1:8791", timeout_s=1)
                self.polls = 0

            def fetch_messages(self, channel_id, *, limit=50, after_id=None):  # noqa: ARG002
                self.polls += 1
                if self.polls == 1:
                    return [
                        {
                            "id": "10",
                            "content": "Processing...",
                            "edited_timestamp": None,
                        }
                    ]
                return [
                    {
                        "id": "10",
                        "content": "final [E2E:EDIT]",
                        "edited_timestamp": "2026-05-31T00:00:01Z",
                    }
                ]

        client = EditingClient()
        found, observed = client.wait_for_message(
            "1000000000000000001",
            predicate=lambda message: "[E2E:EDIT]" in (message.get("content") or ""),
            after_id="9",
            timeout_s=1,
            poll_interval_s=0,
        )

        self.assertIsNotNone(found)
        self.assertEqual(found["content"], "final [E2E:EDIT]")
        self.assertEqual([message["content"] for message in observed], [
            "Processing...",
            "final [E2E:EDIT]",
        ])

    def test_wait_returns_first_match_and_observes_poll_tail_edits(self):
        client = DiscordClient(base_url="http://offline.invalid")
        pending = {"id": "10", "content": "pending"}
        old_tail = {"id": "12", "content": "tail-old"}
        match = {"id": "11", "content": "target"}
        edited_tail = {"id": "12", "content": "tail-new", "edited_timestamp": "edited"}
        second_match = {"id": "13", "content": "target-again"}
        predicate = mock.Mock(side_effect=lambda message: message["content"].startswith("target"))
        with mock.patch.object(DiscordClient, "fetch_messages", side_effect=[
                [old_tail, pending], [second_match, edited_tail, match]]) as fetch, \
                mock.patch("time.sleep") as sleep:
            found, observed = client.wait_for_message(
                "41", predicate=predicate, after_id="9", timeout_s=30, poll_interval_s=7)
        self.assertIs(found, match)
        self.assertEqual(observed, [pending, old_tail, match, edited_tail, second_match])
        self.assertEqual(predicate.call_args_list, [mock.call(pending), mock.call(old_tail), mock.call(match)])
        self.assertEqual(fetch.call_args_list, [mock.call("41", after_id="9", limit=100)] * 2)
        sleep.assert_called_once_with(7)


class DiscordClientFetchMessages(unittest.TestCase):
    def setUp(self):
        self.client = DiscordClient(base_url="http://offline.invalid", timeout_s=30)
        self.now = 100.0
        self.urlopen = self.enterContext(mock.patch("urllib.request.urlopen"))
        self.urlopen.side_effect = AssertionError("unexpected offline HTTP request")
        self.sleep = self.enterContext(mock.patch("time.sleep", side_effect=self.advance))
        self.enterContext(mock.patch("time.monotonic", side_effect=lambda: self.now))
        self.enterContext(mock.patch("time.time", return_value=1_000_000_000.0))

    def advance(self, seconds):
        self.now += seconds

    @staticmethod
    def rate_limit(delay=1.25):
        # Synthetic typical Discord body; the original Gate C body was not saved.
        return {"message": "You are being rate limited.", "retry_after": delay, "global": False}

    def http_error(self, body, *, status=429, headers=None, raw=None):
        response = _Response(body, headers=headers, raw=raw)
        error = urllib.error.HTTPError(
            "http://offline.invalid/messages", status, "error", response.headers,
            BytesIO(response.read()),
        )
        self.addCleanup(error.close)
        return error

    def test_post_clear_pair_count_requires_visible_notice_text(self):
        from tui_relay import assertions, clear_fresh_session

        author = {"id": assertions.provider_bot_id("claude"), "bot": True}
        answer = {"id": "10", "author": author, "content": "[E2E:T3]"}
        record = {"clear_provider_sessions": {"after_clear": {"provider": "claude"}}}
        text = "-# ⏱️ 1초\n-# 최근 대화 3개를 불러왔어요. 따로 하실 일은 없어요."
        card = {"title": "새 대화", "color": 0x3498DB, "description": text}
        missing = "does not report its restored pair count"
        for content, embeds, valid in (
            ("", [dict(card, type="rich")], True),
            ("", [card], True),
            (text, [], True),
            ("", [dict(card, description="-# ⏱️ 1초")], False),
            ("", [dict(card, type="link")], False),
            ("", [dict(card, color=1)], False),
            ("", [dict(card, title=None)], False),
            ("", [card, card], False),
            ("다른 본문", [card], False),
        ):
            with self.subTest(content=content, embeds=embeds):
                notice = {"id": "11", "author": author, "content": content, "embeds": embeds}
                self.urlopen.side_effect = [_Response({"messages": [answer, notice]})]
                window = assertions.Window("9")
                for row in self.client.fetch_messages("42", after_id="9"):
                    window.add(row)
                with nullcontext() if valid else self.assertRaisesRegex(assertions.AssertionError, missing):
                    clear_fresh_session.assert_pairs_reported({"marker": "[E2E:T3]"}, record=record, window=window)

    def test_wrapped_rate_limit_then_final_refetch_ingests_messages(self):
        message = {"id": "10", "content": "final [E2E:EDIT]"}
        self.urlopen.side_effect = [
            _Response({"messages": self.rate_limit()}),
            _Response({"messages": [message]}),
        ]
        # The final-refetch caller used .get on dict keys before this repair.
        messages = sorted(
            self.client.fetch_messages("channel", after_id="9"),
            key=lambda item: int(item.get("id", "0")),
        )
        self.assertEqual(messages, [message])
        self.sleep.assert_called_once_with(1.25)
        self.assertEqual(self.urlopen.call_count, 2)
        for call in self.urlopen.call_args_list:
            request = call.args[0]
            self.assertEqual(request.full_url, "http://offline.invalid/api/discord/channels/channel/messages?limit=50&after=9")
            self.assertEqual(request.get_method(), "GET")
            self.assertEqual(request.get_header("Connection"), "close")

    def test_actual_http_429_then_success(self):
        for headers, body, delay in (
            ({}, self.rate_limit(), 1.25),
            ({"Retry-After": "2.5"}, {}, 2.5),
            ({"x-ratelimit-reset-after": "3.25"}, {}, 3.25),
            ({"Retry-After": "Sun, 09 Sep 2001 01:46:43 GMT"}, {}, 3.0),
        ):
            with self.subTest(headers=headers):
                self.sleep.reset_mock()
                self.urlopen.side_effect = [self.http_error(body, headers=headers), _Response([])]
                self.assertEqual(self.client.fetch_messages("channel"), [])
                self.sleep.assert_called_once_with(delay)

    @staticmethod
    def app_error_rate_limit(delay="1.5", *, upstream_status=429):
        # AppError envelope src/server/routes/discord.rs emits after #5702:
        # the retry hint lives under `context`, not at the top level.
        return {
            "error": "discord upstream returned 429",
            "code": "discord",
            "context": {"upstream_status": upstream_status, "retry_after": delay},
        }

    def test_app_error_429_envelope_supplies_retry_delay(self):
        for delay, expected in (("1.5", 1.5), (2.25, 2.25)):
            with self.subTest(delay=delay):
                self.sleep.reset_mock()
                self.urlopen.reset_mock()
                self.urlopen.side_effect = [
                    self.http_error(self.app_error_rate_limit(delay)),
                    _Response([]),
                ]
                self.assertEqual(self.client.fetch_messages("channel"), [])
                self.sleep.assert_called_once_with(expected)
                self.assertEqual(self.urlopen.call_count, 2)

    def test_app_error_envelope_carries_normalized_and_date_retry_after(self):
        # The route normalizes a delta-seconds or HTTP-date Retry-After into
        # numeric seconds (#5787); an HTTP-date reaching `context` from an older
        # server is still a delay rather than an "invalid delay" hard failure.
        for delay, expected in ((3.0, 3.0), ("Sun, 09 Sep 2001 01:46:43 GMT", 3.0)):
            with self.subTest(delay=delay):
                self.sleep.reset_mock()
                self.urlopen.reset_mock()
                self.urlopen.side_effect = [
                    self.http_error(self.app_error_rate_limit(delay)),
                    _Response([]),
                ]
                self.assertEqual(self.client.fetch_messages("channel"), [])
                self.sleep.assert_called_once_with(expected)
                self.assertEqual(self.urlopen.call_count, 2)

    def test_app_error_context_without_rate_limit_status_is_not_a_delay(self):
        self.urlopen.side_effect = [
            self.http_error(self.app_error_rate_limit("9", upstream_status=500)),
        ]
        with self.assertRaisesRegex(RuntimeError, "missing rate-limit delay"):
            self.client.fetch_messages("channel")
        self.sleep.assert_not_called()

    def test_reset_delay_is_not_shortened_by_other_metadata(self):
        for response in (
            self.http_error(self.rate_limit(1), headers={"X-RateLimit-Reset-After": "4.25", "Retry-After": "2"}),
            _Response({"messages": self.rate_limit(1)}, headers={"X-RateLimit-Reset-After": "4.25"}),
        ):
            with self.subTest(response=response):
                self.sleep.reset_mock()
                self.urlopen.side_effect = [response, _Response([])]
                self.assertEqual(self.client.fetch_messages("channel"), [])
                self.sleep.assert_called_once_with(4.25)

    def test_http_429_header_delay_survives_non_json_body(self):
        for header in ("Retry-After", "X-RateLimit-Reset-After"):
            for raw in (b"", b"not json", b"\xff"):
                with self.subTest(header=header, raw=raw):
                    self.sleep.reset_mock()
                    self.urlopen.reset_mock()
                    self.urlopen.side_effect = [
                        self.http_error(None, headers={header: "2"}, raw=raw),
                        _Response([]),
                    ]
                    self.assertEqual(self.client.fetch_messages("channel"), [])
                    self.sleep.assert_called_once_with(2.0)
                    self.assertEqual(self.urlopen.call_count, 2)

    def test_non_json_429_over_budget_keeps_status_and_body(self):
        self.urlopen.side_effect = [
            self.http_error(None, headers={"Retry-After": "16"}, raw=b"not json"),
        ]
        with self.assertRaisesRegex(RuntimeError, "observed HTTP 429.*budget.*not json"):
            self.client.fetch_messages("channel")
        self.sleep.assert_not_called()
        self.assertEqual(self.urlopen.call_count, 1)

    def test_retry_attempts_are_bounded(self):
        for wrapped in (False, True):
            with self.subTest(wrapped=wrapped):
                self.urlopen.reset_mock()
                self.sleep.reset_mock()
                self.urlopen.side_effect = [
                    _Response({"messages": self.rate_limit(1)}) if wrapped
                    else self.http_error(self.rate_limit(1))
                    for _ in range(3)
                ]
                with self.assertRaisesRegex(RuntimeError, "attempt limit") as caught:
                    self.client.fetch_messages("channel")
                self.assertIn(f"observed HTTP {200 if wrapped else 429}", str(caught.exception))
                if wrapped:
                    self.assertIn("rate limit inferred", str(caught.exception))
                    self.assertNotIn("HTTP 429", str(caught.exception))
                self.assertEqual(self.urlopen.call_count, 3)
                self.assertEqual(self.sleep.call_args_list, [mock.call(1.0), mock.call(1.0)])

    def test_retry_delay_exceeding_budget_is_not_shortened(self):
        self.urlopen.side_effect = [self.http_error(self.rate_limit(16))]
        with self.assertRaisesRegex(RuntimeError, "budget"):
            self.client.fetch_messages("channel")
        self.sleep.assert_not_called()
        self.assertEqual(self.urlopen.call_count, 1)

    def test_cumulative_retry_delay_is_bounded(self):
        self.urlopen.side_effect = [self.http_error(self.rate_limit(8)) for _ in range(3)]
        with self.assertRaisesRegex(RuntimeError, "budget"):
            self.client.fetch_messages("channel")
        self.sleep.assert_called_once_with(8.0)
        self.assertEqual(self.urlopen.call_count, 2)

    def test_elapsed_request_time_consumes_retry_budget(self):
        def slow_response(*_args, **_kwargs):
            self.advance(14.0)
            return _Response({"messages": self.rate_limit(2)})

        self.urlopen.side_effect = slow_response
        with self.assertRaisesRegex(RuntimeError, "budget"):
            self.client.fetch_messages("channel")
        self.sleep.assert_not_called()
        self.assertEqual(self.urlopen.call_count, 1)

    def test_sleep_overshoot_does_not_start_another_request(self):
        self.sleep.side_effect = lambda _seconds: self.advance(16.0)
        self.urlopen.side_effect = [self.http_error(self.rate_limit(1)), _Response([])]
        with self.assertRaisesRegex(RuntimeError, "budget"):
            self.client.fetch_messages("channel")
        self.assertEqual(self.urlopen.call_count, 1)

    def test_zero_delay_has_a_positive_wait(self):
        self.urlopen.side_effect = [self.http_error(self.rate_limit(0)), _Response([])]
        self.assertEqual(self.client.fetch_messages("channel"), [])
        self.assertEqual(self.sleep.call_count, 1)
        self.assertGreater(self.sleep.call_args.args[0], 0)

    def test_invalid_or_missing_delay_fails_without_retry(self):
        invalid = (None, True, -1, float("nan"), float("inf"), float("-inf"),
                   "NaN", "inf", "-inf", "no delay", [], {})
        responses = [self.http_error({})]
        for delay in invalid:
            responses.extend((
                self.http_error(self.rate_limit(delay)),
                _Response({"messages": self.rate_limit(delay)}),
            ))
        responses.extend(
            self.http_error(self.rate_limit(1), headers={header: delay})
            for header in ("Retry-After", "X-RateLimit-Reset-After")
            for delay in ("", "-1", "NaN", "inf", "invalid")
        )
        for response in responses:
            with self.subTest(response=response):
                self.urlopen.reset_mock()
                self.urlopen.side_effect = [response]
                with self.assertRaisesRegex(RuntimeError, "delay"):
                    self.client.fetch_messages("channel")
                self.assertEqual(self.urlopen.call_count, 1)
        self.sleep.assert_not_called()

    def test_malformed_success_fails_with_status_and_bounded_body(self):
        bodies = (None, 1, "text", {}, {"other": []}, {"messages": None},
                  {"messages": {}}, {"messages": "x"}, ["bad"], {"messages": [None]},
                  {"messages": [{"id": "1"}, 2]})
        responses = [_Response(body) for body in bodies]
        responses.extend(_Response(None, raw=raw) for raw in (b"", b"not json", b"\xff", b"x" * 10000))
        for response in responses:
            with self.subTest(body=response.read()[:100]):
                self.urlopen.reset_mock()
                self.urlopen.side_effect = [response]
                with self.assertRaisesRegex(RuntimeError, "observed HTTP 200") as caught:
                    self.client.fetch_messages("channel")
                diagnostic = str(caught.exception)
                self.assertIn("body=", diagnostic)
                self.assertIn(response.read().decode("utf-8", "replace")[:20], diagnostic)
                self.assertLess(len(diagnostic), 800)
                self.assertEqual(self.urlopen.call_count, 1)
        self.sleep.assert_not_called()

    def test_ordinary_errors_are_not_inferred_from_text(self):
        for response in (
            _Response({"messages": {"message": "You are being rate limited."}}),
            _Response(self.rate_limit()),
            self.http_error(self.rate_limit(), status=503),
        ):
            with self.subTest(response=response):
                self.urlopen.reset_mock()
                self.urlopen.side_effect = [response]
                with self.assertRaises(RuntimeError):
                    self.client.fetch_messages("channel")
                self.assertEqual(self.urlopen.call_count, 1)
        self.sleep.assert_not_called()

    def test_rate_limit_without_delay_and_transport_errors_do_not_retry(self):
        for response, expected in (
            (self.http_error(None, raw=b"bad json"),
             "observed HTTP 429.*missing rate-limit delay.*bad json"),
            (urllib.error.URLError("offline transport failure"), "URL error.*offline transport failure"),
        ):
            with self.subTest(response=response):
                self.urlopen.reset_mock()
                self.urlopen.side_effect = [response]
                with self.assertRaisesRegex(RuntimeError, expected):
                    self.client.fetch_messages("channel")
                self.assertEqual(self.urlopen.call_count, 1)
        self.sleep.assert_not_called()

    def test_successful_raw_and_enveloped_lists(self):
        for messages in ([], [{"id": "10", "content": "ok"}], [{}]):
            for body in (messages, {"messages": messages}):
                with self.subTest(body=body):
                    self.urlopen.side_effect = [_Response(body)]
                    self.assertEqual(self.client.fetch_messages("channel"), messages)
        self.sleep.assert_not_called()

    def test_wait_preserves_fixed_cursor_and_same_id_edits_after_retry(self):
        initial = {"id": "10", "content": "Processing..."}
        final = {"id": "10", "content": "final", "edited_timestamp": "edited"}
        self.urlopen.side_effect = [
            _Response({"messages": [initial, {"id": "11", "content": "later"}]}),
            _Response({"messages": self.rate_limit()}),
            _Response([final]),
        ]
        found, observed = self.client.wait_for_message(
            "channel", predicate=lambda message: message.get("content") == "final",
            after_id="9", timeout_s=30, poll_interval_s=1,
        )
        self.assertEqual(found, final)
        self.assertEqual([message["content"] for message in observed], ["Processing...", "later", "final"])
        for call in self.urlopen.call_args_list:
            self.assertTrue(call.args[0].full_url.endswith("limit=100&after=9"))

    def test_wait_retries_lookup_transport_failures_within_the_step_deadline(self):
        marker = {"id": "10", "content": "[E2E:T2]"}
        wait = lambda: self.client.wait_for_message(  # noqa: E731
            "channel", predicate=lambda m: m["content"] == "[E2E:T2]", after_id="9", timeout_s=75, poll_interval_s=5)
        for failure in (TimeoutError("timed out"), urllib.error.URLError("refused"), self.http_error({}, status=504)):
            with self.subTest(failure=failure):
                self.urlopen.side_effect = [failure, _Response([marker])]
                self.assertEqual(wait()[0], marker)

        def stalled(*_args, **_kwargs):
            self.advance(15)
            raise TimeoutError("timed out")
        start, self.urlopen.side_effect = self.now, stalled
        with self.assertRaisesRegex(RuntimeError, r"^unobserved: fetch transport timeout \(4 failures, last=TimeoutError: timed out\)$"):
            wait()
        self.assertGreaterEqual(self.now - start, 75)
        # A successful lookup after the failures read the whole window, so absence is observed.
        self.urlopen.side_effect = [TimeoutError("timed out")] + [_Response([])] * 15
        self.assertEqual(wait(), (None, []))

    def test_post_operations_do_not_retry_rate_limits(self):
        client = DiscordClient(
            base_url="http://offline.invalid", handoff_to_agent="worker", handoff_from_agent="driver",
        )
        for operation in (client.send, client.send_control, client.send_prompt):
            with self.subTest(operation=operation):
                self.urlopen.reset_mock()
                self.urlopen.side_effect = [self.http_error(self.rate_limit())]
                with self.assertRaises((RuntimeError, urllib.error.HTTPError)):
                    operation("channel", "hello")
                self.assertEqual(self.urlopen.call_count, 1)
        self.sleep.assert_not_called()


if __name__ == "__main__":
    unittest.main()
