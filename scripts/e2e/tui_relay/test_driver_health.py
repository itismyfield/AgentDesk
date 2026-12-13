"""Unit tests for run_tui_relay health and mailbox safety guards (#2935)."""

from __future__ import annotations

import contextlib
import errno
import http.client
import io
import json
import re
import stat
import subprocess
import sys
import tempfile
import threading
import unittest
import urllib.error
from argparse import Namespace
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import Mock, patch

ROOT = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(ROOT / "scripts" / "e2e"))

import run_tui_relay as driver  # noqa: E402
from tui_relay import assertions, normal_intake_evidence as e36  # noqa: E402
from tui_relay.tests.restart_guard_cases import RestartObservationGuard  # noqa: E402, F401
from tui_relay.tests.marker_identity_cases import MarkerIdentity, MarkerMismatch  # noqa: E402, F401
PROVIDER = assertions.provider_bot_id("claude")
NOTIFY = "1481522187197218816"


class E36DriverContract(unittest.TestCase):
    def run_e36(self, *, fault=None, mutate=None):
        scenario = driver.wait_timeout.expand_markers(driver.yaml.safe_load((ROOT / "tests/e2e/tui_relay/scenarios/E-36-normal-intake-sequential-ten.yaml").read_text()), "offline")
        clock, trace, sent, first, sink = [92.0], [], [], {}, {}
        state = {"qa_done": False, "qb_done": False}
        args = Namespace(cell="claude-tui", channel_id="42", thread_channel_id=None, base_url="http://offline.invalid",
                         dry_run=False, reset_before_each=False, hard_reset_session_each=False, allow_destructive=False,
                         phase_deadline_s=3540, filter="E-36", _e36_phase_started=92.0,
                         final_refetches=2, final_refetch_interval_s=1, e36_intake_log="/offline/log")
        if mutate:
            mutate(args)
        outer = self

        class InertEvidence(e36.Evidence):
            def __init__(self, d, a, channel, record):
                self.d, self.args, self.channel, self.record = d, a, channel, record
                self.path, self.root = Path(a.queue_runtime_root) / "source", Path(a.queue_runtime_root)
                self.log, self.session = self.path, "offline-session"
                state["record"] = record
                if fault == "unreadable":
                    raise ValueError("INFO unavailable")
            def admission(self, request):
                request["admission"] = {"user_msg_id": int(request["inbound_message_id"])}
            def idle(self):
                return {"status": "idle"}
            def watcher(self):
                return {"unread_bytes": 0, "has_pending_queue": False}
            def join(self, request):
                key = request["request_key"]
                outer.assertIn(("completion_pass", key), trace)
                trace.append(("join", key))
                clock[0] += 12
                if fault == "idle_native_replay" and state.get("idle_returned"):
                    e36.native_chain(self.path, request["native_before"], request, "offline-session")
                if key == "S10" and fault in {"deadline", "handler_deadline"}:
                    if fault == "handler_deadline":
                        raise assertions.AssertionError("observed product failure before handler deadline")
                    raise driver.PhaseDeadlineExpired("offline E36 deadline")
                request["native"] = {"input_id": request["inbound_message_id"], "input_locator": {"start": len(sent)}}
                state["qa_done"] |= key == "QA"
                state["qb_done"] |= key == "QB"
            def hold_input(self, request):
                request["hold_native"] = {"input": request["inbound_message_id"]}
            def queue(self, request, prior):
                outer.assertIn(("hold", prior["inbound_message_id"]), trace)
                if fault == "queue_unknown":
                    raise ValueError("exact QB commit unavailable")
                request["queue"] = {"active_prior_message_id": prior["inbound_message_id"]}

        def native(kind, text):
            return json.dumps({"type": kind, "sessionId": "offline-session", "message": {"content": text}}) + "\n"

        def send(client, channel, prompt):
            index = len(sent)
            trace.append(("send", scenario["steps"][index]["request_key"]))
            sent.append(prompt)
            if index == 11 and fault in {"sequential_late_poll", "queue_bypass"}:
                # QA's own turn transcript decides attribution: the bypass fixture injects QB's
                # input before QA's terminal body, the late-poll fixture leaves them ordered.
                qa_step, qb_step = scenario["steps"][10], scenario["steps"][11]
                text = lambda step, key: step[key].replace("{run_id}", "offline")  # noqa: E731
                turns = {"qa_in": native("user", text(qa_step, "send_discord_prompt")),
                         "qa_body": native("assistant", text(qa_step, "body_marker")),
                         "qb_in": native("user", text(qb_step, "send_discord_prompt")),
                         "qb_body": native("assistant", text(qb_step, "body_marker"))}
                order = (("qa_in", "qa_body", "qb_in", "qb_body") if fault == "sequential_late_poll"
                         else ("qa_in", "qb_in", "qb_body", "qa_body"))
                (Path(args.queue_runtime_root) / "source").write_text("".join(turns[k] for k in order))
            if fault == "ack" and index == 9:
                raise OSError("ack unknown")
            return {"id": str(100 + 10 * index)}

        def fetch(client, channel, **kwargs):
            rows = []
            for index, prompt in enumerate(sent):
                key = scenario["steps"][index]["request_key"]
                mid = 100 + 10 * index
                rows.append({"id": str(mid), "content": prompt, "author": {"id": assertions.OUR_BOT_ID, "bot": True}})
                if ((key == "QA" and len(sent) < 12)
                        or (key == "QB" and not state["qa_done"]
                            and fault not in {"sequential_late_poll", "queue_bypass"})):
                    continue
                marker = scenario["steps"][index]["body_marker"].replace("{run_id}", "offline")
                hold = (scenario["steps"][index].get("hold_marker") or "").replace("{run_id}", "offline")
                if key not in first:
                    first[key] = clock[0]
                    trace.append(("body", key))
                if not (fault == "deleted" and state["qb_done"] and key == "S01"):
                    rows.append({"id": str(mid + 1), "content": f"{hold}\n{marker}" if hold else marker,
                                 "author": {"id": NOTIFY if fault == "notify_author" else PROVIDER, "bot": True}})
                if fault == "page_duplicate" and key == "S01":
                    seen = state.get("page_dup_fetches", 0)
                    state["page_dup_fetches"] = seen + 1
                    rows.append({"id": str(mid + 9), "content": marker if seen == 0 else "edited away",
                                 "author": {"id": PROVIDER, "bot": True}})
                if clock[0] >= first[key] + 6:
                    rows.append({"id": str(mid + 2), "content": "✅ 응답 완료", "author": {"id": PROVIDER, "bot": True}})
            if fault == "idle_publication_replay" and state.get("idle_returned"):
                marker = scenario["steps"][0]["body_marker"].replace("{run_id}", "offline")
                rows.append({"id": "9999", "content": "late header\n" + marker, "author": {"id": PROVIDER, "bot": True}})
            if client.body_observations is not None:
                for row in rows:
                    if (body := assertions.relay_body(row)) is not None:
                        client.body_observations.setdefault(body, clock[0])
            return [r for r in rows if int(r["id"]) > int(kwargs.get("after_id") or 0)]

        original_assert, original_wait = driver.run_assertion, driver.wait_for_discord_text_with_tui_idle_draft_guard
        def scoped(spec, **kwargs):
            result = original_assert(spec, **kwargs)
            if "completion_chrome_after_body" in spec:
                marker = spec["completion_chrome_after_body"]["body_marker"]
                trace.append(("completion_pass", re.search(r":(S\d+|QA|QB)(?:\]|:)", marker)[1]))
            return result
        def wait(**kwargs):
            result = original_wait(**kwargs)
            if fault == "join_before_completion":
                trace.append(("forbidden_join", "S01"))
                clock[0] += 12
            return result
        def hold(**kwargs):
            trace.append(("hold", kwargs["expected_identity"]["user_msg_id"]))
            return {"provider_hold_observed": fault != "fast_terminal", "terminal_delivery_committed": fault == "fast_terminal"}
        def control(client, *args, **kwargs):
            state["controls"] = state.get("controls", 0) + 1
            if fault == "handler_deadline" and state["controls"] > 1:
                raise driver.PhaseDeadlineExpired("offline deadline inside existing handler")
            return {"id": "1"}

        def idle(**kwargs):
            state["idle_returned"] = True
            trace.append(("idle_return", None))
            if fault == "idle_native_replay":
                request = state["record"]["discord_prompt_records"][0]
                user = {"type": "user", "sessionId": "offline-session", "uuid": "input-1",
                        "message": {"content": request["prompt"]}}
                work = {"type": "assistant", "sessionId": "offline-session", "uuid": "work-1",
                        "message": {"content": request["body_marker"]}}
                rows = [user, work, {**user, "uuid": "input-2"}, {**work, "uuid": "work-2"}]
                (Path(args.queue_runtime_root) / "source").write_text("".join(json.dumps(row) + "\n" for row in rows))
            return {"status": "idle"}

        with tempfile.TemporaryDirectory() as root:
            args.queue_runtime_root = root
            (Path(root) / "source").write_text("")
            with (patch("socket.socket", side_effect=AssertionError("network forbidden")),
                  patch.object(e36, "Evidence", InertEvidence), patch.object(driver.time, "monotonic", side_effect=lambda: clock[0]),
                  patch.object(driver.time, "sleep", side_effect=lambda t: clock.__setitem__(0, clock[0] + t)),
                  patch.object(driver.discord.DiscordClient, "send", send), patch.object(driver.discord.DiscordClient, "fetch_messages", fetch),
                  patch.object(driver.discord.DiscordClient, "send_control", control),
                  patch.object(driver.discord.DiscordClient, "send_prompt", side_effect=AssertionError("headless forbidden")),
                  patch.object(driver, "wait_for_provider_hold_state", side_effect=hold), patch.object(driver, "run_assertion", side_effect=scoped),
                  patch.object(driver, "wait_for_discord_text_with_tui_idle_draft_guard", side_effect=wait),
                  patch.object(driver, "assert_cell_idle", side_effect=idle),
                  patch.object(driver, "reset_channel_state", side_effect=AssertionError("reset forbidden"))):
                try:
                    result = driver.run_scenario(scenario, args=args, run_id="offline",
                        client=driver.discord.DiscordClient(args.base_url), partial_result_sink=sink)
                except driver.PhaseDeadlineExpired:
                    result = sink["result"]
        return result, trace, sent, state

    def test_actual_yaml_twelve_normal_inputs_and_immediate_completion(self):
        result, trace, sent, state = self.run_e36()
        self.assertEqual(result["status"], "pass", result)
        self.assertEqual(len(sent), 12)
        self.assertTrue(all("{run_id}" not in text for text in sent))
        self.assertIs(result["discord_prompt_records"], state["record"]["discord_prompt_records"])
        self.assertLess(trace.index(("hold", "200")), trace.index(("send", "QB")))
        self.assertLess(trace.index(("completion_pass", "S01")), trace.index(("join", "S01")))
        self.assertEqual(result["completion_rechecks"][0]["refetches"], 3)
        self.assertEqual(result["completion_rechecks"][0]["deadline_at"], 110)

    def test_final_idle_replays_are_revalidated_before_acceptance(self):
        for fault, reason in (("idle_publication_replay", "publication"), ("idle_native_replay", "repeated native")):
            with self.subTest(fault=fault):
                result, trace, sent, _ = self.run_e36(fault=fault)
                self.assertEqual(len(sent), 12)
                self.assertIn(("idle_return", None), trace)
                self.assertIn(("join", "S01"), trace[trace.index(("idle_return", None)) + 1:])
                self.assertEqual(result["status"], "fail", result)
                self.assertEqual(result["failure_attribution"]["source"], "assertion")
                self.assertIn(reason, result["reason"])
                self.assertNotEqual(result["e36_acceptance"]["queued_followup"], "pass")

    def test_notify_bot_body_never_completes_an_e36_request(self):
        with patch.object(driver, "_raise_if_tui_prompt_stuck_while_idle"):
            result, trace, sent, _ = self.run_e36(fault="notify_author")
        self.assertEqual(result["status"], "fail", result)
        self.assertEqual(result["failure_attribution"]["source"], "assertion")
        self.assertIn("E36 response missing", result["reason"])
        self.assertEqual(len(sent), 1)
        self.assertNotIn(("join", "S01"), trace)

    def test_swapped_join_order_is_real_driver_zero_refetch_red(self):
        result, _, sent, _ = self.run_e36(fault="join_before_completion")
        self.assertEqual(result["status"], "fail")
        self.assertEqual(len(sent), 1)
        self.assertEqual(result["completion_rechecks"][0]["refetches"], 0)
        self.assertEqual(result["completion_rechecks"][0]["outcome"], "EXHAUSTED")

    def test_late_poll_of_two_ordered_turns_passes_but_early_qb_execution_fails(self):
        # Both fixtures show QA's and QB's completions on the same poll, before the harness
        # joined QA; only native order separates the product defect from a slow observation.
        passing, trace, sent, state = self.run_e36(fault="sequential_late_poll")
        self.assertEqual(len(sent), 12)
        self.assertLess(trace.index(("body", "QB")), trace.index(("join", "QA")))
        self.assertEqual(passing["status"], "pass", passing)
        self.assertEqual(passing["e36_acceptance"]["queued_followup"], "pass")
        requests = passing["discord_prompt_records"]
        self.assertEqual(requests[10]["queued_followup_order"]["qb_first_body_id"], 211)
        self.assertEqual([requests[10]["completion_message_id"], requests[11]["completion_message_id"]],
                         ["202", "212"])
        result, trace, sent, state = self.run_e36(fault="queue_bypass")
        self.assertEqual((len(sent), state["qa_done"]), (12, False))
        self.assertNotIn(("join", "QA"), trace)
        self.assertEqual(result["status"], "fail", result)
        self.assertEqual(result["failure_attribution"]["source"], "assertion")
        self.assertNotEqual(result["failure_attribution"].get("classification"), "unevaluable")
        self.assertIn("ownership ambiguous", result["reason"])
        bypass = result["discord_prompt_records"]
        self.assertLess(bypass[10]["queued_followup_order"]["qb_input_start"],
                        bypass[10]["queued_followup_order"]["qa_body_end"])
        self.assertTrue(bypass[10]["hold_native"])
        self.assertEqual(bypass[11]["queue"]["active_prior_message_id"], bypass[10]["inbound_message_id"])
        self.assertNotEqual(result["e36_acceptance"]["queued_followup"], "pass")

    def test_duplicate_in_the_matched_fetch_page_survives_a_later_edit(self):
        result, _, sent, _ = self.run_e36(fault="page_duplicate")
        self.assertEqual(len(sent), 12)
        self.assertEqual(result["status"], "fail", result)
        self.assertEqual(result["failure_attribution"]["source"], "assertion")
        self.assertIn("edited duplicate", result["reason"])

    def test_unknown_ack_deadline_and_queue_keep_bound_partial_records(self):
        for fault, attempts in (("ack", 10), ("deadline", 10), ("handler_deadline", 10), ("queue_unknown", 12)):
            with self.subTest(fault=fault):
                result, _, sent, state = self.run_e36(fault=fault)
                self.assertEqual(result["failure_attribution"]["classification"], "unevaluable", result)
                self.assertEqual(len(sent), attempts)
                self.assertIs(result["discord_prompt_records"], state["record"]["discord_prompt_records"])
                if fault == "ack":
                    self.assertNotIn("inbound_message_id", result["discord_prompt_records"][-1])
                if fault == "handler_deadline":
                    self.assertIn("prior:", result["reason"])

    def test_exhausted_whole_phase_reserve_stops_before_next_send(self):
        result, _, sent, _ = self.run_e36(mutate=lambda args: setattr(args, "_e36_phase_started", -3300))
        self.assertEqual(result["failure_attribution"]["classification"], "unevaluable")
        self.assertEqual(sent, [])
        self.assertEqual(result["e36_acceptance"]["budget_exhausted_stage"], "S01")

    def test_guard_fast_terminal_and_deleted_final_body_do_not_pass(self):
        for fault in ("unreadable", "fast_terminal", "deleted"):
            with self.subTest(fault=fault):
                result, _, sent, _ = self.run_e36(fault=fault)
                self.assertEqual(result["status"], "fail", result)
                self.assertEqual(len(sent), 0 if fault == "unreadable" else 11 if fault == "fast_terminal" else 12)
        for name, value in (("reset_before_each", True), ("phase_deadline_s", None), ("phase_deadline_s", 3600)):
            result, _, sent, _ = self.run_e36(mutate=lambda args: setattr(args, name, value))
            self.assertEqual(result["status"], "fail")
            self.assertEqual(sent, [])


class FakeResponse:
    def __init__(self, status: int, payload: object):
        self.status = status
        self._body = json.dumps(payload).encode("utf-8")
        self.closed = False

    def __enter__(self):
        return self

    def __exit__(self, *exc):
        self.close()
        return False

    def close(self):
        self.closed = True

    def read(self) -> bytes:
        return self._body


class FakeRawResponse:
    def __init__(self, status: int, body: str | bytes):
        self.status = status
        self._body = body if isinstance(body, bytes) else body.encode("utf-8")

    def __enter__(self):
        return self

    def __exit__(self, *exc):
        return False

    def read(self) -> bytes:
        return self._body


def _fake_urlopen_for(payloads_by_path):
    def fake_urlopen(request, timeout=0):  # noqa: ARG001
        url = getattr(request, "full_url", str(request))
        for path, payloads in sorted(
            payloads_by_path.items(), key=lambda item: len(item[0]), reverse=True
        ):
            if path in url:
                if len(payloads) > 1:
                    item = payloads.pop(0)
                else:
                    item = payloads[0]
                if isinstance(item, BaseException):
                    raise item
                status, payload = item
                if isinstance(payload, (bytes, str)):
                    return FakeRawResponse(status, payload)
                return FakeResponse(status, payload)
        raise AssertionError(f"unexpected URL: {url}")

    return fake_urlopen


def _health_detail(*mailboxes: dict, status: str = "healthy") -> dict:
    return {
        "status": status,
        "ok": status == "healthy",
        "fully_recovered": status == "healthy",
        "global_active": 0,
        "global_finalizing": 0,
        "mailboxes": list(mailboxes),
    }


def _idle_mailbox(channel_id: str = "42", provider: str = "codex") -> dict:
    return {
        "provider": provider,
        "channel_id": channel_id,
        "agent_turn_status": "idle",
        "has_cancel_token": False,
        "queue_depth": 0,
        "queue_holds_input": False,
        "recovery_started": False,
        "active_user_message_id": None,
        "inflight_state_present": False,
        "active_dispatch_present": False,
        "relay_stall_state": "healthy",
        "relay_health": {
            "provider": provider,
            "channel_id": int(channel_id),
            "active_turn": "none",
            "bridge_inflight_present": False,
            "mailbox_has_cancel_token": False,
            "mailbox_active_user_msg_id": None,
            "queue_depth": 0,
            "pending_discord_callback_msg_id": None,
            "pending_thread_proof": False,
            "stale_thread_proof": False,
            "desynced": False,
        },
    }


def _busy_mailbox(channel_id: str = "99", provider: str = "claude") -> dict:
    mailbox = _idle_mailbox(channel_id=channel_id, provider=provider)
    mailbox.update(
        {
            "agent_turn_status": "active",
            "has_cancel_token": True,
            "queue_depth": 1,
            "active_user_message_id": 1510404747188768880,
            "inflight_state_present": True,
            "relay_stall_state": "tmux_alive_relay_dead",
        }
    )
    mailbox["relay_health"].update(
        {
            "active_turn": "foreground",
            "bridge_inflight_present": True,
            "mailbox_has_cancel_token": True,
            "mailbox_active_user_msg_id": 1510404747188768880,
            "queue_depth": 1,
            "pending_discord_callback_msg_id": 1510408165194203269,
            "desynced": True,
        }
    )
    return mailbox


class AgentModeContract(unittest.TestCase):
    def test_load_scenarios_requires_agent_mode_metadata(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "missing.yaml"
            path.write_text(
                """
id: E-X
cells: [codex-tui]
steps: []
assertions: []
""",
                encoding="utf-8",
            )

            with self.assertRaises(ValueError) as ctx:
                driver.load_scenarios(Path(tmp), cell="codex-tui")

        self.assertIn("agent_mode", str(ctx.exception))

    def test_load_scenarios_rejects_none_metadata_for_real_prompt(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "mismatch.yaml"
            path.write_text(
                """
id: E-X
agent_mode: none
cells: [codex-tui]
steps:
  - send_prompt: "hello"
assertions: []
""",
                encoding="utf-8",
            )

            with self.assertRaises(ValueError) as ctx:
                driver.load_scenarios(Path(tmp), cell="codex-tui")

        self.assertIn("declares agent_mode='none'", str(ctx.exception))
        self.assertIn("plan 'real_live'", str(ctx.exception))

    def test_load_scenarios_requires_coverage_class_metadata(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "missing-coverage.yaml"
            path.write_text(
                """
id: E-X
agent_mode: real_live
cells: [codex-tui]
steps:
  - send_prompt: "hello"
assertions: []
""",
                encoding="utf-8",
            )

            with self.assertRaises(ValueError) as ctx:
                driver.load_scenarios(Path(tmp), cell="codex-tui")

        self.assertIn("coverage_class", str(ctx.exception))

    def test_load_scenarios_rejects_live_coverage_for_fixture_lane(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "mismatch-coverage.yaml"
            path.write_text(
                """
id: E-X
agent_mode: none
coverage_class: live
cells: [codex-tui]
execution: fixture
steps:
  - replay_fixture:
      kind: codex_modern_schema
      provider: codex
      frames: []
assertions: []
""",
                encoding="utf-8",
            )

            with self.assertRaises(ValueError) as ctx:
                driver.load_scenarios(Path(tmp), cell="codex-tui")

        self.assertIn("declares coverage_class='live'", str(ctx.exception))
        self.assertIn("plan 'fixture'", str(ctx.exception))

    def test_required_agent_mode_gate_fails_shallower_scenario(self):
        class FakeClient:
            base_url = "http://agentdesk.test"

        args = Namespace(
            cell="codex-tui",
            channel_id="42",
            thread_channel_id=None,
            reset_before_each=False,
            dry_run=False,
            queue_runtime_root="/tmp/agentdesk-e2e-test-runtime",
            hard_reset_session_each=False,
            allow_destructive=False,
            required_agent_mode="controlled",
        )
        scenario = {"id": "E-X", "agent_mode": "none", "steps": [], "assertions": []}

        result = driver.run_scenario(
            scenario,
            args=args,
            run_id="run-1",
            client=FakeClient(),  # type: ignore[arg-type]
        )

        self.assertEqual(result["status"], "fail")
        self.assertEqual(result["failure_attribution"]["source"], "agent_mode_gate")

    def test_declared_destructive_scenarios_require_full_opt_in_chain(self):
        class FakeClient:
            base_url = "http://agentdesk.test"

        enabled_features = "two_message_panel,e2e_discord_control"
        for scenario_id in ("E-32", "E-33", "E-34"):
            scenario = {
                "id": scenario_id,
                "agent_mode": "real_live",
                "coverage_class": "live",
                "destructive": True,
                "requires_features": ["two_message_panel", "e2e_discord_control"],
                "steps": [{"send_prompt": "never"}],
                "assertions": [],
            }
            for allow_flag, allow_env in ((False, "1"), (True, None)):
                args = Namespace(
                    cell="claude-tui",
                    channel_id="42",
                    thread_channel_id=None,
                    reset_before_each=False,
                    dry_run=False,
                    queue_runtime_root="/tmp/agentdesk-e2e-test-runtime",
                    hard_reset_session_each=False,
                    allow_destructive=allow_flag,
                    required_agent_mode=None,
                    required_coverage_class=None,
                )
                environment = {"AGENTDESK_E2E_FEATURES": enabled_features}
                if allow_env is not None:
                    environment["AGENTDESK_E2E_ALLOW_DESTRUCTIVE"] = allow_env
                with self.subTest(
                    scenario=scenario_id,
                    allow_flag=allow_flag,
                    allow_env=allow_env,
                ), patch.dict("run_tui_relay.os.environ", environment, clear=True):
                    result = driver.run_scenario(
                        scenario,
                        args=args,
                        run_id="run-1",
                        client=FakeClient(),  # type: ignore[arg-type]
                    )

                self.assertEqual(result["status"], "skipped")
                self.assertEqual(
                    result["failure_attribution"]["source"], "destructive_gate"
                )

    def test_required_feature_gate_skips_explicitly_disabled_destructive_scenario(self):
        class FakeClient:
            base_url = "http://agentdesk.test"

        args = Namespace(
            cell="claude-tui",
            channel_id="42",
            thread_channel_id=None,
            reset_before_each=False,
            dry_run=False,
            queue_runtime_root="/tmp/agentdesk-e2e-test-runtime",
            hard_reset_session_each=False,
            allow_destructive=True,
            required_agent_mode=None,
            required_coverage_class=None,
        )
        scenario = {
            "id": "E-33",
            "agent_mode": "real_live",
            "coverage_class": "live",
            "destructive": True,
            "requires_features": ["two_message_panel", "e2e_discord_control"],
            "steps": [{"send_prompt": "never"}],
            "assertions": [],
        }

        with patch.dict("run_tui_relay.os.environ", {"AGENTDESK_E2E_FEATURES": ""}, clear=True):
            result = driver.run_scenario(
                scenario,
                args=args,
                run_id="run-1",
                client=FakeClient(),  # type: ignore[arg-type]
            )

        self.assertEqual(result["status"], "skipped")
        self.assertEqual(result["failure_attribution"]["source"], "feature_gate")
        self.assertIn("e2e_discord_control", result["reason"])
        self.assertIn("two_message_panel", result["reason"])

    def test_required_coverage_class_gate_fails_fixture_scenario(self):
        class FakeClient:
            base_url = "http://agentdesk.test"

        args = Namespace(
            cell="codex-tui",
            channel_id="42",
            thread_channel_id=None,
            reset_before_each=False,
            dry_run=True,
            queue_runtime_root="/tmp/agentdesk-e2e-test-runtime",
            hard_reset_session_each=False,
            allow_destructive=False,
            required_coverage_class="live",
        )
        scenario = {
            "id": "E-X",
            "agent_mode": "none",
            "coverage_class": "fixture",
            "execution": "fixture",
            "steps": [],
            "assertions": [],
        }

        result = driver.run_scenario(
            scenario,
            args=args,
            run_id="run-1",
            client=FakeClient(),  # type: ignore[arg-type]
        )

        self.assertEqual(result["status"], "fail")
        self.assertEqual(result["coverage_class"], "fixture")
        self.assertEqual(result["failure_attribution"]["source"], "coverage_class_gate")
        self.assertIn("declares fixture", result["reason"])

    def test_required_agent_mode_gate_fails_skipped_scenario_with_no_actual_mode(self):
        class FakeClient:
            base_url = "http://agentdesk.test"

        args = Namespace(
            cell="claude-tui",
            channel_id="42",
            thread_channel_id=None,
            reset_before_each=False,
            dry_run=False,
            queue_runtime_root="/tmp/agentdesk-e2e-test-runtime",
            hard_reset_session_each=False,
            allow_destructive=False,
            required_agent_mode="controlled",
        )
        scenario = {
            "id": "E-16",
            "agent_mode": "controlled",
            "skip_reason": "stub until runtime hook exists",
            "steps": [],
            "assertions": [],
        }

        result = driver.run_scenario(
            scenario,
            args=args,
            run_id="run-1",
            client=FakeClient(),  # type: ignore[arg-type]
        )

        self.assertEqual(result["status"], "fail")
        self.assertEqual(result["agent_mode_actual"], "none")
        self.assertEqual(result["failure_attribution"]["source"], "agent_mode_gate")
        self.assertIn("observed agent_mode_actual=none", result["reason"])

    def test_controlled_execution_metadata_without_evidence_records_none_actual_mode(self):
        class FakeClient:
            base_url = "http://agentdesk.test"

            def __init__(self):
                self.next_id = 100

            def send_control(self, channel_id, content):  # noqa: ARG002
                self.next_id += 1
                return {"id": str(self.next_id)}

            def fetch_messages(self, channel_id, *, after_id=None, limit=100):  # noqa: ARG002
                return []

        args = Namespace(queue_runtime_root="/tmp/agentdesk-e2e-test-runtime")
        scenario = {
            "id": "E-X",
            "agent_mode": "controlled",
            "execution": "controlled",
            "steps": [],
            "assertions": [],
        }

        with patch("run_tui_relay.time.sleep"), patch(
            "run_tui_relay.assert_cell_idle",
            return_value={"ok": True, "mailbox": "idle"},
        ):
            record = driver.run_one_cell(
                scenario=scenario,
                cell="codex-tui",
                channel_id="42",
                client=FakeClient(),  # type: ignore[arg-type]
                run_id="run-1",
                dry_run=False,
                args=args,
            )

        self.assertEqual(record["agent_mode_actual"], "none")
        self.assertFalse(record["real_provider_contacted"])
        self.assertFalse(record["agent_mode_contract"]["satisfied"])

    def test_controlled_harness_step_records_controlled_actual_mode(self):
        class FakeClient:
            base_url = "http://agentdesk.test"

            def __init__(self):
                self.next_id = 100

            def send_control(self, channel_id, content):  # noqa: ARG002
                self.next_id += 1
                return {"id": str(self.next_id)}

            def fetch_messages(self, channel_id, *, after_id=None, limit=100):  # noqa: ARG002
                return []

        args = Namespace(queue_runtime_root="/tmp/agentdesk-e2e-test-runtime")
        scenario = {
            "id": "E-X",
            "agent_mode": "controlled",
            "execution": "controlled",
            "steps": [{"assert_health": {}}],
            "assertions": [],
        }

        with (
            patch("run_tui_relay.time.sleep"),
            patch("run_tui_relay.assert_health", return_value={"status": "healthy"}),
            patch(
                "run_tui_relay.assert_cell_idle",
                return_value={"ok": True, "mailbox": "idle"},
            ),
        ):
            record = driver.run_one_cell(
                scenario=scenario,
                cell="codex-tui",
                channel_id="42",
                client=FakeClient(),  # type: ignore[arg-type]
                run_id="run-1",
                dry_run=False,
                args=args,
            )

        self.assertEqual(record["agent_mode_actual"], "controlled")
        self.assertEqual(record["controlled_harness_evidence"], ["assert_health"])
        self.assertFalse(record["real_provider_contacted"])
        self.assertTrue(record["agent_mode_contract"]["satisfied"])


class DiscordE2eControlClient(unittest.TestCase):
    def test_delete_and_inject_use_e2e_control_endpoints(self):
        captured: list[tuple[str, str, dict]] = []

        def fake_urlopen(request, timeout=0):  # noqa: ANN001, ARG001
            captured.append(
                (
                    request.get_method(),
                    request.full_url,
                    json.loads(request.data.decode("utf-8")),
                )
            )
            return FakeResponse(200, {"ok": True})

        from tui_relay.discord import DiscordClient  # noqa: PLC0415

        client = DiscordClient("http://agentdesk.test")
        with patch("tui_relay.discord.urllib.request.urlopen", fake_urlopen):
            client.delete_message("42", "99", provider="claude")
            client.inject_failure("42", provider="claude", operation="send", count=2)
            client.clear_failure("42", provider="claude", operation="send")

        self.assertEqual(captured[0][0], "DELETE")
        self.assertTrue(captured[0][1].endswith("/api/e2e/discord/channels/42/messages/99"))
        self.assertEqual(captured[0][2], {"provider": "claude"})
        self.assertEqual(captured[1][0], "POST")
        self.assertTrue(captured[1][1].endswith("/api/e2e/discord/failures"))
        self.assertEqual(captured[1][2]["count"], 2)
        self.assertEqual(captured[2][0], "DELETE")


class HealthWait(unittest.TestCase):
    def test_wait_for_health_requires_json_healthy_not_just_http_200(self):
        degraded = {
            "status": "degraded",
            "ok": False,
            "degraded": True,
            "fully_recovered": False,
        }
        healthy = {"status": "healthy", "ok": True, "fully_recovered": True}
        payloads = {"/api/health": [(200, degraded), (200, healthy)]}

        with patch("run_tui_relay.urllib.request.urlopen", _fake_urlopen_for(payloads)):
            driver.wait_for_health("http://agentdesk.test", timeout_s=1, poll_interval_s=0)

    @patch("run_tui_relay.time.monotonic", side_effect=(0, 0, 1))
    @patch("run_tui_relay.time.sleep")
    def test_wait_for_health_times_out_on_degraded_payload(self, _sleep, _clock):
        degraded = {
            "status": "degraded",
            "ok": False,
            "degraded": True,
            "fully_recovered": False,
        }
        payloads = {"/api/health": [(200, degraded)]}

        with patch("run_tui_relay.urllib.request.urlopen", _fake_urlopen_for(payloads)):
            with self.assertRaises(assertions.AssertionError) as ctx:
                driver.wait_for_health(
                    "http://agentdesk.test",
                    timeout_s=0.01,
                    poll_interval_s=0.01,
                )
        self.assertIn("status=degraded", str(ctx.exception))

    @patch("run_tui_relay.time.monotonic", side_effect=(0, 0, 1))
    @patch("run_tui_relay.time.sleep")
    def test_wait_for_health_preserves_non_json_body_in_timeout(self, _sleep, _clock):
        payloads = {"/api/health": [(200, "not-json-body")]}

        with patch("run_tui_relay.urllib.request.urlopen", _fake_urlopen_for(payloads)):
            with self.assertRaises(assertions.AssertionError) as ctx:
                driver.wait_for_health(
                    "http://agentdesk.test",
                    timeout_s=0.01,
                    poll_interval_s=0.01,
                )
        message = str(ctx.exception)
        self.assertIn("non-JSON", message)
        self.assertIn("not-json-body", message)

    def test_wait_for_discord_text_accepts_direct_input_reply_body(self):
        class FakeClient:
            base_url = "http://agentdesk.test"

            def fetch_messages(self, channel_id, *, after_id=None, limit=100):  # noqa: ARG002
                return [
                    {
                        "id": "2",
                        "content": "[E2E:E21:HEAD]\nDIRECT_E21_OK\n[E2E:E21:TAIL]",
                        "author": {"id": "999", "bot": True},
                        "type": 19,
                    }
                ]

        found, observed = driver.wait_for_discord_text_with_tui_idle_draft_guard(
            client=FakeClient(),  # type: ignore[arg-type]
            channel_id="42",
            cell="claude-tui",
            after_id="1",
            needle="[E2E:E21:TAIL]",
            prompt="direct input prompt",
            thread_channel_id=None,
            timeout_s=1,
            debug_label="E-21::wait_for_tail",
        )

        self.assertIsNotNone(found)
        self.assertEqual(found["type"], 19)
        self.assertEqual(len(observed), 1)


class RestartGuard(unittest.TestCase):
    def test_foreign_active_mailbox_blocks_restart_even_when_sessions_empty(self):
        payloads = {
            "/api/health/detail": [(503, _health_detail(_busy_mailbox(), status="unhealthy"))],
            "/api/sessions": [(200, {"sessions": []})],
        }

        with patch("run_tui_relay.urllib.request.urlopen", _fake_urlopen_for(payloads)):
            with self.assertRaises(assertions.AssertionError) as ctx:
                driver._guard_no_foreign_active_turns(  # noqa: SLF001
                    "http://agentdesk.test",
                    "42",
                    "codex-tui",
                )
        message = str(ctx.exception)
        self.assertIn("claude:99", message)
        self.assertIn("inflight_state_present=true", message)
        self.assertIn("relay_stall_state=tmux_alive_relay_dead", message)

    def test_foreign_guard_fails_closed_with_context_on_health_read_error(self):
        payloads = {
            "/api/health/detail": [urllib.error.URLError("connection refused")],
        }

        with patch("run_tui_relay.urllib.request.urlopen", _fake_urlopen_for(payloads)):
            with self.assertRaises(assertions.AssertionError) as ctx:
                driver._guard_no_foreign_active_turns(  # noqa: SLF001
                    "http://agentdesk.test",
                    "42",
                    "codex-tui",
                )
        message = str(ctx.exception)
        self.assertIn("unable to read /api/health/detail", message)
        self.assertIn("connection refused", message)

    def test_current_channel_active_mailbox_is_not_foreign(self):
        payloads = {
            "/api/health/detail": [
                (
                    503,
                    _health_detail(
                        _busy_mailbox("42", provider="codex"),
                        status="unhealthy",
                    ),
                )
            ],
            "/api/sessions": [(200, {"sessions": []})],
        }

        with patch("run_tui_relay.urllib.request.urlopen", _fake_urlopen_for(payloads)):
            driver._guard_no_foreign_active_turns(  # noqa: SLF001
                "http://agentdesk.test",
                "42",
                "codex-tui",
            )

    def test_current_cell_transient_global_finalizing_is_polled_until_drained(self):
        payloads = {
            "/api/health/detail": [
                (
                    503,
                    {
                        **_health_detail(
                            _idle_mailbox("42", provider="codex"),
                            status="degraded",
                        ),
                        "global_finalizing": 1,
                    },
                ),
                (200, _health_detail(_idle_mailbox("42", provider="codex"))),
            ],
            "/api/sessions": [(200, {"sessions": []})],
        }

        with (
            patch("run_tui_relay.urllib.request.urlopen", _fake_urlopen_for(payloads)),
            patch("run_tui_relay.time.sleep", return_value=None) as sleep,
        ):
            driver._guard_no_foreign_active_turns(  # noqa: SLF001
                "http://agentdesk.test",
                "42",
                "codex-tui",
                finalizing_drain_timeout_s=1,
                poll_interval_s=0,
            )

        sleep.assert_called_once_with(0)

    def test_global_finalizing_that_does_not_drain_blocks_restart(self):
        payloads = {
            "/api/health/detail": [
                (
                    503,
                    {
                        **_health_detail(
                            _idle_mailbox("42", provider="codex"),
                            status="degraded",
                        ),
                        "global_finalizing": 1,
                    },
                )
            ],
            "/api/sessions": [(200, {"sessions": []})],
        }

        with patch("run_tui_relay.urllib.request.urlopen", _fake_urlopen_for(payloads)):
            with self.assertRaises(assertions.AssertionError) as ctx:
                driver._guard_no_foreign_active_turns(  # noqa: SLF001
                    "http://agentdesk.test",
                    "42",
                    "codex-tui",
                    finalizing_drain_timeout_s=0,
                    poll_interval_s=0,
                )

        self.assertIn("global_finalizing=1", str(ctx.exception))

    def test_health_detail_missing_mailboxes_includes_status_and_payload(self):
        payloads = {
            "/api/health/detail": [
                (503, {"status": "unhealthy", "error": "shape changed"})
            ],
        }

        with patch("run_tui_relay.urllib.request.urlopen", _fake_urlopen_for(payloads)):
            with self.assertRaises(assertions.AssertionError) as ctx:
                driver._read_health_detail("http://agentdesk.test")  # noqa: SLF001
        message = str(ctx.exception)
        self.assertIn("HTTP 503", message)
        self.assertIn("shape changed", message)


class PostScenarioIdle(unittest.TestCase):
    def test_assert_cell_idle_polls_until_mailbox_is_clean(self):
        payloads = {
            "/api/health/detail": [
                (503, _health_detail(_busy_mailbox("42", provider="codex"), status="unhealthy")),
                (200, _health_detail(_idle_mailbox("42", provider="codex"))),
            ]
        }

        with tempfile.TemporaryDirectory() as tmpdir:
            with patch("run_tui_relay.urllib.request.urlopen", _fake_urlopen_for(payloads)):
                result = driver.assert_cell_idle(
                    base_url="http://agentdesk.test",
                    channel_id="42",
                    cell="codex-tui",
                    runtime_root=Path(tmpdir),
                    timeout_s=1,
                    poll_interval_s=0,
                )
        self.assertEqual(result["status"], "idle")
        self.assertEqual(result["mailboxes_seen"], 1)

    def test_assert_cell_idle_captures_mailbox_idle_evidence(self):
        # #3797 (E-16): the idle invariant now carries the explicit
        # /api/health/detail field evidence that the tested mailbox released.
        payloads = {
            "/api/health/detail": [
                (200, _health_detail(_idle_mailbox("42", provider="claude")))
            ]
        }

        with tempfile.TemporaryDirectory() as tmpdir:
            with patch("run_tui_relay.urllib.request.urlopen", _fake_urlopen_for(payloads)):
                result = driver.assert_cell_idle(
                    base_url="http://agentdesk.test",
                    channel_id="42",
                    cell="claude-tui",
                    runtime_root=Path(tmpdir),
                    timeout_s=1,
                    poll_interval_s=0,
                )
        self.assertEqual(result["status"], "idle")
        self.assertTrue(result["queue_files_clear"])
        evidence = result["mailbox_idle_evidence"]
        self.assertEqual(evidence["agent_turn_status"], "idle")
        self.assertEqual(evidence["queue_depth"], 0)
        self.assertIs(evidence["queue_holds_input"], False)
        self.assertFalse(evidence["has_cancel_token"])
        self.assertFalse(evidence["inflight_state_present"])
        self.assertIsNone(evidence["active_user_message_id"])
        self.assertIsNone(evidence["relay_health"]["pending_discord_callback_msg_id"])

    @patch("run_tui_relay.time.sleep")
    def test_post_scenario_idle_uses_product_queue_verdict(self, _sleep):
        with tempfile.TemporaryDirectory() as root:
            runtime_root = Path(root)
            pending = runtime_root / "discord_pending_queue" / "claude" / "fixture" / "42.json"
            pending.parent.mkdir(parents=True)
            pending.write_text('{"version": 2, "items": [{"message_id": 1}]}')
            for verdict, error in ((False, None), (True, assertions.AssertionError),
                                   (None, driver.HarnessEvidenceError)):
                with self.subTest(verdict=verdict), patch.object(driver.time, "monotonic", side_effect=(0, 0, 1)):
                    mailbox = {**_idle_mailbox("42", provider="claude"), "queue_holds_input": verdict}
                    payloads = {"/api/health/detail": [(200, _health_detail(mailbox))]}
                    with patch("run_tui_relay.urllib.request.urlopen", _fake_urlopen_for(payloads)):
                        args = dict(base_url="http://agentdesk.test", channel_id="42", cell="claude-tui",
                                    runtime_root=runtime_root, timeout_s=0.01, poll_interval_s=0)
                        if error is None:
                            self.assertEqual(driver.assert_cell_idle(**args)["status"], "idle")
                        else:
                            with self.assertRaisesRegex(error, "queue_holds_input") as raised:
                                driver.assert_cell_idle(**args)
                            self.assertIs(type(raised.exception), error)

    def test_claude_tui_idle_draft_guard_detects_stuck_prompt(self):
        pane = "\n".join(
            [
                "✻ Baked for 10m 9s",
                "────────────────────────────────────────────────────────────────────────────",
                "❯\u00a0응답에 정확히 한 줄로 [E2E:E6:AFTER] 만 출력해줘.",
                "────────────────────────────────────────────────────────────────────────────",
                "  CLAUDE.md: 1, MCP: 2 │ Tools: 5 done",
                "  ⏵⏵ bypass permissions on",
            ]
        )
        payloads = {
            "/api/health/detail": [
                (200, _health_detail(_idle_mailbox("42", provider="claude")))
            ]
        }

        with (
            patch("run_tui_relay.urllib.request.urlopen", _fake_urlopen_for(payloads)),
            patch("run_tui_relay.tmux.capture_pane", return_value=pane),
        ):
            with self.assertRaises(assertions.AssertionError) as ctx:
                driver._raise_if_tui_prompt_stuck_while_idle(  # noqa: SLF001
                    base_url="http://agentdesk.test",
                    channel_id="42",
                    cell="claude-tui",
                    prompt="응답에 정확히 한 줄로 [E2E:E6:AFTER] 만 출력해줘.",
                    thread_channel_id=None,
                )

        self.assertIn("prompt remained in Claude TUI input buffer", str(ctx.exception))
        self.assertIn("mailbox", str(ctx.exception))

    def test_claude_tui_idle_draft_guard_ignores_busy_mailbox(self):
        payloads = {
            "/api/health/detail": [
                (503, _health_detail(_busy_mailbox("42", provider="claude")))
            ]
        }

        with (
            patch("run_tui_relay.urllib.request.urlopen", _fake_urlopen_for(payloads)),
            patch("run_tui_relay.tmux.capture_pane") as capture,
        ):
            driver._raise_if_tui_prompt_stuck_while_idle(  # noqa: SLF001
                base_url="http://agentdesk.test",
                channel_id="42",
                cell="claude-tui",
                prompt="응답에 정확히 한 줄로 [E2E:E6:AFTER] 만 출력해줘.",
                thread_channel_id=None,
            )

        capture.assert_not_called()

    def test_wait_timeout_diagnostics_preserve_body_truncation_evidence(self):
        window = assertions.Window(setup_marker_id="1")
        window.add(
            {
                "id": "2",
                "content": "-# ⌨️ final prompt",
                "author": {"id": "agentdesk", "bot": True},
                "type": 0,
            }
        )
        window.add(
            {
                "id": "3",
                "content": "[E2E:E21:HEAD]\nDIRECT_E21_OK",
                "author": {"id": "agentdesk", "bot": True},
                "type": 0,
            }
        )
        scenario = {
            "id": "E-21",
            "assertions": [
                {
                    "body_complete": {
                        "head": "[E2E:E21:HEAD]",
                        "tail": "[E2E:E21:TAIL]",
                    }
                }
            ],
        }
        payloads = {
            "/api/health/detail": [
                (200, _health_detail(_idle_mailbox("42", provider="claude")))
            ]
        }

        with (
            patch("run_tui_relay.urllib.request.urlopen", _fake_urlopen_for(payloads)),
            patch("run_tui_relay.tmux.capture_pane", return_value="❯\u00a0"),
        ):
            diagnostic = driver._collect_wait_timeout_diagnostics(  # noqa: SLF001
                base_url="http://agentdesk.test",
                channel_id="42",
                cell="claude-tui",
                scenario=scenario,
                thread_channel_id=None,
                after_id="1",
                wait_kind="relay",
                needle="[E2E:E21:TAIL]",
                prompt="final prompt",
                window=window,
            )

        self.assertEqual(
            diagnostic["classification"],
            "body_truncated_or_tail_missing_after_head",
        )
        self.assertTrue(
            diagnostic["marker_presence"]["[E2E:E21:HEAD]"]["relay"]
        )
        self.assertFalse(
            diagnostic["marker_presence"]["[E2E:E21:TAIL]"]["relay"]
        )
        self.assertEqual(diagnostic["tmux"]["prompt_draft_present"], False)

    @patch("run_tui_relay.time.monotonic", side_effect=(0, 0, 1))
    @patch("run_tui_relay.time.sleep")
    def test_assert_cell_idle_requires_matching_mailbox(self, _sleep, _clock):
        payloads = {"/api/health/detail": [(200, _health_detail())]}

        with tempfile.TemporaryDirectory() as tmpdir:
            with patch("run_tui_relay.urllib.request.urlopen", _fake_urlopen_for(payloads)):
                with self.assertRaises(assertions.AssertionError) as ctx:
                    driver.assert_cell_idle(
                        base_url="http://agentdesk.test",
                        channel_id="42",
                        cell="codex-tui",
                        runtime_root=Path(tmpdir),
                        timeout_s=0.01,
                        poll_interval_s=0.01,
                    )
        self.assertIn("no matching mailbox", str(ctx.exception))

    def test_assert_cell_idle_polls_through_transient_health_read_error(self):
        payloads = {
            "/api/health/detail": [
                urllib.error.URLError("temporary reset"),
                (200, _health_detail(_idle_mailbox("42", provider="codex"))),
            ]
        }

        with tempfile.TemporaryDirectory() as tmpdir:
            with patch("run_tui_relay.urllib.request.urlopen", _fake_urlopen_for(payloads)):
                result = driver.assert_cell_idle(
                    base_url="http://agentdesk.test",
                    channel_id="42",
                    cell="codex-tui",
                    runtime_root=Path(tmpdir),
                    timeout_s=1,
                    poll_interval_s=0,
                )
        self.assertEqual(result["status"], "idle")

    @patch("run_tui_relay.time.monotonic", side_effect=(0, 0, 1))
    @patch("run_tui_relay.time.sleep")
    def test_assert_cell_idle_fails_on_nonempty_placeholder_file(self, _sleep, _clock):
        payloads = {
            "/api/health/detail": [(200, _health_detail(_idle_mailbox("42", provider="codex")))]
        }

        with tempfile.TemporaryDirectory() as tmpdir:
            placeholder = (
                Path(tmpdir)
                / "discord_queued_placeholders"
                / "codex"
                / "token-a"
                / "42.json"
            )
            placeholder.parent.mkdir(parents=True)
            placeholder.write_text(json.dumps([{"message_id": "1510408165194203269"}]))
            with patch("run_tui_relay.urllib.request.urlopen", _fake_urlopen_for(payloads)):
                with self.assertRaises(assertions.AssertionError) as ctx:
                    driver.assert_cell_idle(
                        base_url="http://agentdesk.test",
                        channel_id="42",
                        cell="codex-tui",
                        runtime_root=Path(tmpdir),
                        timeout_s=0.01,
                        poll_interval_s=0.01,
                    )
        self.assertIn("queued_placeholders", str(ctx.exception))


E51_TIMEOUT = json.loads(
    (ROOT / "scripts/e2e/tui_relay/tests/fixtures/e51_codex_tui_20261024_wait_timeout.json")
    .read_text(encoding="utf-8")
)


def _e51_message(row: dict, **overrides) -> dict:
    """Rebuild a Discord message from the report's message summary."""
    message = {
        "id": row["id"],
        "type": row["type"],
        "content": row["content"],
        "author": {"id": row["author_id"], "bot": row["author_bot"]},
    }
    return {**message, **overrides}


def _e51_mailbox(**overrides) -> dict:
    """The 10-24 E-51 target mailbox as /api/health/detail reported it."""
    (summary,) = E51_TIMEOUT["target_mailboxes"]
    mailbox = {**_idle_mailbox(summary["channel_id"], provider=summary["provider"]), **{
        key: summary[key]
        for key in ("agent_turn_status", "queue_depth", "relay_stall_state")
    }}
    mailbox["relay_health"] = {**mailbox["relay_health"], **summary["relay_health"]}
    return {**mailbox, **overrides}


class WaitTimeoutClassification(unittest.TestCase):
    NEEDLE = E51_TIMEOUT["needle"]
    PROMPT, WATCHER_UNBOUND = E51_TIMEOUT["recent_raw"]

    def classify(self, *messages: dict, health) -> str:
        payloads = {"/api/health/detail": [health]}
        with (
            patch.object(assertions, "OUR_BOT_ID", self.PROMPT["author_id"]),
            patch("run_tui_relay.urllib.request.urlopen", _fake_urlopen_for(payloads)),
            patch("run_tui_relay.tmux.capture_pane", return_value="›"),
        ):
            window = assertions.Window(setup_marker_id="1")
            for message in messages:
                window.add(message)
            diagnostic = driver._collect_wait_timeout_diagnostics(  # noqa: SLF001
                base_url="http://agentdesk.test",
                channel_id=E51_TIMEOUT["channel_id"],
                cell=E51_TIMEOUT["cell"],
                scenario={"id": "E-51"},
                thread_channel_id=None,
                after_id=E51_TIMEOUT["after_id"],
                wait_kind="relay",
                needle=self.NEEDLE,
                prompt=None,
                window=window,
            )
        return diagnostic["classification"]

    def idle_health(self):
        return (200, _health_detail(_idle_mailbox(E51_TIMEOUT["channel_id"])))

    def test_marker_only_in_our_prompt_or_its_echo_is_not_filter_miss(self):
        prompt = _e51_message(self.PROMPT)
        echo = _e51_message(
            self.PROMPT, id="1563443349741117460", content=f"-# ⌨️ {self.PROMPT['content']}",
            author={"id": assertions.provider_bot_id("codex"), "bot": True},
        )
        self.assertEqual(
            self.classify(prompt, health=self.idle_health()), "no_direct_input_or_relay_evidence"
        )
        self.assertEqual(
            self.classify(prompt, echo, health=self.idle_health()),
            "direct_input_notified_no_tail_observed",
        )

    def test_filtered_provider_output_stays_filter_miss_while_queue_is_blocked(self):
        filtered = _e51_message(
            self.WATCHER_UNBOUND, id="1563443355663212700", content=f"✅ {self.NEEDLE}"
        )
        self.assertIsNone(assertions.relay_body(filtered))
        self.assertEqual(
            self.classify(
                _e51_message(self.PROMPT),
                _e51_message(self.WATCHER_UNBOUND),
                filtered,
                health=(200, _health_detail(_e51_mailbox(), status="degraded")),
            ),
            "relay_surface_filter_miss_raw_contains_needle",
        )

    def test_e51_report_events_classify_as_queue_blocked_not_started(self):
        messages = [_e51_message(row) for row in E51_TIMEOUT["recent_raw"]]
        self.assertEqual(
            self.classify(*messages, health=(200, _health_detail(_e51_mailbox(), status="degraded"))),
            "turn_not_started_queue_blocked",
        )

    def test_refusing_target_writer_names_the_cause_of_its_held_queue(self):
        row = {"provider": "codex", "channel_id": E51_TIMEOUT["channel_id"], "accepts": False, "hold_reason": "unready"}
        for hold, expected in (("unready", "turn_not_started_writer_not_ready"),
                               ("channel is not owned by O", "turn_not_started_queue_blocked")):
            with self.subTest(hold=hold):
                detail = {**_health_detail(_e51_mailbox()), "tui_o_writer_readiness": [{**row, "hold_reason": hold}]}
                self.assertEqual(self.classify(_e51_message(self.PROMPT), health=(200, detail)), expected)

    def test_stall_state_alone_marks_queue_blocked(self):
        mailbox = _e51_mailbox(queue_depth=0)
        self.assertEqual(
            self.classify(_e51_message(self.PROMPT), health=(200, _health_detail(mailbox))),
            "turn_not_started_queue_blocked",
        )

    def test_idle_queue_depth_alone_marks_queue_blocked(self):
        mailbox = _e51_mailbox(relay_stall_state="healthy")
        self.assertEqual(
            self.classify(_e51_message(self.PROMPT), health=(200, _health_detail(mailbox))),
            "turn_not_started_queue_blocked",
        )

    def test_unreadable_health_is_not_reported_as_no_queue_hold(self):
        prompt = _e51_message(self.PROMPT)
        unreadable = urllib.error.URLError("connection refused")
        self.assertEqual(
            self.classify(prompt, health=unreadable), "no_relay_evidence_queue_state_unknown"
        )
        self.assertEqual(
            self.classify(prompt, _e51_message(self.WATCHER_UNBOUND), health=unreadable),
            "turn_not_started_queue_blocked",
        )
        stale_notice = _e51_message(self.WATCHER_UNBOUND, id=str(int(E51_TIMEOUT["after_id"]) - 1))
        self.assertEqual(
            self.classify(prompt, stale_notice, health=self.idle_health()),
            "no_direct_input_or_relay_evidence",
        )


class ScenarioHealthProbe(unittest.TestCase):
    def test_assert_health_passes_with_status_and_counter_caps(self):
        payloads = {
            "/api/health/detail": [
                (200, _health_detail(_idle_mailbox("42", provider="codex")))
            ],
            "/api/health": [
                (
                    200,
                    {
                        "status": "healthy",
                        "ok": True,
                        "fully_recovered": True,
                        "degraded_reasons": [],
                    },
                )
            ],
        }

        with patch("run_tui_relay.urllib.request.urlopen", _fake_urlopen_for(payloads)):
            result = driver.assert_health(
                "http://agentdesk.test",
                {
                    "require_status": "healthy",
                    "forbid_degraded_reasons": ["global_active_counter_out_of_bounds"],
                    "global_active_max": 0,
                    "global_finalizing_max": 0,
                },
                channel_id="42", cell="codex-tui",
            )

        self.assertEqual(result["status"], "healthy")
        self.assertEqual(result["global_active"], 0)
        self.assertEqual(result["global_finalizing"], 0)

    def test_assert_health_fails_on_forbidden_reason_and_counter_cap(self):
        payloads = {
            "/api/health/detail": [
                (
                    503,
                    {
                        **_health_detail(_busy_mailbox("42", provider="codex")),
                        "global_active": 2,
                        "global_finalizing": 2,
                    },
                )
            ],
            "/api/health": [
                (
                    503,
                    {
                        "status": "unhealthy",
                        "ok": False,
                        "fully_recovered": False,
                        "degraded": True,
                        "degraded_reasons": [
                            "global_active_counter_out_of_bounds:raw=4"
                        ],
                    },
                )
            ],
        }

        with patch("run_tui_relay.urllib.request.urlopen", _fake_urlopen_for(payloads)):
            with self.assertRaises(assertions.AssertionError) as ctx:
                driver.assert_health(
                    "http://agentdesk.test",
                    {
                        "forbid_degraded_reasons": [
                            "global_active_counter_out_of_bounds"
                        ],
                        "global_active_max": 1,
                        "global_finalizing_max": 1,
                    },
                )

        message = str(ctx.exception)
        self.assertIn("forbidden_degraded_reasons", message)
        self.assertIn("global_active=2 > 1", message)
        self.assertIn("global_finalizing=2 > 1", message)

    def test_assert_health_fails_on_negative_global_counter(self):
        payloads = {
            "/api/health/detail": [
                (
                    200,
                    {
                        **_health_detail(_idle_mailbox("42", provider="codex")),
                        "global_active": -1,
                    },
                )
            ],
            "/api/health": [
                (
                    200,
                    {
                        "status": "healthy",
                        "ok": True,
                        "fully_recovered": True,
                        "degraded_reasons": [],
                    },
                )
            ],
        }

        with patch("run_tui_relay.urllib.request.urlopen", _fake_urlopen_for(payloads)):
            with self.assertRaises(assertions.AssertionError) as ctx:
                driver.assert_health(
                    "http://agentdesk.test",
                    {
                        "global_active_max": 0,
                        "global_finalizing_max": 0,
                    },
                    channel_id="42", cell="codex-tui",
                )

        self.assertIn("global_active=-1 < 0", str(ctx.exception))

    def test_assert_health_polls_until_public_health_recovers(self):
        payloads = {
            "/api/health/detail": [
                (
                    503,
                    {
                        **_health_detail(_idle_mailbox("42", provider="codex")),
                        "global_active": 1,
                        "global_finalizing": 1,
                    },
                ),
                (200, _health_detail(_idle_mailbox("42", provider="codex"))),
            ],
            "/api/health": [
                (
                    503,
                    {
                        "status": "degraded",
                        "ok": False,
                        "fully_recovered": False,
                        "degraded": True,
                        "degraded_reasons": [],
                    },
                ),
                (
                    200,
                    {
                        "status": "healthy",
                        "ok": True,
                        "fully_recovered": True,
                        "degraded_reasons": [],
                    },
                ),
            ],
        }

        with (
            patch("run_tui_relay.urllib.request.urlopen", _fake_urlopen_for(payloads)),
            patch("run_tui_relay.time.sleep", return_value=None) as sleep,
        ):
            result = driver.assert_health(
                "http://agentdesk.test",
                {
                    "timeout_s": 1,
                    "poll_interval_s": 0,
                    "global_active_max": 0,
                    "global_finalizing_max": 0,
                },
                channel_id="42", cell="codex-tui",
            )

        self.assertEqual(result["global_active"], 0)
        self.assertEqual(result["global_finalizing"], 0)
        sleep.assert_called_once_with(0.0)

    def test_assert_health_polls_healthy_status_until_target_residue_clears(self):
        payloads = {
            "/api/health/detail": [
                (
                    200,
                    {
                        **_health_detail({**_idle_mailbox("42", provider="codex"),
                                          "agent_turn_status": "residual"}),
                        "global_finalizing": 1,
                    },
                ),
                (200, _health_detail(_idle_mailbox("42", provider="codex"))),
            ],
            "/api/health": [
                (
                    200,
                    {
                        "status": "healthy",
                        "ok": True,
                        "fully_recovered": True,
                        "degraded_reasons": [],
                    },
                ),
                (
                    200,
                    {
                        "status": "healthy",
                        "ok": True,
                        "fully_recovered": True,
                        "degraded_reasons": [],
                    },
                ),
            ],
        }

        with (
            patch("run_tui_relay.urllib.request.urlopen", _fake_urlopen_for(payloads)),
            patch("run_tui_relay.time.sleep", return_value=None) as sleep,
        ):
            result = driver.assert_health(
                "http://agentdesk.test",
                {
                    "timeout_s": 1,
                    "poll_interval_s": 0,
                    "global_active_max": 0,
                    "global_finalizing_max": 0,
                },
                channel_id="42", cell="codex-tui",
            )

        self.assertEqual(result["status"], "healthy")
        self.assertEqual(result["global_active"], 0)
        self.assertEqual(result["global_finalizing"], 0)
        sleep.assert_called_once_with(0.0)

    def test_assert_health_times_out_when_healthy_status_target_residue_persists(self):
        healthy_payload = {
            "status": "healthy",
            "ok": True,
            "fully_recovered": True,
            "degraded_reasons": [],
        }
        stuck_detail = {
            **_health_detail({**_idle_mailbox("42", provider="codex"),
                              "agent_turn_status": "residual"}),
            "global_finalizing": 1,
        }
        payloads = {
            "/api/health/detail": [(200, stuck_detail) for _ in range(4)],
            "/api/health": [(200, healthy_payload) for _ in range(4)],
        }

        with (
            patch("run_tui_relay.urllib.request.urlopen", _fake_urlopen_for(payloads)),
            patch("run_tui_relay.time.sleep", return_value=None),
        ):
            with self.assertRaises(assertions.AssertionError) as ctx:
                driver.assert_health(
                    "http://agentdesk.test",
                    {
                        "timeout_s": 0.2,
                        "poll_interval_s": 0.1,
                        "global_active_max": 0,
                        "global_finalizing_max": 0,
                    },
                    channel_id="42", cell="codex-tui",
                )

        message = str(ctx.exception)
        self.assertIn("assert_health did not pass within 0.2s", message)
        self.assertIn("agent_turn_status=residual", message)

    def test_assert_health_forbid_only_allows_unrelated_transitional_reasons(self):
        health = {
            "status": "degraded",
            "ok": False,
            "fully_recovered": True,
            "degraded": True,
            "degraded_reasons": ["provider:claude:reconcile_in_progress"],
        }
        options = {
            "require_status": ["healthy", "degraded"],
            "forbid_degraded_reasons": ["global_active_counter_out_of_bounds"],
        }

        with patch("run_tui_relay.urllib.request.urlopen", _fake_urlopen_for({"/api/health": [(200, health)]})):
            result = driver.assert_health("http://agentdesk.test", options)
        self.assertEqual(result["status"], "degraded")

        # Allowing unrelated reasons never waives unfinished startup recovery.
        unrecovered = {"/api/health": [(200, {**health, "fully_recovered": False})]}
        with patch("run_tui_relay.urllib.request.urlopen", _fake_urlopen_for(unrecovered)):
            with self.assertRaises(assertions.AssertionError) as ctx:
                driver.assert_health("http://agentdesk.test", options)
        self.assertIn("fully_recovered=false", str(ctx.exception))

    def test_assert_health_forbid_non_strict_still_raises_on_forbidden(self):
        payloads = {
            "/api/health": [
                (
                    200,
                    {
                        "status": "degraded",
                        "ok": False,
                        "fully_recovered": False,
                        "degraded": True,
                        "degraded_reasons": [
                            "global_active_counter_out_of_bounds:raw=4"
                        ],
                    },
                )
            ],
        }

        with patch("run_tui_relay.urllib.request.urlopen", _fake_urlopen_for(payloads)):
            with self.assertRaises(assertions.AssertionError) as ctx:
                driver.assert_health(
                    "http://agentdesk.test",
                    {
                        "require_status": ["healthy", "degraded"],
                        "forbid_degraded_reasons": [
                            "global_active_counter_out_of_bounds"
                        ],
                    },
                )

        self.assertIn("forbidden_degraded_reasons", str(ctx.exception))

    def test_cancel_turn_posts_expected_endpoint(self):
        captured = {}

        def fake_urlopen(request, timeout=0):  # noqa: ANN001
            captured["url"] = request.full_url
            captured["method"] = request.get_method()
            captured["timeout"] = timeout
            return FakeResponse(
                200,
                {
                    "ok": True,
                    "queued_remaining": 0,
                    "queue_purged": True,
                    "tmux_killed": False,
                    "lifecycle_path": "preserve",
                },
            )

        with patch("run_tui_relay.urllib.request.urlopen", fake_urlopen):
            result = driver.cancel_turn(
                base_url="http://agentdesk.test",
                channel_id="42",
                force=False,
                timeout_s=7,
            )

        self.assertEqual(captured["url"], "http://agentdesk.test/api/turns/42/cancel?force=false")
        self.assertEqual(captured["method"], "POST")
        self.assertEqual(captured["timeout"], 7)
        self.assertEqual(result["queue_purged"], True)


class ControlFlowPrimitives(unittest.TestCase):
    def wait_for_provider_hold(self, after_poll=lambda: None, **kwargs):
        now = 0.0

        def advance(seconds):
            nonlocal now
            after_poll()
            now += seconds

        with patch.object(driver.time, "monotonic", side_effect=lambda: now), patch.object(driver.time, "sleep", side_effect=advance):
            return driver.wait_for_provider_hold_state(**kwargs)

    def test_timed_response_prompt_builds_control_window(self):
        prompt = driver.build_timed_response_prompt(
            {
                "before_marker": "[E2E:E33:BEFORE]",
                "after_marker": "[E2E:E33:AFTER]",
                "hold_seconds": 30,
            },
            scenario_id="E-33",
        )

        self.assertIn("[E2E:E33:BEFORE]", prompt)
        self.assertIn("[E2E:E33:AFTER]", prompt)
        self.assertIn("time.sleep(30)", prompt)

    def test_send_provider_hold_prompt_builds_cancel_fixture(self):
        prompt = driver.build_provider_hold_prompt(
            {
                "ok_marker": "[E2E:E18:OK]",
                "late_marker": "[E2E:E18:LATE]",
                "hold_seconds": 60,
            },
            scenario_id="E-18",
        )

        self.assertIn("[E2E:E18:OK]", prompt)
        self.assertIn("[E2E:E18:LATE]", prompt)
        self.assertIn("time.sleep(60)", prompt)
        self.assertIn("cancel this turn while the command is sleeping", prompt)

    def test_turn_identity_from_turn_start_response_parses_user_message(self):
        identity = driver.turn_identity_from_send_response(
            {
                "turn_id": "discord:1000000000000047611:9100000000000000123",
                "dispatch_id": "dispatch-e18",
                "started_at": "2026-05-31T13:53:19Z",
                "born_generation": 7,
            },
            channel_id="1000000000000047611",
        )

        self.assertEqual(identity["channel_id"], "1000000000000047611")
        self.assertEqual(identity["user_msg_id"], "9100000000000000123")
        self.assertEqual(
            identity["turn_id"],
            "discord:1000000000000047611:9100000000000000123",
        )
        self.assertEqual(identity["dispatch_id"], "dispatch-e18")
        self.assertEqual(identity["started_at"], "2026-05-31T13:53:19Z")
        self.assertEqual(identity["born_generation"], "7")

    def test_provider_hold_runtime_root_validation_fails_early(self):
        with tempfile.TemporaryDirectory() as tmp:
            bad_root = Path(tmp) / "missing-runtime"
            with self.assertRaises(assertions.AssertionError) as ctx:
                self.wait_for_provider_hold(
                    runtime_root=bad_root,
                    provider="claude",
                    channel_id="42",
                    expected_identity={"channel_id": "42", "user_msg_id": "99"},
                    ok_marker="[E2E:E18:OK]",
                    late_marker="[E2E:E18:LATE]",
                    timeout_s=0.1,
                    poll_interval_s=0.01,
                )

        self.assertIn("queue_runtime_root", str(ctx.exception))

    def test_wait_for_provider_hold_state_observes_pre_tool_text(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = (
                Path(tmp)
                / "discord_inflight"
                / "claude"
                / "74021.json"
            )
            path.parent.mkdir(parents=True)
            path.write_text(
                json.dumps(
                    {
                        "channel_id": 74021,
                        "user_msg_id": 9100000000000000123,
                        "full_response": "[E2E:E18:OK]\n\n",
                        "any_tool_used": True,
                        "has_post_tool_text": False,
                        "terminal_delivery_committed": False,
                    }
                ),
                encoding="utf-8",
            )

            result = self.wait_for_provider_hold(
                runtime_root=tmp,
                provider="claude",
                channel_id="74021",
                expected_identity={
                    "channel_id": "74021",
                    "user_msg_id": "9100000000000000123",
                },
                ok_marker="[E2E:E18:OK]",
                late_marker="[E2E:E18:LATE]",
                timeout_s=0.1,
                poll_interval_s=0.01,
            )

        self.assertEqual(result["path"], str(path))
        self.assertEqual(result["classification"], "provider_hold_observed")
        self.assertTrue(result["provider_hold_observed"])
        self.assertTrue(result["ok_marker_seen"])
        self.assertTrue(result["any_tool_used"])
        self.assertFalse(result["has_post_tool_text"])
        self.assertFalse(result["terminal_delivery_committed"])

    def test_wait_for_provider_hold_state_classifies_fast_terminal_completion(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "discord_inflight" / "codex" / "42.json"
            path.parent.mkdir(parents=True)
            path.write_text(
                json.dumps(
                    {
                        "channel_id": 42,
                        "user_msg_id": 222,
                        "full_response": "[E2E:E18:OK]\n\nfast terminal completion",
                        "any_tool_used": False,
                        "has_post_tool_text": False,
                        "terminal_delivery_committed": True,
                    }
                ),
                encoding="utf-8",
            )

            result = self.wait_for_provider_hold(
                runtime_root=tmp,
                provider="codex",
                channel_id="42",
                expected_identity={"channel_id": "42", "user_msg_id": "222"},
                ok_marker="[E2E:E18:OK]",
                late_marker="[E2E:E18:LATE]",
                timeout_s=0.1,
                poll_interval_s=0.01,
            )

        self.assertEqual(result["path"], str(path))
        self.assertEqual(
            result["classification"],
            "fast_terminal_completion_before_hold",
        )
        self.assertFalse(result["provider_hold_observed"])
        self.assertTrue(result["ok_marker_seen"])
        self.assertFalse(result["late_marker_seen"])
        self.assertFalse(result["any_tool_used"])
        self.assertFalse(result["has_post_tool_text"])
        self.assertTrue(result["terminal_delivery_committed"])

    def test_wait_for_provider_hold_state_ignores_stale_late_identity(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "discord_inflight" / "claude" / "42.json"
            path.parent.mkdir(parents=True)

            def write_state(user_msg_id: int, body: str, post_tool: bool) -> None:
                path.write_text(
                    json.dumps(
                        {
                            "channel_id": 42,
                            "user_msg_id": user_msg_id,
                            "full_response": body,
                            "any_tool_used": True,
                            "has_post_tool_text": post_tool,
                            "terminal_delivery_committed": False,
                        }
                    ),
                    encoding="utf-8",
                )

            write_state(
                111,
                "[E2E:E18:OK]\n\n[E2E:E18:LATE]",
                True,
            )

            result = self.wait_for_provider_hold(
                lambda: write_state(222, "[E2E:E18:OK]\n\n", False),
                runtime_root=tmp, provider="claude", channel_id="42",
                expected_identity={"channel_id": "42", "user_msg_id": "222"},
                ok_marker="[E2E:E18:OK]", late_marker="[E2E:E18:LATE]", timeout_s=0.5, poll_interval_s=0.01,
            )

        self.assertEqual(result["turn_identity"]["user_msg_id"], "222")

    def test_wait_for_provider_hold_state_times_out_on_identity_mismatch(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "discord_inflight" / "claude" / "42.json"
            path.parent.mkdir(parents=True)
            path.write_text(
                json.dumps(
                    {
                        "channel_id": 42,
                        "user_msg_id": 111,
                        "full_response": "[E2E:E18:OK]\n\n",
                        "any_tool_used": True,
                        "has_post_tool_text": False,
                        "terminal_delivery_committed": False,
                    }
                ),
                encoding="utf-8",
            )

            with self.assertRaises(assertions.AssertionError) as ctx:
                self.wait_for_provider_hold(
                    runtime_root=tmp,
                    provider="claude",
                    channel_id="42",
                    expected_identity={"channel_id": "42", "user_msg_id": "222"},
                    ok_marker="[E2E:E18:OK]",
                    late_marker="[E2E:E18:LATE]",
                    timeout_s=0.03,
                    poll_interval_s=0.01,
                )

        self.assertIn("identity_mismatch", str(ctx.exception))

    def test_wait_for_provider_hold_state_times_out_on_dispatch_mismatch(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "discord_inflight" / "claude" / "42.json"
            path.parent.mkdir(parents=True)
            path.write_text(
                json.dumps(
                    {
                        "channel_id": 42,
                        "user_msg_id": 222,
                        "dispatch_id": "old-dispatch",
                        "full_response": "[E2E:E18:OK]\n\n",
                        "any_tool_used": True,
                        "has_post_tool_text": False,
                        "terminal_delivery_committed": False,
                    }
                ),
                encoding="utf-8",
            )

            with self.assertRaises(assertions.AssertionError) as ctx:
                self.wait_for_provider_hold(
                    runtime_root=tmp,
                    provider="claude",
                    channel_id="42",
                    expected_identity={
                        "channel_id": "42",
                        "user_msg_id": "222",
                        "dispatch_id": "current-dispatch",
                    },
                    ok_marker="[E2E:E18:OK]",
                    late_marker="[E2E:E18:LATE]",
                    timeout_s=0.03,
                    poll_interval_s=0.01,
                )

        self.assertIn("dispatch_id", str(ctx.exception))

    def test_wait_for_provider_hold_state_fails_if_current_turn_disappears(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "discord_inflight" / "claude" / "42.json"
            path.parent.mkdir(parents=True)
            path.write_text(
                json.dumps(
                    {
                        "channel_id": 42,
                        "user_msg_id": 222,
                        "full_response": "[E2E:E18:OK]\n\n",
                        "any_tool_used": False,
                        "has_post_tool_text": False,
                        "terminal_delivery_committed": False,
                    }
                ),
                encoding="utf-8",
            )

            with self.assertRaises(assertions.AssertionError) as ctx:
                self.wait_for_provider_hold(
                    lambda: path.unlink(missing_ok=True),
                    runtime_root=tmp, provider="claude", channel_id="42",
                    expected_identity={"channel_id": "42", "user_msg_id": "222"},
                    ok_marker="[E2E:E18:OK]", late_marker="[E2E:E18:LATE]", timeout_s=0.5, poll_interval_s=0.01,
                )

        self.assertIn("disappeared before cancel", str(ctx.exception))
        self.assertIn("last_current_state=", str(ctx.exception))

    def test_wait_for_provider_hold_state_rejects_delivered_current_turn(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "discord_inflight" / "claude" / "42.json"
            path.parent.mkdir(parents=True)
            path.write_text(
                json.dumps(
                    {
                        "channel_id": 42,
                        "user_msg_id": 222,
                        "full_response": "[E2E:E18:OK]\n\n",
                        "any_tool_used": True,
                        "has_post_tool_text": False,
                        "terminal_delivery_committed": True,
                    }
                ),
                encoding="utf-8",
            )

            with self.assertRaises(assertions.AssertionError) as ctx:
                self.wait_for_provider_hold(
                    runtime_root=tmp,
                    provider="claude",
                    channel_id="42",
                    expected_identity={"channel_id": "42", "user_msg_id": "222"},
                    ok_marker="[E2E:E18:OK]",
                    late_marker="[E2E:E18:LATE]",
                    timeout_s=0.1,
                    poll_interval_s=0.01,
                )

        self.assertIn("turn delivered before provider hold", str(ctx.exception))

    def test_wait_for_provider_hold_state_rejects_late_fast_completion(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "discord_inflight" / "codex" / "42.json"
            path.parent.mkdir(parents=True)
            path.write_text(
                json.dumps(
                    {
                        "channel_id": 42,
                        "user_msg_id": 222,
                        "full_response": (
                            "[E2E:E18:OK]\n\n"
                            "[E2E:E18:LATE]"
                        ),
                        "any_tool_used": False,
                        "has_post_tool_text": False,
                        "terminal_delivery_committed": True,
                    }
                ),
                encoding="utf-8",
            )

            with self.assertRaises(assertions.AssertionError) as ctx:
                self.wait_for_provider_hold(
                    runtime_root=tmp,
                    provider="codex",
                    channel_id="42",
                    expected_identity={"channel_id": "42", "user_msg_id": "222"},
                    ok_marker="[E2E:E18:OK]",
                    late_marker="[E2E:E18:LATE]",
                    timeout_s=0.1,
                    poll_interval_s=0.01,
                )

        self.assertIn("late marker appeared", str(ctx.exception))

    def test_wait_for_provider_hold_state_rejects_late_before_cancel(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "discord_inflight" / "claude" / "42.json"
            path.parent.mkdir(parents=True)
            path.write_text(
                json.dumps(
                    {
                        "channel_id": 42,
                        "user_msg_id": 222,
                        "full_response": "[E2E:E18:OK]\n\n[E2E:E18:LATE]",
                        "any_tool_used": True,
                        "has_post_tool_text": True,
                        "terminal_delivery_committed": False,
                    }
                ),
                encoding="utf-8",
            )

            with self.assertRaises(assertions.AssertionError) as ctx:
                self.wait_for_provider_hold(
                    runtime_root=tmp,
                    provider="claude",
                    channel_id="42",
                    expected_identity={"channel_id": "42", "user_msg_id": "222"},
                    ok_marker="[E2E:E18:OK]",
                    late_marker="[E2E:E18:LATE]",
                    timeout_s=0.1,
                    poll_interval_s=0.01,
                )

        self.assertIn("late marker appeared", str(ctx.exception))

    def test_run_one_cell_dispatches_provider_hold_prompt(self):
        class FakeClient:
            base_url = "http://agentdesk.test"

            def __init__(self):
                self.sent: list[str] = []

            def send_control(self, channel_id, content):  # noqa: ARG002
                return {"id": "1"}

            def fetch_messages(self, channel_id, *, limit=50, after_id=None):  # noqa: ARG002
                return []

            def send_prompt(self, channel_id, content, *, channel_kind="cc"):  # noqa: ARG002
                self.sent.append(content)
                return {"turn_id": "discord:42:9100000000000000123", "status": "started"}

        args = Namespace(
            cell="codex-tui",
            channel_id="42",
            thread_channel_id=None,
            queue_runtime_root="/tmp/agentdesk-e2e-test-runtime",
        )
        scenario = {
            "id": "E-18",
            "agent_mode": "real_live",
            "steps": [
                {
                    "send_provider_hold_prompt": {
                        "ok_marker": "[E2E:E18:OK]",
                        "late_marker": "[E2E:E18:LATE]",
                        "hold_seconds": 60,
                    }
                }
            ],
            "assertions": [],
        }
        client = FakeClient()

        with (
            patch("run_tui_relay.time.sleep", return_value=None),
            patch(
                "run_tui_relay.assert_cell_idle",
                return_value={"status": "idle", "mailboxes_seen": 1},
            ),
        ):
            record = driver.run_one_cell(
                scenario=scenario,
                cell="codex-tui",
                channel_id="42",
                client=client,  # type: ignore[arg-type]
                run_id="run-1",
                dry_run=False,
                args=args,
            )

        self.assertEqual(len(client.sent), 1)
        self.assertIn("[E2E:E18:OK]", client.sent[0])
        self.assertIn("time.sleep(60)", client.sent[0])
        self.assertEqual(record["provider_hold_prompts"][0]["hold_seconds"], 60)
        self.assertEqual(
            record["provider_hold_prompts"][0]["turn_identity"]["user_msg_id"],
            "9100000000000000123",
        )
        self.assertEqual(record["agent_mode_actual"], "real_live")
        self.assertTrue(record["real_provider_contacted"])

    def test_run_one_cell_local_fixture_does_not_touch_client_or_health(self):
        class ForbiddenClient:
            base_url = "http://agentdesk.test"

            def send_control(self, *args, **kwargs):  # noqa: ANN002, ANN003
                raise AssertionError("local fixture must not send control messages")

            def fetch_messages(self, *args, **kwargs):  # noqa: ANN002, ANN003
                raise AssertionError("local fixture must not fetch Discord messages")

            def send_prompt(self, *args, **kwargs):  # noqa: ANN002, ANN003
                raise AssertionError("local fixture must not send prompts")

        args = Namespace(
            cell="codex-tui",
            channel_id="42",
            thread_channel_id=None,
            queue_runtime_root="/tmp/agentdesk-e2e-test-runtime",
        )
        scenario = {
            "id": "E-25",
            "agent_mode": "none",
            "coverage_class": "fixture",
            "execution": "fixture",
            "steps": [
                {
                    "replay_fixture": {
                        "kind": "codex_modern_schema",
                        "provider": "codex",
                        "frames": [
                            {"type": "thread.started", "thread_id": "thread-1"},
                            {
                                "type": "response_item",
                                "payload": {
                                    "type": "message",
                                    "role": "assistant",
                                    "content": [
                                        {"type": "output_text", "text": "partial"}
                                    ],
                                },
                            },
                            {
                                "type": "event_msg",
                                "payload": {
                                    "type": "task_complete",
                                    "turn_id": "turn-1",
                                    "last_agent_message": "[E2E:E25:FINAL]",
                                },
                            },
                        ],
                    }
                },
                {"fixture_followup_probe": {"prompt": "next"}},
            ],
            "assertions": [
                {"text_present": "[E2E:E25:FINAL]"},
                {"fixture_task_complete_finalized": {"turn_id": "turn-1"}},
                {"fixture_followup_ready": True},
                {"fixture_no_health_degradation": True},
            ],
        }

        with patch("run_tui_relay.assert_cell_idle") as idle:
            record = driver.run_one_cell(
                scenario=scenario,
                cell="codex-tui",
                channel_id="42",
                client=ForbiddenClient(),  # type: ignore[arg-type]
                run_id="run-1",
                dry_run=False,
                args=args,
            )

        idle.assert_not_called()
        self.assertTrue(record["local_fixture"])
        self.assertEqual(record["relay_count"], 1)
        self.assertEqual(record["post_scenario_idle"]["source"], "local_fixture")
        self.assertTrue(record["fixture_state"]["followup_probe_accepted"])
        self.assertEqual(record["agent_mode_actual"], "none")
        self.assertEqual(record["coverage_class_actual"], "fixture")
        self.assertTrue(record["coverage_class_contract"]["satisfied"])
        self.assertFalse(record["real_provider_contacted"])

    def test_run_one_cell_waits_for_hold_state_before_cancel(self):
        class FakeClient:
            base_url = "http://agentdesk.test"

            def __init__(self):
                self.sent: list[str] = []

            def send_control(self, channel_id, content):  # noqa: ARG002
                return {"id": "1"}

            def fetch_messages(self, channel_id, *, limit=50, after_id=None):  # noqa: ARG002
                return []

            def send_prompt(self, channel_id, content, *, channel_kind="cc"):  # noqa: ARG002
                self.sent.append(content)
                return {"turn_id": "discord:42:9100000000000000123", "status": "started"}

        args = Namespace(
            cell="claude-tui",
            channel_id="42",
            thread_channel_id=None,
            queue_runtime_root="/tmp/agentdesk-e2e-test-runtime",
        )
        scenario = {
            "id": "E-18",
            "agent_mode": "real_live",
            "steps": [
                {
                    "send_provider_hold_prompt": {
                        "ok_marker": "[E2E:E18:OK]",
                        "late_marker": "[E2E:E18:LATE]",
                        "hold_seconds": 60,
                    }
                },
                {
                    "wait_for_provider_hold_state": {
                        "ok_marker": "[E2E:E18:OK]",
                        "late_marker": "[E2E:E18:LATE]",
                    }
                },
                {"cancel_turn": {"force": True, "timeout_s": 15}},
            ],
            "assertions": [{"provider_hold_marker_seen": "[E2E:E18:OK]"}],
        }
        events: list[str] = []

        def fake_wait_for_hold(**kwargs):  # noqa: ANN003
            events.append("hold")
            self.assertEqual(kwargs["provider"], "claude")
            self.assertEqual(kwargs["channel_id"], "42")
            self.assertEqual(
                kwargs["expected_identity"]["user_msg_id"],
                "9100000000000000123",
            )
            return {
                "ok_marker": "[E2E:E18:OK]",
                "ok_marker_seen": True,
                "late_marker": "[E2E:E18:LATE]",
                "late_marker_seen": False,
            }

        def fake_cancel(**kwargs):  # noqa: ANN003
            events.append("cancel")
            self.assertTrue(kwargs["force"])
            return {"ok": True}

        with (
            patch("run_tui_relay.time.sleep", return_value=None),
            patch("run_tui_relay.wait_for_provider_hold_state", side_effect=fake_wait_for_hold),
            patch("run_tui_relay.cancel_turn", side_effect=fake_cancel),
            patch(
                "run_tui_relay.assert_cell_idle",
                return_value={"status": "idle", "mailboxes_seen": 1},
            ),
        ):
            record = driver.run_one_cell(
                scenario=scenario,
                cell="claude-tui",
                channel_id="42",
                client=FakeClient(),  # type: ignore[arg-type]
                run_id="run-1",
                dry_run=False,
                args=args,
            )

        self.assertEqual(events, ["hold", "cancel"])
        self.assertEqual(
            record["provider_hold_states"],
            [
                {
                    "ok_marker": "[E2E:E18:OK]",
                    "ok_marker_seen": True,
                    "late_marker": "[E2E:E18:LATE]",
                    "late_marker_seen": False,
                }
            ],
        )
        self.assertEqual(record["cancel_turns"], [{"ok": True}])
        self.assertEqual(record["agent_mode_actual"], "real_live")
        self.assertEqual(
            record["assertions"][0],
            {
                "spec": {"provider_hold_marker_seen": "[E2E:E18:OK]"},
                "status": "pass",
                "passed": True,
            },
        )

    def test_e18_contract_allows_zero_relay_surface_messages_before_cancel(self):
        scenarios_dir = ROOT / "tests" / "e2e" / "tui_relay" / "scenarios"
        e18 = next(
            scenario
            for scenario in driver.load_scenarios(scenarios_dir, cell="claude-pipe")
            if scenario.get("id") == "E-18"
        )
        window = assertions.Window(setup_marker_id="setup")
        record = {
            "provider_hold_states": [
                {
                    "ok_marker": "[E2E:E18:OK]",
                    "ok_marker_seen": True,
                    "late_marker": "[E2E:E18:LATE]",
                    "late_marker_seen": False,
                }
            ]
        }

        for spec in e18["assertions"]:
            driver.run_assertion(spec, window=window, record=record)

    def test_e18_late_marker_absence_still_fails_on_relay_surface(self):
        window = assertions.Window(setup_marker_id="setup")
        window.add(
            {
                "id": "1",
                "content": "[E2E:E18:LATE]",
                "author": {"id": "agentdesk", "bot": True},
                "type": 0,
            }
        )

        with self.assertRaises(assertions.AssertionError):
            driver.run_assertion(
                {
                    "marker_absent": {
                        "marker": "[E2E:E18:LATE]",
                        "surface": "relay",
                    }
                },
                window=window,
                record={"provider_hold_states": []},
            )

    def test_send_prompts_concurrent_overlaps_dispatches(self):
        class FakeClient:
            base_url = "http://agentdesk.test"

            def __init__(self):
                self.lock = threading.Lock()
                self.dispatches = threading.Barrier(2)
                self.active = 0
                self.max_active = 0
                self.sent: list[str] = []

            def send_control(self, channel_id, content):  # noqa: ARG002
                return {"id": "1"}

            def fetch_messages(self, channel_id, *, limit=50, after_id=None):  # noqa: ARG002
                return []

            def send_prompt(self, channel_id, content, *, channel_kind="cc"):  # noqa: ARG002
                with self.lock:
                    self.active += 1
                    self.max_active = max(self.max_active, self.active)
                    self.sent.append(content)
                self.dispatches.wait(timeout=60)
                with self.lock:
                    self.active -= 1
                return {"id": str(len(self.sent))}

        args = Namespace(
            cell="codex-tui",
            channel_id="42",
            thread_channel_id=None,
            queue_runtime_root="/tmp/agentdesk-e2e-test-runtime",
        )
        scenario = {
            "id": "E-X",
            "agent_mode": "real_live",
            "steps": [
                {
                    "send_prompts_concurrent": {
                        "prompts": ["prompt-a", "prompt-b"]
                    }
                }
            ],
            "assertions": [],
        }
        client = FakeClient()

        with (
            patch("run_tui_relay.time.sleep", return_value=None),
            patch(
                "run_tui_relay.assert_cell_idle",
                return_value={"status": "idle", "mailboxes_seen": 1},
            ),
        ):
            record = driver.run_one_cell(
                scenario=scenario,
                cell="codex-tui",
                channel_id="42",
                client=client,  # type: ignore[arg-type]
                run_id="run-1",
                dry_run=False,
                args=args,
            )

        self.assertEqual(client.max_active, 2)
        self.assertCountEqual(client.sent, ["prompt-a", "prompt-b"])
        self.assertEqual(record["agent_mode_actual"], "real_live")
        self.assertEqual(
            [item["index"] for item in record["concurrent_prompt_batches"][0]],
            [0, 1],
        )

    def test_send_keys_sequence_sends_control_keys_as_tmux_key_args(self):
        class FakeClient:
            base_url = "http://agentdesk.test"

            def send_control(self, channel_id, content):  # noqa: ARG002
                return {"id": "1"}

            def fetch_messages(self, channel_id, *, limit=50, after_id=None):  # noqa: ARG002
                return []

        args = Namespace(
            cell="codex-tui",
            channel_id="42",
            thread_channel_id=None,
            queue_runtime_root="/tmp/agentdesk-e2e-test-runtime",
        )
        scenario = {
            "id": "E-X",
            "agent_mode": "real_live",
            "steps": [
                {
                    "send_keys_sequence": {
                        "keys": ["STALE_DRAFT", "C-u", "final prompt", "C-m"]
                    }
                }
            ],
            "assertions": [],
        }
        sent: list[tuple[str, tuple[str, ...]]] = []

        def fake_send_keys(session_name, *keys):
            sent.append((session_name, keys))
            return True

        with (
            patch("run_tui_relay.time.sleep", return_value=None),
            patch("run_tui_relay.tmux.send_keys", side_effect=fake_send_keys),
            patch("run_tui_relay._read_api_json", return_value=(200, {})),
            patch(
                "run_tui_relay.assert_cell_idle",
                return_value={"status": "idle", "mailboxes_seen": 1},
            ),
        ):
            record = driver.run_one_cell(
                scenario=scenario,
                cell="codex-tui",
                channel_id="42",
                client=FakeClient(),  # type: ignore[arg-type]
                run_id="run-1",
                dry_run=False,
                args=args,
            )

        self.assertEqual(
            sent,
            [
                (
                    "AgentDesk-codex-adk-codex-tui-e2e",
                    ("STALE_DRAFT", "C-u", "final prompt", "C-m"),
                )
            ],
        )
        self.assertEqual(
            record["tmux_key_sequences"],
            [{"session": sent[0][0], "count": 4, "mode": "single_call"}],
        )
        self.assertEqual(
            record["direct_input_prompts"],
            [{"mode": "send_keys_sequence", "prompt_preview": "final prompt"}],
        )
        self.assertTrue(record["real_provider_contacted"])

    def test_send_keys_sequence_can_pause_between_control_keys(self):
        class FakeClient:
            base_url = "http://agentdesk.test"

            def send_control(self, channel_id, content):  # noqa: ARG002
                return {"id": "1"}

            def fetch_messages(self, channel_id, *, limit=50, after_id=None):  # noqa: ARG002
                return []

        args = Namespace(
            cell="claude-tui",
            channel_id="42",
            thread_channel_id=None,
            queue_runtime_root="/tmp/agentdesk-e2e-test-runtime",
        )
        scenario = {
            "id": "E-21",
            "agent_mode": "real_live",
            "steps": [
                {
                    "send_keys_sequence": {
                        "keys": ["STALE_DRAFT", "C-u", "final prompt", "C-m"],
                        "key_interval_s": 0.35,
                    }
                }
            ],
            "assertions": [],
        }
        sent: list[tuple[str, tuple[str, ...]]] = []
        sleeps: list[float] = []

        def fake_send_keys(session_name, *keys):
            sent.append((session_name, keys))
            return True

        with (
            patch("run_tui_relay.time.sleep", side_effect=lambda seconds: sleeps.append(seconds)),
            patch("run_tui_relay.tmux.send_keys", side_effect=fake_send_keys),
            patch("run_tui_relay._read_api_json", return_value=(200, {})),
            patch(
                "run_tui_relay.assert_cell_idle",
                return_value={"status": "idle", "mailboxes_seen": 1},
            ),
        ):
            record = driver.run_one_cell(
                scenario=scenario,
                cell="claude-tui",
                channel_id="42",
                client=FakeClient(),  # type: ignore[arg-type]
                run_id="run-1",
                dry_run=False,
                args=args,
            )

        self.assertEqual(
            sent,
            [
                ("AgentDesk-claude-adk-claude-tui-2-e2e", ("STALE_DRAFT",)),
                ("AgentDesk-claude-adk-claude-tui-2-e2e", ("C-u",)),
                ("AgentDesk-claude-adk-claude-tui-2-e2e", ("final prompt",)),
                ("AgentDesk-claude-adk-claude-tui-2-e2e", ("C-m",)),
            ],
        )
        self.assertEqual([sleep for sleep in sleeps if sleep == 0.35], [0.35, 0.35, 0.35])
        self.assertEqual(
            record["tmux_key_sequences"],
            [
                {
                    "session": "AgentDesk-claude-adk-claude-tui-2-e2e",
                    "count": 4,
                    "mode": "per_key",
                    "key_interval_s": 0.35,
                }
            ],
        )

    def test_send_keys_sequence_wait_guard_uses_inferred_direct_prompt(self):
        class FakeClient:
            base_url = "http://agentdesk.test"

            def send_control(self, channel_id, content):  # noqa: ARG002
                return {"id": "1"}

            def fetch_messages(self, channel_id, *, limit=50, after_id=None):  # noqa: ARG002
                return []

        args = Namespace(
            cell="claude-tui",
            channel_id="42",
            thread_channel_id=None,
            queue_runtime_root="/tmp/agentdesk-e2e-test-runtime",
        )
        scenario = {
            "id": "E-21",
            "agent_mode": "real_live",
            "steps": [
                {
                    "send_keys_sequence": {
                        "keys": ["STALE_DRAFT", "C-u", "final prompt", "C-m"],
                    }
                },
                {"wait_for_discord_text": "TAIL", "timeout_s": 1},
            ],
            "assertions": [],
        }
        prompts: list[str | None] = []

        def fake_wait(**kwargs):
            prompts.append(kwargs.get("prompt"))
            return {"id": "2", "content": "TAIL", "author": {"bot": True}}, []

        with (
            patch("run_tui_relay.time.sleep", return_value=None),
            patch("run_tui_relay.tmux.send_keys", return_value=True),
            patch("run_tui_relay._read_api_json", return_value=(200, {})),
            patch(
                "run_tui_relay.wait_for_discord_text_with_tui_idle_draft_guard",
                side_effect=fake_wait,
            ),
            patch(
                "run_tui_relay.assert_cell_idle",
                return_value={"status": "idle", "mailboxes_seen": 1},
            ),
        ):
            driver.run_one_cell(
                scenario=scenario,
                cell="claude-tui",
                channel_id="42",
                client=FakeClient(),  # type: ignore[arg-type]
                run_id="run-1",
                dry_run=False,
                args=args,
            )

        self.assertEqual(prompts, ["final prompt"])

    def test_assert_session_preserved_detects_recreated_tmux_session(self):
        before = {
            "session_name": "AgentDesk-codex-adk-codex-tui-e2e",
            "pane_count": 1,
            "panes": [
                {
                    "pane_id": "%1",
                    "pid": 100,
                    "cwd": "/tmp/adk-codex-tui-e2e",
                    "session_name": "AgentDesk-codex-adk-codex-tui-e2e",
                }
            ],
        }
        after_identity = driver.tmux.SessionIdentity(
            session_name="AgentDesk-codex-adk-codex-tui-e2e",
            panes=(
                driver.tmux.PaneInfo(
                    pane_id="%1",
                    pid=200,
                    cwd="/tmp/adk-codex-tui-e2e",
                    session_name="AgentDesk-codex-adk-codex-tui-e2e",
                ),
            ),
        )

        with patch("run_tui_relay.tmux.session_identity", return_value=after_identity):
            with self.assertRaises(assertions.AssertionError) as ctx:
                driver.assert_session_preserved(
                    before=before,
                    cell="codex-tui",
                    channel_id="42",
                    scenario={"id": "E-X"},
                )

        self.assertIn("tmux session identity changed", str(ctx.exception))


class ScenarioTeardown(unittest.TestCase):
    def test_run_scenario_includes_provider_hold_evidence_in_report_record(self):
        class FakeClient:
            base_url = "http://agentdesk.test"

            def send_control(self, channel_id, content):  # noqa: ARG002
                return {"id": "1"}

        args = Namespace(
            cell="claude-tui",
            channel_id="42",
            thread_channel_id=None,
            reset_before_each=False,
            dry_run=False,
            queue_runtime_root="/tmp/agentdesk-e2e-test-runtime",
            hard_reset_session_each=False,
            allow_destructive=False,
        )
        scenario = {
            "id": "E-18",
            "agent_mode": "real_live",
            "coverage_class": "live",
            "steps": [],
            "assertions": [],
        }
        provider_hold_state = {
            "ok_marker": "[E2E:E18:OK]",
            "ok_marker_seen": True,
            "late_marker": "[E2E:E18:LATE]",
            "late_marker_seen": False,
        }

        with patch(
            "run_tui_relay.run_one_cell",
            return_value={
                "assertions": [
                    {
                        "spec": {"provider_hold_marker_seen": "[E2E:E18:OK]"},
                        "passed": True,
                    }
                ],
                "relay_count": 0,
                "raw_count": 1,
                "message_updates": 0,
                "sample_relay": [],
                "provider_hold_prompts": [{"hold_seconds": 60}],
                "provider_hold_states": [provider_hold_state],
                "cancel_turns": [{"ok": True}],
                "health_assertions": [{"status": "healthy"}],
                "post_scenario_idle": {"status": "idle"},
                "agent_mode": "real_live",
                "agent_mode_actual": "real_live",
                "real_provider_contacted": True,
                "agent_mode_contract": {
                    "declared": "real_live",
                    "actual": "real_live",
                    "dry_run": False,
                    "real_provider_contacted": True,
                    "satisfied": True,
                },
                "coverage_class": "live",
                "coverage_class_actual": "live",
                "coverage_class_contract": {
                    "declared": "live",
                    "actual": "live",
                    "dry_run": False,
                    "satisfied": True,
                },
            },
        ):
            result = driver.run_scenario(
                scenario,
                args=args,
                run_id="run-1",
                client=FakeClient(),  # type: ignore[arg-type]
            )

        self.assertEqual(result["status"], "pass")
        self.assertEqual(result["provider_hold_states"], [provider_hold_state])
        self.assertEqual(result["provider_hold_prompts"], [{"hold_seconds": 60}])
        self.assertEqual(result["health_assertions"], [{"status": "healthy"}])
        self.assertEqual(result["relay_count"], 0)
        self.assertEqual(result["raw_count"], 1)

    def test_run_scenario_includes_partial_record_on_step_assertion_failure(self):
        class FakeClient:
            base_url = "http://agentdesk.test"

            def __init__(self):
                self.control_messages: list[str] = []

            def send_control(self, channel_id, content):  # noqa: ARG002
                self.control_messages.append(content)
                return {"id": str(len(self.control_messages))}

        args = Namespace(
            cell="claude-tui",
            channel_id="42",
            thread_channel_id=None,
            reset_before_each=False,
            dry_run=False,
            queue_runtime_root="/tmp/agentdesk-e2e-test-runtime",
            hard_reset_session_each=False,
            allow_destructive=False,
        )
        scenario = {"id": "E-21", "agent_mode": "real_live", "steps": [], "assertions": []}
        partial = {
            "assertions": [],
            "relay_count": 1,
            "raw_count": 2,
            "tmux_key_sequences": [{"mode": "per_key", "count": 4}],
            "wait_timeouts": [{"classification": "direct_input_notified_no_tail_observed"}],
            "agent_mode": "real_live",
            "agent_mode_actual": "real_live",
            "real_provider_contacted": True,
        }

        with patch(
            "run_tui_relay.run_one_cell",
            side_effect=driver.ScenarioStepAssertionError(
                "timeout waiting for Discord text '[E2E:E21:TAIL]'",
                record=partial,
            ),
        ):
            result = driver.run_scenario(
                scenario,
                args=args,
                run_id="run-1",
                client=FakeClient(),  # type: ignore[arg-type]
            )

        self.assertEqual(result["status"], "fail")
        self.assertEqual(result["relay_count"], 1)
        self.assertEqual(result["raw_count"], 2)
        self.assertEqual(result["tmux_key_sequences"], partial["tmux_key_sequences"])
        self.assertEqual(result["wait_timeouts"], partial["wait_timeouts"])
        self.assertEqual(
            result["failure_attribution"]["wait_timeout_classifications"],
            ["direct_input_notified_no_tail_observed"],
        )

    def test_run_scenario_preserves_agent_mode_record_on_final_assertion_failure(self):
        class FakeClient:
            base_url = "http://agentdesk.test"

            def __init__(self):
                self.control_messages: list[str] = []

            def send_control(self, channel_id, content):  # noqa: ARG002
                self.control_messages.append(content)
                return {"id": str(len(self.control_messages))}

            def fetch_messages(self, channel_id, *, limit=50, after_id=None):  # noqa: ARG002
                return []

            def send_prompt(self, channel_id, content, *, channel_kind="cc"):  # noqa: ARG002
                return {"id": "101"}

        args = Namespace(
            cell="codex-tui",
            channel_id="42",
            thread_channel_id=None,
            reset_before_each=False,
            dry_run=False,
            queue_runtime_root="/tmp/agentdesk-e2e-test-runtime",
            hard_reset_session_each=False,
            allow_destructive=False,
            required_agent_mode="real_live",
        )
        scenario = {
            "id": "E-X",
            "agent_mode": "real_live",
            "steps": [{"send_prompt": "hello"}],
            "assertions": [{"text_present": "never observed"}],
        }
        client = FakeClient()

        with (
            patch("run_tui_relay.time.sleep", return_value=None),
            patch(
                "run_tui_relay.run_assertion",
                side_effect=assertions.AssertionError("text missing"),
            ),
        ):
            result = driver.run_scenario(
                scenario,
                args=args,
                run_id="run-1",
                client=client,  # type: ignore[arg-type]
            )

        self.assertEqual(result["status"], "fail")
        self.assertTrue(result["real_provider_contacted"])
        self.assertEqual(result["agent_mode_actual"], "real_live")
        self.assertTrue(result["agent_mode_contract"]["satisfied"])
        self.assertEqual(result["failure_attribution"]["source"], "assertion")
        self.assertTrue(
            any(message.startswith("### E2E TEARDOWN") for message in client.control_messages),
            client.control_messages,
        )

    def test_run_scenario_preserves_agent_mode_record_on_provider_hold_failure(self):
        class FakeClient:
            base_url = "http://agentdesk.test"

            def __init__(self):
                self.control_messages: list[str] = []

            def send_control(self, channel_id, content):  # noqa: ARG002
                self.control_messages.append(content)
                return {"id": str(len(self.control_messages))}

            def fetch_messages(self, channel_id, *, limit=50, after_id=None):  # noqa: ARG002
                return []

            def send_prompt(self, channel_id, content, *, channel_kind="cc"):  # noqa: ARG002
                return {"id": "101"}

        args = Namespace(
            cell="claude-tui",
            channel_id="42",
            thread_channel_id=None,
            reset_before_each=False,
            dry_run=False,
            queue_runtime_root="/tmp/agentdesk-e2e-test-runtime",
            hard_reset_session_each=False,
            allow_destructive=False,
            required_agent_mode="real_live",
        )
        scenario = {
            "id": "E-X",
            "agent_mode": "real_live",
            "steps": [
                {
                    "send_provider_hold_prompt": {
                        "ok_marker": "[OK]",
                        "late_marker": "[LATE]",
                    }
                },
                {
                    "wait_for_provider_hold_state": {
                        "ok_marker": "[OK]",
                        "late_marker": "[LATE]",
                    }
                },
            ],
            "assertions": [],
        }
        client = FakeClient()

        with (
            patch("run_tui_relay.time.sleep", return_value=None),
            patch(
                "run_tui_relay.wait_for_provider_hold_state",
                side_effect=assertions.AssertionError("provider hold missing"),
            ),
        ):
            result = driver.run_scenario(
                scenario,
                args=args,
                run_id="run-1",
                client=client,  # type: ignore[arg-type]
            )

        self.assertEqual(result["status"], "fail")
        self.assertTrue(result["real_provider_contacted"])
        self.assertEqual(result["agent_mode_actual"], "real_live")
        self.assertTrue(result["agent_mode_contract"]["satisfied"])
        self.assertEqual(result["failure_attribution"]["source"], "assertion")
        self.assertEqual(len(result["provider_hold_prompts"]), 1)
        self.assertTrue(
            any(message.startswith("### E2E TEARDOWN") for message in client.control_messages),
            client.control_messages,
        )

    def test_run_scenario_preserves_agent_mode_record_on_post_send_step_assertion(self):
        class FakeClient:
            base_url = "http://agentdesk.test"

            def __init__(self):
                self.control_messages: list[str] = []

            def send_control(self, channel_id, content):  # noqa: ARG002
                self.control_messages.append(content)
                return {"id": str(len(self.control_messages))}

            def fetch_messages(self, channel_id, *, limit=50, after_id=None):  # noqa: ARG002
                return []

            def send_prompt(self, channel_id, content, *, channel_kind="cc"):  # noqa: ARG002
                return {"id": "101"}

        args = Namespace(
            cell="codex-tui",
            channel_id="42",
            thread_channel_id=None,
            reset_before_each=False,
            dry_run=False,
            queue_runtime_root="/tmp/agentdesk-e2e-test-runtime",
            hard_reset_session_each=False,
            allow_destructive=False,
            required_agent_mode="real_live",
        )
        scenario = {
            "id": "E-X",
            "agent_mode": "real_live",
            "steps": [{"send_prompt": "hello"}, {"assert_health": {"status": "healthy"}}],
            "assertions": [],
        }
        client = FakeClient()

        with (
            patch("run_tui_relay.time.sleep", return_value=None),
            patch(
                "run_tui_relay.assert_health",
                side_effect=assertions.AssertionError("health failed"),
            ),
        ):
            result = driver.run_scenario(
                scenario,
                args=args,
                run_id="run-1",
                client=client,  # type: ignore[arg-type]
            )

        self.assertEqual(result["status"], "fail")
        self.assertTrue(result["real_provider_contacted"])
        self.assertEqual(result["agent_mode_actual"], "real_live")
        self.assertTrue(result["agent_mode_contract"]["satisfied"])
        self.assertEqual(result["failure_attribution"]["source"], "assertion")
        self.assertTrue(
            any(message.startswith("### E2E TEARDOWN") for message in client.control_messages),
            client.control_messages,
        )

    def test_run_scenario_preserves_agent_mode_record_on_post_send_exception(self):
        class FakeClient:
            base_url = "http://agentdesk.test"

            def __init__(self):
                self.control_messages: list[str] = []
                self.fetch_calls = 0

            def send_control(self, channel_id, content):  # noqa: ARG002
                self.control_messages.append(content)
                return {"id": str(len(self.control_messages))}

            def fetch_messages(self, channel_id, *, limit=50, after_id=None):  # noqa: ARG002
                self.fetch_calls += 1
                if self.fetch_calls >= 2:
                    raise RuntimeError("discord history read failed")
                return []

            def send_prompt(self, channel_id, content, *, channel_kind="cc"):  # noqa: ARG002
                return {"id": "101"}

        args = Namespace(
            cell="codex-tui",
            channel_id="42",
            thread_channel_id=None,
            reset_before_each=False,
            dry_run=False,
            queue_runtime_root="/tmp/agentdesk-e2e-test-runtime",
            hard_reset_session_each=False,
            allow_destructive=False,
            required_agent_mode="real_live",
        )
        scenario = {
            "id": "E-X",
            "agent_mode": "real_live",
            "steps": [{"send_prompt": "hello"}],
            "assertions": [],
        }
        client = FakeClient()

        with patch("run_tui_relay.time.sleep", return_value=None):
            result = driver.run_scenario(
                scenario,
                args=args,
                run_id="run-1",
                client=client,  # type: ignore[arg-type]
            )

        self.assertEqual(result["status"], "fail")
        self.assertTrue(result["real_provider_contacted"])
        self.assertEqual(result["agent_mode_actual"], "real_live")
        self.assertTrue(result["agent_mode_contract"]["satisfied"])
        self.assertEqual(result["failure_attribution"]["source"], "exception")
        self.assertIn("RuntimeError: discord history read failed", result["reason"])
        self.assertTrue(
            any(message.startswith("### E2E TEARDOWN") for message in client.control_messages),
            client.control_messages,
        )

    def test_run_scenario_does_not_mark_real_provider_when_send_prompt_fails(self):
        class FakeClient:
            base_url = "http://agentdesk.test"

            def __init__(self):
                self.control_messages: list[str] = []

            def send_control(self, channel_id, content):  # noqa: ARG002
                self.control_messages.append(content)
                return {"id": str(len(self.control_messages))}

            def fetch_messages(self, channel_id, *, limit=50, after_id=None):  # noqa: ARG002
                return []

            def send_prompt(self, channel_id, content, *, channel_kind="cc"):  # noqa: ARG002
                raise RuntimeError("dispatch refused before provider contact")

        args = Namespace(
            cell="codex-tui",
            channel_id="42",
            thread_channel_id=None,
            reset_before_each=False,
            dry_run=False,
            queue_runtime_root="/tmp/agentdesk-e2e-test-runtime",
            hard_reset_session_each=False,
            allow_destructive=False,
            required_agent_mode="real_live",
        )
        scenario = {
            "id": "E-X",
            "agent_mode": "real_live",
            "steps": [{"send_prompt": "hello"}],
            "assertions": [],
        }
        client = FakeClient()

        with patch("run_tui_relay.time.sleep", return_value=None):
            result = driver.run_scenario(
                scenario,
                args=args,
                run_id="run-1",
                client=client,  # type: ignore[arg-type]
            )

        self.assertEqual(result["status"], "fail")
        self.assertFalse(result["real_provider_contacted"])
        self.assertEqual(result["agent_mode_actual"], "none")
        self.assertFalse(result["agent_mode_contract"]["satisfied"])
        self.assertEqual(result["failure_attribution"]["source"], "exception")
        self.assertIn("dispatch refused before provider contact", result["reason"])
        self.assertTrue(
            any(message.startswith("### E2E TEARDOWN") for message in client.control_messages),
            client.control_messages,
        )

    def test_run_scenario_does_not_mark_real_provider_when_direct_input_send_fails(self):
        class FakeClient:
            base_url = "http://agentdesk.test"

            def __init__(self):
                self.control_messages: list[str] = []

            def send_control(self, channel_id, content):  # noqa: ARG002
                self.control_messages.append(content)
                return {"id": str(len(self.control_messages))}

            def fetch_messages(self, channel_id, *, limit=50, after_id=None):  # noqa: ARG002
                return []

        args = Namespace(
            cell="claude-tui",
            channel_id="42",
            thread_channel_id=None,
            reset_before_each=False,
            dry_run=False,
            queue_runtime_root="/tmp/agentdesk-e2e-test-runtime",
            hard_reset_session_each=False,
            allow_destructive=False,
            required_agent_mode="real_live",
        )
        scenario = {
            "id": "E-X",
            "agent_mode": "real_live",
            "steps": [{"send_keys": "hello"}],
            "assertions": [],
        }
        client = FakeClient()

        with (
            patch("run_tui_relay.time.sleep", return_value=None),
            patch("run_tui_relay.tmux.send_keys", return_value=False),
        ):
            result = driver.run_scenario(
                scenario,
                args=args,
                run_id="run-1",
                client=client,  # type: ignore[arg-type]
            )

        self.assertEqual(result["status"], "fail")
        self.assertFalse(result["real_provider_contacted"])
        self.assertEqual(result["agent_mode_actual"], "none")
        self.assertFalse(result["agent_mode_contract"]["satisfied"])
        self.assertEqual(result["failure_attribution"]["source"], "assertion")
        self.assertIn("tmux send-keys failed", result["reason"])
        self.assertTrue(
            any(message.startswith("### E2E TEARDOWN") for message in client.control_messages),
            client.control_messages,
        )

    def test_run_scenario_preserves_partial_concurrent_send_success(self):
        class FakeClient:
            base_url = "http://agentdesk.test"

            def __init__(self):
                self.control_messages: list[str] = []

            def send_control(self, channel_id, content):  # noqa: ARG002
                self.control_messages.append(content)
                return {"id": str(len(self.control_messages))}

            def fetch_messages(self, channel_id, *, limit=50, after_id=None):  # noqa: ARG002
                return []

            def send_prompt(self, channel_id, content, *, channel_kind="cc"):  # noqa: ARG002
                if content == "fail":
                    raise RuntimeError("dispatch refused before provider contact")
                return {"id": "101"}

        args = Namespace(
            cell="codex-tui",
            channel_id="42",
            thread_channel_id=None,
            reset_before_each=False,
            dry_run=False,
            queue_runtime_root="/tmp/agentdesk-e2e-test-runtime",
            hard_reset_session_each=False,
            allow_destructive=False,
            required_agent_mode="real_live",
        )
        scenario = {
            "id": "E-X",
            "agent_mode": "real_live",
            "steps": [{"send_prompts_concurrent": ["ok", "fail"]}],
            "assertions": [],
        }
        client = FakeClient()

        with patch("run_tui_relay.time.sleep", return_value=None):
            result = driver.run_scenario(
                scenario,
                args=args,
                run_id="run-1",
                client=client,  # type: ignore[arg-type]
            )

        self.assertEqual(result["status"], "fail")
        self.assertTrue(result["real_provider_contacted"])
        self.assertEqual(result["agent_mode_actual"], "real_live")
        self.assertTrue(result["agent_mode_contract"]["satisfied"])
        self.assertEqual(result["failure_attribution"]["source"], "assertion")
        self.assertEqual(
            result["concurrent_prompt_batches"],
            [[{"index": 0, "channel_id": "42", "message_id": "101"}]],
        )
        self.assertIn("send_prompts_concurrent failed", result["reason"])
        self.assertTrue(
            any(message.startswith("### E2E TEARDOWN") for message in client.control_messages),
            client.control_messages,
        )

    def test_run_scenario_posts_teardown_when_idle_assertion_fails(self):
        class FakeClient:
            base_url = "http://agentdesk.test"

            def __init__(self):
                self.control_messages: list[str] = []

            def send_control(self, channel_id, content):  # noqa: ARG002
                self.control_messages.append(content)
                return {"id": str(len(self.control_messages))}

            def fetch_messages(self, channel_id, *, limit=50, after_id=None):  # noqa: ARG002
                return []

        args = Namespace(
            cell="codex-tui",
            channel_id="42",
            thread_channel_id=None,
            reset_before_each=False,
            dry_run=False,
            queue_runtime_root="/tmp/agentdesk-e2e-test-runtime",
            hard_reset_session_each=False,
            allow_destructive=False,
        )
        scenario = {"id": "E-X", "agent_mode": "none", "steps": [], "assertions": []}
        client = FakeClient()

        with (
            patch("run_tui_relay.time.sleep", return_value=None),
            patch(
                "run_tui_relay.assert_cell_idle",
                side_effect=assertions.AssertionError("idle failed"),
            ),
        ):
            result = driver.run_scenario(
                scenario,
                args=args,
                run_id="run-1",
                client=client,  # type: ignore[arg-type]
            )

        self.assertEqual(result["status"], "fail")
        self.assertTrue(
            any(message.startswith("### E2E TEARDOWN") for message in client.control_messages),
            client.control_messages,
        )


class Issue3797E16QuiescenceRelease(unittest.TestCase):
    """#3797: E-16 is an executable live scenario, not a #2935 stub."""

    def setUp(self):
        self.scenarios_dir = ROOT / "tests" / "e2e" / "tui_relay" / "scenarios"
        self.e16 = next(
            scenario
            for scenario in driver.load_scenarios(self.scenarios_dir, cell="claude-tui")
            if scenario.get("id") == "E-16"
        )

    def test_e16_metadata_is_executable_live_real_provider(self):
        self.assertNotIn("skip_reason", self.e16)
        self.assertEqual(driver.scenario_agent_mode(self.e16), "real_live")
        self.assertEqual(driver.scenario_coverage_class(self.e16), "live")
        # The second prompt must be sent before the second marker wait, with no
        # intervening wait_idle_s — that is the post-delivery release window.
        step_keys = [next(iter(step)) for step in self.e16["steps"]]
        self.assertEqual(
            step_keys,
            [
                "send_prompt",
                "wait_for_discord_text",
                "send_prompt",
                "wait_for_discord_text",
                "wait_idle_s",
                "assert_health",
            ],
        )

    def test_e16_immediate_followup_relays_both_markers_and_returns_idle(self):
        class FakeClient:
            base_url = "http://agentdesk.test"

            def __init__(self):
                self.next_id = 5000
                self.prompts: list[str] = []
                self.rows: list[dict] = []

            def _id(self) -> str:
                self.next_id += 1
                return str(self.next_id)

            def send_control(self, channel_id, content):  # noqa: ARG002
                return {"id": self._id()}

            def send_prompt(self, channel_id, content, *, channel_kind="cc"):  # noqa: ARG002
                self.prompts.append(content)
                return {"id": self._id()}

            def fetch_messages(self, channel_id, *, after_id=None, limit=100):  # noqa: ARG002
                return [row for row in self.rows
                        if after_id is None or int(row["id"]) > int(after_id)][:limit]

        client = FakeClient()
        idle_calls: list[dict] = []

        def fake_wait(**kwargs):
            needle = str(kwargs.get("needle"))
            message = {
                "id": client._id(),
                "content": needle,
                "author": {"id": "adk-relay-bot", "bot": True},
                "type": 0,
                "timestamp": "2026-05-31T00:00:00Z",
            }
            client.rows.append(message)
            return message, [message]

        def fake_idle(**kwargs):
            idle_calls.append(kwargs)
            return {
                "status": "idle",
                "channel_id": kwargs.get("channel_id"),
                "mailboxes_seen": 1,
                "queue_files_clear": True,
                "mailbox_idle_evidence": {
                    "agent_turn_status": "idle",
                    "queue_depth": 0,
                    "has_cancel_token": False,
                    "inflight_state_present": False,
                    "active_user_message_id": None,
                    "relay_health": {"pending_discord_callback_msg_id": None},
                },
            }

        args = Namespace(
            cell="claude-tui",
            channel_id="42",
            thread_channel_id=None,
            queue_runtime_root="/tmp/agentdesk-e2e-test-runtime",
        )

        with (
            patch("run_tui_relay.time.sleep", return_value=None),
            patch(
                "run_tui_relay.wait_for_discord_text_with_tui_idle_draft_guard",
                side_effect=fake_wait,
            ),
            patch("run_tui_relay.assert_health", return_value={"status": "healthy"}),
            patch("run_tui_relay.assert_cell_idle", side_effect=fake_idle),
            patch("run_tui_relay.send_teardown_marker", return_value=None),
        ):
            record = driver.run_one_cell(
                scenario=self.e16,
                cell="claude-tui",
                channel_id="42",
                client=client,  # type: ignore[arg-type]
                run_id="run-1",
                dry_run=False,
                args=args,
            )

        # Two real prompts dispatched, both markers relayed, all scenario
        # assertions plus the post-scenario idle invariant passed.
        self.assertEqual(len(client.prompts), 2)
        self.assertIn("[E2E:E16:ONE]", client.prompts[0])
        self.assertIn("[E2E:E16:TWO]", client.prompts[1])
        self.assertTrue(record["real_provider_contacted"])
        self.assertEqual(record["agent_mode_actual"], "real_live")
        self.assertEqual(record["coverage_class_actual"], "live")
        self.assertEqual(len(idle_calls), 1)
        idle_specs = [
            entry
            for entry in record["assertions"]
            if entry.get("spec", {}).get("post_scenario_cell_idle")
        ]
        self.assertEqual(len(idle_specs), 1)
        self.assertTrue(idle_specs[0]["passed"])
        self.assertEqual(
            idle_specs[0]["details"]["mailbox_idle_evidence"]["queue_depth"], 0
        )


class _OutcomeFixture:
    def setUp(self):
        self.stack = contextlib.ExitStack()
        self.addCleanup(self.stack.close)
        self.root = Path(self.stack.enter_context(tempfile.TemporaryDirectory()))
        self.args = Namespace(
            cell="claude-tui", channel_id="99", thread_channel_id=None,
            base_url="http://agentdesk.test", scenarios=str(self.root), filter=None,
            output=str(self.root / "run"), phase_deadline_s=None, dry_run=False,
            reset_before_each=False, hard_reset_session_each=False, allow_destructive=True,
            required_agent_mode=None, required_coverage_class=None,
            queue_runtime_root=str(self.root / "runtime"), restart_target_override=None,
            restart_script=None, handoff_to_agent=None, handoff_from_agent=None,
            turn_start_timeout_s=1, final_refetches=1, final_refetch_interval_s=0,
        )
        self.client = SimpleNamespace(
            base_url=self.args.base_url, send=Mock(return_value={"id": "111"}),
            send_prompt=Mock(return_value={"id": "111"}),
            send_control=Mock(return_value={"id": "100"}), fetch_messages=Mock(return_value=[]),
        )
        self.real_idle = driver.assert_cell_idle
        self.real_api = driver._read_api_json
        self.real_detail = driver._read_health_detail
        self.blocked = self.stub(driver.subprocess, "run", side_effect=AssertionError("real process forbidden"))
        self.stub(driver.urllib.request, "urlopen", side_effect=AssertionError("real network forbidden"))
        self.stub(driver.lease, "acquire", side_effect=lambda *a, **k: contextlib.nullcontext())
        self.stub(driver.lease, "_read_lease", return_value={"run_id": "claude-tui-run"})
        self.stub(driver, "_arm_phase_deadline", return_value="inert")
        self.stub(driver, "_disarm_phase_deadline")
        self.stub(driver.time, "sleep")
        self.stub(driver, "reset_channel_state", side_effect=AssertionError("reset forbidden"))
        self.stub(driver, "hard_reset_provider_session", side_effect=AssertionError("hard reset forbidden"))
        self.idle = self.stub(driver, "assert_cell_idle", return_value={"status": "idle"})
        self.detail = self.stub(driver, "_read_health_detail", return_value=_health_detail(_idle_mailbox("99", "claude")))
        self.api = self.stub(driver, "_read_api_json", side_effect=lambda base, path, **k: (200, {"cluster_standby": False, "status": "healthy", "ok": True, "fully_recovered": True}) if path == "/api/health" else (200, {"sessions": []}))
        self.stub(driver, "parse_args", return_value=self.args)
        self.stub(driver.discord, "DiscordClient", return_value=self.client)
        self.stack.enter_context(patch.dict(driver.os.environ, {"AGENTDESK_E2E_ALLOW_DESTRUCTIVE": "1"}))

    def stub(self, obj, name, **kwargs):
        return self.stack.enter_context(patch.object(obj, name, **kwargs))

    def scenario(self, name="E-X", steps=None, *, durable=False):
        return {"id": name, "agent_mode": "real_live", "coverage_class": "live",
                "steps": steps if steps is not None else [{"send_prompt": "hello"}],
                "assertions": [], "durable_delivery_probe": durable}

    def main_result(self, *scenarios):
        output = io.StringIO()
        with patch.object(driver, "load_scenarios", return_value=list(scenarios)), contextlib.redirect_stdout(output):
            rc = driver.main()
        report = json.loads((self.root / "run/report.claude-tui.json").read_text())
        self.blocked.assert_not_called()
        return rc, report, output.getvalue()

    def assert_unevaluable(self, row):
        self.assertEqual(row["status"], "fail")
        self.assertEqual(row["failure_attribution"]["source"], "harness")
        self.assertEqual(row["failure_attribution"]["classification"], "unevaluable")


class FeatureOutcomeContract(_OutcomeFixture, unittest.TestCase):
    def load(self, scenario_id):
        path = next((ROOT / "tests/e2e/tui_relay/scenarios").glob(f"{scenario_id}-*.yaml"))
        return driver.yaml.safe_load(path.read_text())

    def feature_fixture(self, name="E-FEATURE", *, scenario_gate=True):
        scenario = self.scenario(name)
        if scenario_gate:
            scenario["requires_features"] = ["two_message_panel", "e2e_discord_control"]
        else:
            scenario["assertions"] = [{"requires_feature": "two_message_panel", "single_status_panel": True}]
        return scenario

    def test_phase_entry_lease_error_counts_unevaluable(self):
        self.args.phase_deadline_s = 1
        with patch.object(driver.lease, "acquire", side_effect=OSError("offline lease unavailable")), patch.object(
            driver, "run_scenario", wraps=driver.run_scenario
        ) as run_scenario:
            rc, report, _ = self.main_result(self.scenario(), self.scenario("E-NEXT"))
        run_scenario.assert_not_called()
        self.client.send.assert_not_called()
        self.client.send_prompt.assert_not_called()
        self.client.send_control.assert_not_called()
        self.assertEqual((rc, len(report["scenarios"])), (1, 1))
        self.assertEqual({key: report["totals"][key] for key in ("fail", "executed", "unevaluable")},
                         {"fail": 1, "executed": 0, "unevaluable": 1})
        self.assert_unevaluable(report["scenarios"][0])

    def test_disabled_assertion_returns_explicit_skip(self):
        spec = {"requires_feature": "two_message_panel", "single_status_panel": True}
        outcome = driver.run_assertion(spec, window=assertions.Window("100"), enabled_features=frozenset())
        self.assertIsInstance(outcome, dict)
        self.assertEqual(outcome["status"], "skipped")
        self.assertIsNone(outcome["passed"])
        self.assertEqual(outcome["required_feature"], "two_message_panel")

    def e15_turns(self, terminal):
        # Each turn's posts are stamped at its own send, so completion_per_turn attributes them per prompt.
        rows, sent = [], []
        line = "E15U-LINE-{:03} 🧪🌏🎯🪐🧪🌏🎯🪐 가나다라마바사".format
        turns = [["[E2E:E15:BEGIN]\nE15-LINE-010\n[E2E:E15:MID]\nE15-LINE-150\n[E2E:E15:END]"],
                 ["[E2E:E15U:BEGIN]\n" + "\n".join(map(line, range(1, 41))),
                  "\n".join(map(line, range(41, 61))) + "\n[E2E:E15U:MID]\n" + "\n".join(map(line, range(61, 91))),
                  "\n".join(map(line, range(91, 121))) + "\n[E2E:E15U:END]"]]

        def send_prompt(*_args, **_kwargs):
            sent_at = driver.dt.datetime.now(driver.dt.timezone.utc).isoformat()
            for body in turns[len(sent)] + ([terminal] if terminal != "absent" else []):
                rows.append({"id": str(120 + len(rows)), "content": body, "timestamp": sent_at,
                             "author": {"id": "provider", "bot": True}})
            sent.append(sent_at)
            return {"id": "111"}

        self.client.send_prompt.side_effect = send_prompt
        return rows

    @patch.dict("os.environ", {"AGENTDESK_E2E_RELAY_POLICY": '{"allowed_degraded_reasons":[]}'})
    def test_e9_e15_require_summary_and_reject_retired_panels_without_feature_gates(self):
        self.stub(driver, "restart_dcserver_for_e2e", return_value={"before": "a", "after": "b"})
        self.stub(driver, "assert_health", return_value={"status": "healthy"})
        for scenario_id in ("E-9", "E-15"):
            for terminal in ("-# ⏱️ 1분", "absent", "✅ 응답 완료"):
                with self.subTest(scenario=scenario_id, terminal=terminal):
                    self.client.send_prompt.reset_mock()
                    markers = (["[E2E:E9:STREAM_OK]", "[E2E:E9:END]"] if scenario_id == "E-9" else
                               ["[E2E:E15:BEGIN]", "E15-LINE-010", "[E2E:E15:MID]", "E15-LINE-150", "[E2E:E15:END]"])
                    stamp = driver.dt.datetime.now(driver.dt.timezone.utc)
                    rows = [{"id": "120", "content": "\n".join(markers), "timestamp": (stamp + driver.dt.timedelta(seconds=1)).isoformat(),
                             "author": {"id": "provider", "bot": True}}]
                    if terminal != "absent":
                        rows.append({**rows[0], "id": "130", "content": terminal, "timestamp": (stamp + driver.dt.timedelta(seconds=2)).isoformat()})
                    if scenario_id == "E-15":
                        rows = self.e15_turns(terminal)
                    self.client.fetch_messages.side_effect = lambda *a, **k: [
                        row for row in rows if self.client.send_prompt.called and int(row["id"]) > int(k.get("after_id") or 0)]
                    rc, report, _ = self.main_result(self.load(scenario_id))
                    result = report["scenarios"][0]
                    self.assertEqual((rc, result["status"]), (0, "pass") if terminal == "-# ⏱️ 1분" else (1, "fail"), result)
                    self.assertEqual(report["totals"]["skipped_assertions"], 0)
                    self.assertFalse(any(row.get("spec", {}).get("requires_feature") for row in result["assertions"]))

    def test_generic_feature_dormancy_and_unknown_are_disjoint(self):
        scenarios = [self.feature_fixture(f"E-FEATURE-{i}") for i in (1, 2, 3)]
        with patch.dict(driver.os.environ, {"AGENTDESK_E2E_FEATURES": ""}):
            rc, report, _ = self.main_result(*scenarios)
        self.assertEqual(rc, 0)
        self.assertEqual({k: report["totals"][k] for k in ("executed", "dormant", "skipped", "unevaluable", "skipped_assertions")},
                         {"executed": 0, "dormant": 3, "skipped": 3, "unevaluable": 0, "skipped_assertions": 0})
        for row in report["scenarios"]:
            self.assertEqual((row["status"], row["execution_status"]), ("skipped", "dormant"))
            self.assertEqual(row["required_features"], ["e2e_discord_control", "two_message_panel"])
            self.assertEqual(row["disabled_features"], row["required_features"])
            self.assertIn("disabled", row["dormant_reason"])
        self.client.send_prompt.assert_not_called()

    def test_missing_malformed_unreadable_features_stop_without_dormancy(self):
        real_get = driver.os.environ.get
        for value in (None, "two_message_panel,,bad", OSError("feature evidence unreadable")):
            for scenario_gate in (False, True):
                with self.subTest(value=value, scenario_gate=scenario_gate):
                    def get(key, default=None):
                        if key == "AGENTDESK_E2E_FEATURES":
                            if isinstance(value, Exception):
                                raise value
                            return value
                        return real_get(key, default)
                    with patch.object(driver.os.environ, "get", side_effect=get), patch.object(
                        driver, "run_one_cell", side_effect=AssertionError("feature preflight must refuse execution")
                    ):
                        rc, report, _ = self.main_result(self.feature_fixture(scenario_gate=scenario_gate), self.scenario("E-NEXT"))
                    self.assertEqual((rc, len(report["scenarios"])), (1, 1))
                    self.assert_unevaluable(report["scenarios"][0])
                    self.assertEqual(report["totals"]["dormant"], 0)
                    self.assertEqual(report["totals"]["unevaluable"], 1)
        self.client.send_prompt.assert_not_called()

    def test_dormant_cannot_satisfy_required_observed_coverage(self):
        for field, required in (("required_agent_mode", "real_live"), ("required_coverage_class", "live")):
            with self.subTest(field=field), patch.object(self.args, field, required), patch.dict(driver.os.environ, {"AGENTDESK_E2E_FEATURES": ""}):
                rc, report, _ = self.main_result(self.feature_fixture())
            self.assertEqual((rc, report["scenarios"][0]["status"]), (1, "fail"))
            self.assertEqual(report["totals"]["executed"], 0)
            self.assertEqual(report["totals"]["dormant"], 1)
        self.client.send_prompt.assert_not_called()

    def test_feature_snapshot_is_stable_and_dry_run_is_not_execution(self):
        scenario = self.scenario()
        scenario["assertions"] = [{"requires_feature": "two_message_panel", "single_status_panel": True}]
        self.client.send_prompt.side_effect = lambda *a, **k: driver.os.environ.update(AGENTDESK_E2E_FEATURES="two_message_panel") or {"id": "111"}
        with patch.dict(driver.os.environ, {"AGENTDESK_E2E_FEATURES": ""}):
            rc, report, _ = self.main_result(scenario)
        self.assertEqual((rc, report["totals"]["skipped_assertions"]), (0, 1))
        self.args.dry_run = True
        with patch.dict(driver.os.environ, {"AGENTDESK_E2E_FEATURES": "two_message_panel"}):
            rc, report, _ = self.main_result(scenario)
        self.assertEqual((rc, report["totals"]["pass"], report["totals"]["executed"], report["totals"]["dry_run"]), (0, 0, 0, 1))

    def test_legacy_assertion_rows_and_unevaluable_counts(self):
        rows = [{"status": "pass", "assertions": [{"passed": True}, {"status": "skipped"}]},
                {"status": "fail", "executed": True, "assertions": [{"status": "unevaluable", "passed": None}],
                 "failure_attribution": {"classification": "unevaluable"}}]
        totals = driver.feature_accounting.totals(rows)
        self.assertEqual((totals["executed"], totals["unevaluable"], totals["skipped_assertions"]), (1, 1, 1))
        self.assertEqual(rows[0]["assertion_totals"]["pass"], 1)
        self.assertEqual(rows[1]["assertion_totals"]["executed"], 0)


class HarnessOutcomeContract(_OutcomeFixture, unittest.TestCase):
    def test_generic_failure_continues_but_required_unreadability_stops(self):
        for stage in ("dispatch", "history"):
            with self.subTest(stage=stage):
                self.client.send_prompt.reset_mock(side_effect=True)
                self.client.fetch_messages.reset_mock(side_effect=True)
                if stage == "dispatch":
                    self.client.send_prompt.side_effect = [RuntimeError("dispatch failed"), {"id": "111"}]
                else:
                    self.client.fetch_messages.side_effect = [[], RuntimeError("history failed"), [], [], []]
                rc, report, output = self.main_result(self.scenario("E-GENERIC"), self.scenario("E-NEXT"))
                self.assertEqual((rc, [(r["id"], r["status"]) for r in report["scenarios"]]), (1, [("E-GENERIC", "fail"), ("E-NEXT", "pass")]))
                self.assertEqual(report["scenarios"][0]["failure_attribution"]["source"], "exception")
                self.assertNotIn("classification", report["scenarios"][0]["failure_attribution"])
                self.assertIn("running E-NEXT", output)
        self.client.send_prompt.reset_mock(side_effect=True)
        self.client.fetch_messages.reset_mock(side_effect=True)
        self.idle.side_effect = driver.HarnessEvidenceError("required idle unreadable")
        rc, report, output = self.main_result(self.scenario("E-REQUIRED"), self.scenario("E-NEXT"))
        self.assertEqual((rc, len(report["scenarios"])), (1, 1))
        self.assert_unevaluable(report["scenarios"][0])
        self.assertNotIn("running E-NEXT", output)

    def _assert_unreadable_restart_response(self, response):
        self.client.send_prompt.reset_mock()
        with patch.object(driver, "_read_api_json", side_effect=self.real_api), patch.object(driver, "_read_health_detail", side_effect=self.real_detail), patch.object(driver.urllib.request, "urlopen", side_effect=response if isinstance(response, Exception) else None, return_value=response):
            rc, report, output = self.main_result(self.scenario("E-RESTART", [{"restart_dcserver": {"target": "release"}}]), self.scenario("E-NEXT"))
        self.assert_unevaluable(report["scenarios"][0])
        self.assertEqual((rc, len(report["scenarios"]), self.client.send_prompt.call_count), (1, 1, 0))
        self.assertNotIn("running E-NEXT", output)

    def test_http_error_body_failures_are_typed_through_actual_restart(self):
        for error in (TimeoutError("body timeout"), OSError("body read"), http.client.IncompleteRead(b"{", 8), http.client.HTTPException("body protocol")):
            with self.subTest(error=type(error).__name__):
                class BrokenBody(io.BytesIO):
                    def read(self, *a, **k): raise error
                self._assert_unreadable_restart_response(urllib.error.HTTPError(self.args.base_url + "/api/health/detail", 503, "unavailable", {}, BrokenBody()))

    def test_success_body_http_failures_are_typed_through_actual_restart(self):
        for error in (TimeoutError("body timeout"), http.client.IncompleteRead(b"{", 8), http.client.HTTPException("body protocol")):
            with self.subTest(error=type(error).__name__):
                class BrokenResponse(FakeResponse):
                    def read(self): raise error
                self._assert_unreadable_restart_response(BrokenResponse(200, {}))

    def test_wrong_type_503_status_is_unreadable_through_actual_restart(self):
        for status in ([], {}, None, 1, False, 3.5):
            with self.subTest(status=status):
                payload = {**_health_detail(_idle_mailbox("99", "claude")), "status": status}
                self._assert_unreadable_restart_response(FakeResponse(503, payload))

    def test_http_body_interrupts_still_propagate(self):
        for error in (KeyboardInterrupt(), SystemExit(4)):
            for http_error in (False, True):
                with self.subTest(error=type(error).__name__, http_error=http_error):
                    class BrokenResponse(FakeResponse):
                        def read(self, *a, **k): raise error
                    response = urllib.error.HTTPError(self.args.base_url, 503, "unavailable", {}, BrokenResponse(503, {})) if http_error else BrokenResponse(200, {})
                    with patch.object(driver.urllib.request, "urlopen", side_effect=response if http_error else None, return_value=response):
                        with self.assertRaises(type(error)): self.real_api(self.args.base_url, "/api/health/detail")
                    response.close()
                    self.assertTrue(response.fp.closed if http_error else response.closed)
        self.blocked.assert_not_called()

    def test_selected_prebody_exception_identity_and_legacy_bounds(self):
        self.args.reset_before_each = True
        with patch.object(driver, "reset_channel_state", side_effect=RuntimeError("inert prebody failure")):
            with self.assertRaises(RuntimeError): self.main_result(self.scenario("E-SELECTED"))
            self.args.phase_deadline_s = 1
            rc, report, output = self.main_result(self.scenario("E-SELECTED"), self.scenario("E-NEXT"))
        self.assertEqual((rc, [row["id"] for row in report["scenarios"]]), (1, ["E-SELECTED"]))
        row = report["scenarios"][0]
        self.assertEqual((row["cell"], row["provider"], row["runtime"]), ("claude-tui", "claude", "tui"))
        self.assertIn("E-SELECTED phase unevaluable", row["reason"])
        self.assertEqual(report["totals"]["unevaluable"], 1)
        self.assert_unevaluable(row)
        self.assertNotIn("running E-NEXT", output)
        with patch.object(driver.lease, "acquire", side_effect=RuntimeError("inert lease setup failure")):
            rc, report, _ = self.main_result(self.scenario("E-SELECTED"))
        self.assertEqual((rc, [row["id"] for row in report["scenarios"]]), (1, ["E-SELECTED"]))
        self.assertEqual(report["totals"]["unevaluable"], 1)
        self.assert_unevaluable(report["scenarios"][0])
        self.client.send_control.assert_not_called()
        self.client.send_prompt.assert_not_called()

    def test_idle_unreadable_survives_run_one_wrap(self):
        self.idle.side_effect = driver.HarnessEvidenceError("required idle read unavailable")
        rc, report, output = self.main_result(self.scenario(), self.scenario("E-NEXT"))
        self.assertEqual(rc, 1)
        self.assertEqual(len(report["scenarios"]), 1)
        self.assert_unevaluable(report["scenarios"][0])
        self.idle.assert_called_once()
        self.assertIn("required idle read unavailable", report["scenarios"][0]["reason"])
        self.assertTrue(report["scenarios"][0]["real_provider_contacted"])
        self.assertEqual(self.client.send_prompt.call_count, 1)
        self.assertNotIn("running E-NEXT", output)

    def test_restart_guard_type_and_valid_foreign_busy(self):
        restart = self.scenario(steps=[{"restart_dcserver": {"target": "release"}}])
        for typed in (True, False):
            with self.subTest(typed=typed):
                self.client.send_control.reset_mock()
                self.detail.side_effect = driver.HarnessEvidenceError("required health unreadable") if typed else None
                self.detail.return_value = _health_detail(_busy_mailbox("88", "codex"))
                rc, report, output = self.main_result(restart, self.scenario("E-NEXT"))
                self.assertEqual(rc, 1)
                if typed:
                    self.assert_unevaluable(report["scenarios"][0])
                    self.assertEqual(len(report["scenarios"]), 1)
                    self.assertNotIn("running E-NEXT", output)
                else:
                    self.assertEqual(report["scenarios"][0]["failure_attribution"]["source"], "assertion")
                    self.assertEqual(len(report["scenarios"]), 2)
                    self.assertIn("live mailbox state outside cell", report["scenarios"][0]["reason"])
                    self.assertTrue(any("TEARDOWN" in call.args[1] for call in self.client.send_control.call_args_list))

    HEALTHY = {"cluster_standby": False, "status": "healthy", "ok": True, "fully_recovered": True}

    def degraded(self, reasons, *, recovered=True):
        return {**self.HEALTHY, "status": "degraded", "ok": False, "degraded": True,
                "degraded_reasons": reasons, "fully_recovered": recovered}

    def health_steps_result(self, name, steps, after, *, kickstart_rc=0, incarnations=("boot-before", "boot-after")):
        # /api/health stays healthy until launchctl ran, then serves `after` in order; the clock advances on sleep.
        kicked, reads, clock = [], [], [0.0]
        has_restart = any("restart_dcserver" in step for step in steps)

        def health(base, path, **k):
            if path == "/api/health/detail":
                incarnation = incarnations[1] if kicked else incarnations[0]
                return 200, {} if incarnation is None else {"boot_incarnation": incarnation}
            if path != "/api/health":
                return 200, {"sessions": []}
            if has_restart and not kicked:
                return 200, self.HEALTHY
            reads.append(path)
            return 200, after[min(len(reads), len(after)) - 1]

        def kickstart(cmd, **k):
            kicked.append(cmd[:3])
            return subprocess.CompletedProcess(cmd, kickstart_rc, "", "kickstart refused" if kickstart_rc else "")

        self.api.side_effect = health
        driver.time.sleep.side_effect = lambda seconds: clock.__setitem__(0, clock[0] + seconds)
        with patch.object(driver.time, "monotonic", side_effect=lambda: clock[0]), \
                patch.object(driver.subprocess, "run", side_effect=kickstart):
            _, report, _ = self.main_result(self.scenario(name, steps + [{"send_prompt": "after health"}]))
        self.assertEqual(kicked, [["launchctl", "kickstart", "-k"]] if has_restart and incarnations[0] else [])
        return report["scenarios"][0]

    def test_restart_records_changed_boot_incarnation(self):
        row = self.health_steps_result("E-X", [{"restart_dcserver": {"target": "release"}}], [self.HEALTHY])
        self.assertEqual(row["status"], "pass", row.get("reason"))
        self.assertEqual(row["restart_incarnations"], [{"target": "release", "before": "boot-before", "after": "boot-after"}])

    def test_restart_fails_when_boot_incarnation_does_not_change(self):
        # kickstart rc=0 and healthy health are not proof: the same process may still be answering.
        row = self.health_steps_result("E-X", [{"restart_dcserver": {"target": "release"}}], [self.HEALTHY],
                                       incarnations=("boot-same", "boot-same"))
        self.assertEqual(row["status"], "fail")
        self.assertEqual(row["failure_attribution"]["source"], "assertion")
        self.assertIn("boot_incarnation stayed boot-same", row["reason"])
        self.assertIn("restart not observed", row["reason"])
        self.client.send_prompt.assert_not_called()

    def test_restart_without_boot_incarnation_is_unevaluable_and_never_kicks(self):
        for incarnations in ((None, None), ("boot-before", None)):
            with self.subTest(incarnations=incarnations):
                row = self.health_steps_result("E-X", [{"restart_dcserver": {"target": "release"}}], [self.HEALTHY],
                                               incarnations=incarnations)
                self.assert_unevaluable(row)
                self.assertIn("has no boot_incarnation", row["reason"])

    def test_restart_health_wait_takes_assert_health_allowlist(self):
        # A fully recovered restart can keep only the bulk baseline degraded reasons.
        baseline = ["tui_o:released:900000000008476341", "tui_o:too_many_readers:99"]
        allow = {"require_status": ["healthy", "degraded"], "allowed_degraded_reasons": baseline}
        for options, after, missing in ((allow, self.degraded(baseline), None),
                                        (allow, self.degraded(baseline + ["tui_o:unexpected:7"]), "tui_o:unexpected:7"),
                                        (allow, self.degraded(baseline, recovered=False), "fully_recovered=false"),
                                        ({}, self.degraded(baseline), "status=degraded"), ({}, self.HEALTHY, None)):
            with self.subTest(options=options, after=after):
                row = self.health_steps_result("E-X", [{"restart_dcserver": {"target": "release", **options}}], [after])
                self.assertEqual(row["status"], "fail" if missing else "pass", row.get("reason"))
                if missing:
                    self.assertIn("did not become healthy", row["reason"])
                    self.assertIn(missing, row["reason"])

    def test_restart_fails_when_launchctl_kickstart_fails(self):
        # A refused kickstart must not pass against the old server that still answers healthy.
        row = self.health_steps_result("E-X", [{"restart_dcserver": {"target": "release"}}], [self.HEALTHY],
                                       kickstart_rc=113)
        self.assertEqual(row["status"], "fail")
        self.assertIn("launchctl kickstart failed", row["reason"])
        self.assertIn("kickstart refused", row["reason"])

    def test_bulk_baseline_scenarios_hold_through_final_health(self):
        load = lambda name: driver.yaml.safe_load((ROOT / "tests/e2e/tui_relay/scenarios" / f"{name}.yaml").read_text())
        baseline = ["tui_o:released:41", "tui_o:too_many_readers:42", "relay_verdict_unknown_codex_43"]
        environment = {"AGENTDESK_E2E_RELAY_POLICY": json.dumps({"allowed_degraded_reasons": baseline})}
        for name in ("E-9-restart-mid-stream", "E-19-session-continuity-after-restart",
                     "E-53-claude-autonomous-background-turn", "E-54-discord-stop-active-and-idle",
                     "E-63-input-order-across-restart"):
            data = load(name)
            driver.validate_scenario_schema(data)
            steps = [step for step in data["steps"] if {"restart_dcserver", "assert_health"} & step.keys()]
            steady = {**self.degraded(baseline), "global_active": 0, "global_finalizing": 0}
            lead = [steady] * (len(steps) - 1)
            for last, missing in ((steady, None), ({**steady, "degraded_reasons": baseline + ["tui_o:released:44"]},
                                                   "tui_o:released:44"),
                                  ({**steady, "fully_recovered": False}, "fully_recovered=false")):
                with self.subTest(name=name, missing=missing), patch.dict("os.environ", environment):
                    row = self.health_steps_result(data["id"], steps, lead + [last])
                    self.assertEqual(row["status"], "fail" if missing else "pass", row.get("reason"))
                    if missing:
                        self.assertIn(missing, row["reason"])

    def test_invalid_operator_policy_fails_before_discord(self):
        baseline = self.scenario(steps=[{"assert_health": {"allowed_degraded_reasons": "operator_baseline"}}])
        e22 = self.scenario("E-22")
        e22["assertions"] = [{"no_duplicate_marker_with_known_gap": {
            "marker": driver.known_gap.PRE, "known_gap": driver.known_gap.PROFILE,
        }}]
        cases = (
            (baseline, "null", "AGENTDESK_E2E_RELAY_POLICY"),
            (baseline, '{"allowed_degraded_reasons":["tui_o:released:*"]}', "allowed_degraded_reasons"),
            (baseline, '{"allowed_degraded_reasons":["target_mailbox:claude:pending_queue_depth<=2"]}',
             "allowed_degraded_reasons"),
            (e22, '{}', "e22_channel_id"),
            (e22, '{"e22_channel_id":42}', "e22_channel_id"),
            (e22, '{"e22_channel_id":"042"}', "e22_channel_id"),
        )
        for scenario, policy, error_field in cases:
            with self.subTest(policy=policy), patch.dict("os.environ", {"AGENTDESK_E2E_RELAY_POLICY": policy}):
                rc, report, _ = self.main_result(scenario)
                row, = report["scenarios"]
                self.assertEqual((rc, row["status"], row["failure_attribution"]["source"]), (1, "fail", "config"))
                self.assertIn(error_field, row["reason"])
                self.client.send_control.assert_not_called()

    def test_safety_recheck_precedes_mode_gates_without_teardown(self):
        for source in ("harness", "safety"):
            for required in (None, "real_live"):
                with self.subTest(source=source, required=required):
                    self.args.required_agent_mode = required
                    self.client.send_control.reset_mock()
                    self.client.send.reset_mock()
                    self.client.send_prompt.reset_mock()
                    refusal = {"status": "unevaluable", "dirty_active_residue": True,
                               "failure_attribution": driver._failure_attribution(source, "refused recheck")}
                    with patch.object(driver, "durable_probe_safety_gate", side_effect=[{"status": "idle"}, refusal]):
                        planned = [self.scenario(steps=[{"send_discord_prompt": "probe"}], durable=True)]
                        rc, report, _ = self.main_result(*(planned + ([self.scenario("E-NEXT")] if source == "harness" else [])))
                    row = report["scenarios"][0]
                    self.assertEqual((rc, row["status"], row["reason"]), (1, "fail", "refused recheck"))
                    self.assertEqual(row["failure_attribution"]["source"], source)
                    self.assertEqual(len(report["scenarios"]), 1)
                    self.assertEqual(self.client.send_control.call_count, 1)  # existing setup only
                    self.client.send.assert_not_called()
                    self.client.send_prompt.assert_not_called()

    def test_placeholder_absence_and_read_errors_reach_classified_first_guard(self):
        provider = Path(self.args.queue_runtime_root) / "discord_queued_placeholders" / "claude"
        target = provider / "token/99.json"
        target.parent.mkdir(parents=True)
        original_stat, original_iter, original_read = Path.stat, Path.iterdir, Path.read_text
        cases = ("absent-dir", "absent-file", "permission", "io", "wrong-kind",
                 "iter-create", "iter-consume", "read", "json", "nonempty", "empty")
        for case in cases:
            with self.subTest(case=case):
                target.write_text("{" if case == "json" else "[1]" if case == "nonempty" else "[]")
                self.client.send_control.reset_mock()
                def get_stat(path, *a, **k):
                    if path == provider:
                        if case == "absent-dir": raise FileNotFoundError(errno.ENOENT, "fixture")
                        if case in {"permission", "io"}: raise OSError(errno.EACCES if case == "permission" else errno.EIO, "fixture")
                        if case == "wrong-kind": return SimpleNamespace(st_mode=stat.S_IFREG)
                    if path == target and case == "absent-file": raise FileNotFoundError(errno.ENOENT, "fixture")
                    return original_stat(path, *a, **k)
                def iterate(path):
                    if path == provider and case == "iter-create": raise OSError(errno.EIO, "iterate")
                    if path == provider and case == "iter-consume":
                        def failed():
                            yield target.parent
                            raise OSError(errno.EIO, "consume")
                        return failed()
                    return original_iter(path)
                def read(path, *a, **k):
                    if path == target and case == "read": raise OSError(errno.EIO, "read")
                    return original_read(path, *a, **k)
                with patch.object(Path, "stat", get_stat), patch.object(Path, "iterdir", iterate), patch.object(Path, "read_text", read):
                    rc, report, output = self.main_result(self.scenario(steps=[{"send_discord_prompt": "probe"}], durable=True), self.scenario("E-NEXT"))
                first = report["scenarios"][0]
                if case in {"absent-dir", "absent-file", "empty"}:
                    self.assertEqual(first["status"], "pass")
                elif case == "nonempty":
                    self.assertEqual(first["failure_attribution"]["source"], "safety")
                    self.assertEqual(first["status"], "fail")
                else:
                    self.assert_unevaluable(first)
                    self.assertEqual((rc, len(report["scenarios"])), (1, 1))
                    self.client.send_control.assert_not_called()
                    self.assertNotIn("running E-NEXT", output)

    def test_required_api_unreadability_and_readable_product_shape(self):
        for response in (FakeRawResponse(200, "bad-json"), FakeResponse(503, {}), urllib.error.URLError("offline")):
            with self.subTest(response=type(response).__name__), patch.object(driver.urllib.request, "urlopen", side_effect=response if isinstance(response, Exception) else None, return_value=response):
                with self.assertRaises(driver.HarnessEvidenceError): self.real_api(self.args.base_url, "/api/health")
        with patch.object(driver, "_read_api_json", return_value=(200, {})):
            with self.assertRaises(assertions.AssertionError) as caught: self.real_detail(self.args.base_url)
            self.assertNotIsInstance(caught.exception, driver.HarnessEvidenceError)

    def test_readable_503_health_keeps_product_and_restart_guards(self):
        busy = _health_detail(_busy_mailbox("88", "codex"), status="unhealthy")
        idle = _health_detail(_idle_mailbox("99", "claude"))
        for detail, refused in ((busy, True), ({**idle, "global_finalizing": 1}, True), (idle, False)):
            with self.subTest(refused=refused, finalizing=detail["global_finalizing"]), patch.object(driver, "_read_health_detail", side_effect=self.real_detail), patch.object(driver, "_read_api_json", side_effect=self.real_api), patch.object(driver.urllib.request, "urlopen", _fake_urlopen_for({"/api/health/detail": [(503, detail)], "/api/sessions": [(200, {"sessions": []})]})):
                if refused:
                    with self.assertRaises(assertions.AssertionError) as caught:
                        driver._guard_no_foreign_active_turns(self.args.base_url, "99", "claude-tui", finalizing_drain_timeout_s=0)
                    self.assertNotIsInstance(caught.exception, driver.HarnessEvidenceError)
                else: driver._guard_no_foreign_active_turns(self.args.base_url, "99", "claude-tui")
        for status, payload, path in ((503, {"error": "offline"}, "/api/health"), (503, {"status": "healthy", "ok": True, "fully_recovered": True}, "/api/health/detail"), (502, idle, "/api/health/detail"), (503, idle, "/api/sessions")):
            with self.subTest(status=status, path=path), patch.object(driver.urllib.request, "urlopen", return_value=FakeResponse(status, payload)):
                with self.assertRaises(driver.HarnessEvidenceError): self.real_api(self.args.base_url, path)

    def test_terminal_observation_and_attempt_exhaustion_preserve_type(self):
        bad = driver.HarnessEvidenceError("last read failed")
        product = assertions.AssertionError("valid busy")
        for probe in ("health", "idle"):
            for sequence, expected in (([product, bad], driver.HarnessEvidenceError), ([bad, product], assertions.AssertionError), ([], driver.HarnessEvidenceError)):
                with self.subTest(probe=probe, sequence=len(sequence)):
                    ticks = iter([0, 0, 0.5, 2]) if sequence else iter([0, 2])
                    with patch.object(driver.time, "monotonic", side_effect=lambda: next(ticks)), patch.object(driver, "_read_api_json", side_effect=sequence), patch.object(driver, "_read_health_detail", side_effect=sequence):
                        with self.assertRaises(expected) as caught:
                            if probe == "health": driver.wait_for_health(self.args.base_url, timeout_s=1, poll_interval_s=0)
                            else: self.real_idle(base_url=self.args.base_url, channel_id="99", cell="claude-tui", runtime_root=Path(self.args.queue_runtime_root), timeout_s=1, poll_interval_s=0)
                        self.assertEqual(isinstance(caught.exception, driver.HarnessEvidenceError), expected is driver.HarnessEvidenceError)
        with patch.object(driver.time, "monotonic", return_value=0), patch.object(driver, "_assert_health_once", side_effect=bad) as attempt:
            with self.assertRaises(assertions.AssertionError) as caught: driver.assert_health(self.args.base_url, {"timeout_s": 1, "poll_interval_s": 0})
            self.assertIsInstance(caught.exception, driver.HarnessEvidenceError)
            self.assertIs(caught.exception, bad)
            self.assertEqual(attempt.call_count, 12)
        for probe in ("health", "idle"):
            with patch.object(driver, "_read_api_json", side_effect=[bad, (200, {"status": "healthy", "ok": True, "fully_recovered": True})]), patch.object(driver, "_read_health_detail", side_effect=[bad, _health_detail(_idle_mailbox("99", "claude"))]):
                if probe == "health": driver.wait_for_health(self.args.base_url, timeout_s=1, poll_interval_s=0)
                else: self.real_idle(base_url=self.args.base_url, channel_id="99", cell="claude-tui", runtime_root=Path(self.args.queue_runtime_root), timeout_s=1, poll_interval_s=0)


class PhasePartialEvidenceContract(_OutcomeFixture, unittest.TestCase):
    def test_deadline_normalizes_body_and_existing_handlers_once(self):
        for failure in ("body", "step", "assertion", "exception"):
            with self.subTest(failure=failure):
                self.args.phase_deadline_s = 1
                self.client.send_control.side_effect = lambda channel, text: {"id": "100"} if "SETUP" in text else (_ for _ in ()).throw(driver.PhaseDeadlineExpired("phase"))
                if failure == "step":
                    self.idle.side_effect = assertions.AssertionError("valid idle failure")
                    self.client.fetch_messages.side_effect = None
                else:
                    self.idle.side_effect = None
                    error = driver.PhaseDeadlineExpired("phase") if failure == "body" else assertions.AssertionError("valid assertion") if failure == "assertion" else RuntimeError("history failed")
                    self.client.fetch_messages.side_effect = [[], error]
                scenario = self.scenario(steps=[{"send_discord_prompt": "probe"}], durable=True)
                scenario["assertions"] = [{"raw_message_count_between_markers": {"min": 0, "max": 2}}]
                rc, report, _ = self.main_result(scenario)
                row = report["scenarios"][0]
                self.assertEqual((rc, report["totals"]["fail"], len(report["scenarios"])), (1, 1, 1))
                self.assert_unevaluable(row)
                self.assertIn("durable_record_probe", row)
                self.assertEqual(row["durable_record_probe"]["inbound_prompt_id"], "111")
                self.assertTrue(row["real_provider_contacted"])
                self.assertEqual(row["agent_mode_actual"], "real_live")
                self.assertIn("completed_at", row)
                self.assertEqual(len(row["assertions"]), len({json.dumps(x, sort_keys=True) for x in row["assertions"]}))
                if failure == "step": self.assertEqual(len(row["assertions"]), 1)

    def test_nested_handler_deadline_keeps_plain_send_id_and_contact(self):
        # Not E-35: a plain prompt whose deadline lands in the assertion handler's teardown.
        for step in ("send_prompt", "send_discord_prompt"):
            with self.subTest(step=step):
                self.args.phase_deadline_s = 1
                self.client.send_control.side_effect = lambda channel, text: {"id": "100"} if "SETUP" in text else (_ for _ in ()).throw(driver.PhaseDeadlineExpired("phase"))
                self.client.fetch_messages.side_effect = [[], assertions.AssertionError("valid assertion")]
                rc, report, _ = self.main_result(self.scenario(steps=[{step: "probe"}]))
                row = report["scenarios"][0]
                self.assertEqual(rc, 1)
                self.assert_unevaluable(row)
                self.assertIn("prior: assertion: valid assertion", row["reason"])
                self.assertEqual(row["prompt_sends"], [{"step": step, "send_state": "acknowledged", "message_id": "111"}])
                self.assertTrue(row["real_provider_contacted"])
                self.assertEqual(row["agent_mode_actual"], "real_live")

    def test_deadline_before_plain_ack_reports_attempt_without_contact(self):
        self.client.send_prompt.side_effect = driver.PhaseDeadlineExpired("pre-ack")
        rc, report, _ = self.main_result(self.scenario())
        row = report["scenarios"][0]
        self.assertEqual(rc, 1)
        self.assertEqual(row["prompt_sends"], [{"step": "send_prompt", "send_state": "attempted"}])
        self.assertFalse(row["real_provider_contacted"])

    def test_deadline_inside_handler_refresh_preserves_ack(self):
        self.client.fetch_messages.side_effect = [[], assertions.AssertionError("already failed")]
        original = driver._refresh_agent_mode_record
        calls = []
        def once(*args, **kwargs):
            calls.append(True)
            if len(calls) == 1: raise driver.PhaseDeadlineExpired("handler refresh")
            return original(*args, **kwargs)
        with patch.object(driver, "_refresh_agent_mode_record", side_effect=once):
            rc, report, _ = self.main_result(self.scenario(steps=[{"send_discord_prompt": "probe"}], durable=True))
        row = report["scenarios"][0]
        self.assertIn("durable_record_probe", row)
        self.assertEqual((rc, row["durable_record_probe"]["inbound_prompt_id"]), (1, "111"))
        self.assertEqual(row["agent_mode_actual"], "real_live")
        self.assertIn("already failed", row["reason"])

    def test_deadline_before_ack_and_controlled_facts_are_honest(self):
        self.args.phase_deadline_s = 1
        self.client.send.side_effect = driver.PhaseDeadlineExpired("pre-ack")
        rc, report, _ = self.main_result(self.scenario(steps=[{"send_discord_prompt": "probe"}], durable=True))
        row = report["scenarios"][0]
        self.assertEqual(rc, 1)
        self.assertIn("durable_record_probe", row)
        self.assertFalse(row["real_provider_contacted"])
        self.assertNotIn("inbound_prompt_id", row["durable_record_probe"])
        self.detail.side_effect = driver.PhaseDeadlineExpired("controlled")
        rc, report, _ = self.main_result(self.scenario(steps=[{"restart_dcserver": {"target": "release"}}]))
        row = report["scenarios"][0]
        self.assertEqual(rc, 1)
        self.assertIn("controlled_harness_evidence", row)
        self.assertTrue(row["controlled_harness_evidence"])
        self.assertEqual(row["agent_mode_actual"], "controlled")
        self.assertEqual(row["coverage_class_actual"], "live")

    def test_ack_only_deadline_does_not_invent_contact(self):
        with patch.object(driver, "_mark_real_provider_contacted", side_effect=driver.PhaseDeadlineExpired("ack-only")):
            rc, report, _ = self.main_result(self.scenario(steps=[{"send_discord_prompt": "probe"}], durable=True))
        row = report["scenarios"][0]
        self.assertIn("durable_record_probe", row)
        self.assertEqual((rc, row["durable_record_probe"]["inbound_prompt_id"]), (1, "111"))
        self.assertFalse(row["real_provider_contacted"])

    def test_prior_completed_result_and_terminal_report_order(self):
        self.client.fetch_messages.side_effect = [[], [], [], driver.PhaseDeadlineExpired("second")]
        original_print = print
        def observe(*parts, **kwargs):
            if "→ fail" in " ".join(map(str, parts)):
                self.assertEqual(json.loads((self.root / "run/report.claude-tui.json").read_text())["totals"]["fail"], 1)
            original_print(*parts, **kwargs)
        with patch("builtins.print", side_effect=observe):
            rc, report, _ = self.main_result(self.scenario("E-FIRST"), self.scenario("E-SECOND"))
        self.assertEqual((rc, [r["id"] for r in report["scenarios"]]), (1, ["E-FIRST", "E-SECOND"]))
        self.assertEqual(report["scenarios"][0]["status"], "pass")
        self.assert_unevaluable(report["scenarios"][1])

    def test_general_interrupts_propagate_without_cleanup(self):
        for error in (KeyboardInterrupt(), SystemExit(2)):
            with self.subTest(error=type(error).__name__):
                self.client.send_control.reset_mock()
                self.client.fetch_messages.side_effect = error
                with self.assertRaises(type(error)): self.main_result(self.scenario())
                self.assertEqual(self.client.send_control.call_count, 1)


class RestartTargetParameterized(_OutcomeFixture, unittest.TestCase):
    """The run, not the YAML, names the restarted server; a mismatch is refused before any send."""

    def restart_step(self, scenario_id):
        path = next((ROOT / "tests/e2e/tui_relay/scenarios").glob(f"{scenario_id}-*.yaml"))
        return next(step for step in driver.yaml.safe_load(path.read_text())["steps"] if "restart_dcserver" in step)

    def test_no_active_scenario_hard_codes_a_restart_target(self):
        for path in sorted((ROOT / "tests/e2e/tui_relay/scenarios").glob("*.yaml")):
            for step in driver.yaml.safe_load(path.read_text()).get("steps") or []:
                if "restart_dcserver" in step:
                    with self.subTest(path=path.name):
                        self.assertNotIn("target", step["restart_dcserver"] or {})

    @patch.dict("os.environ", {"AGENTDESK_E2E_RELAY_POLICY": '{"allowed_degraded_reasons":[]}'})
    def test_restart_scenarios_restart_the_server_under_test(self):
        restart = self.stub(driver, "restart_dcserver_for_e2e", return_value={"before": "a", "after": "b"})
        for base_url, override, expected in (("http://127.0.0.1:8791", None, "release"),
                                             ("http://127.0.0.1:8797", None, "dev"),
                                             ("http://agentdesk.test", "dev", "dev"),
                                             ("http://agentdesk.test", None, "release")):
            for scenario_id in ("E-8", "E-9", "E-10", "E-14", "E-61", "E-63"):
                with self.subTest(base_url=base_url, override=override, scenario=scenario_id):
                    restart.reset_mock()
                    self.args.base_url, self.args.restart_target_override = base_url, override
                    scenario = {**self.scenario(scenario_id, [self.restart_step(scenario_id)]), "agent_mode": "controlled"}
                    rc, report, _ = self.main_result(scenario)
                    self.assertEqual((rc, report["scenarios"][0]["status"]), (0, "pass"), report["scenarios"][0].get("reason"))
                    self.assertEqual(restart.call_args.kwargs["target"], expected)

    def test_target_disagreeing_with_base_url_is_refused_before_any_send(self):
        restart = self.stub(driver, "restart_dcserver_for_e2e", return_value={"before": "a", "after": "b"})
        for base_url, override, declared in (("http://127.0.0.1:8791", None, "dev"),
                                             ("http://127.0.0.1:8791", "dev", None),
                                             ("http://127.0.0.1:8797", None, "release")):
            with self.subTest(base_url=base_url, override=override, declared=declared):
                self.client.send_prompt.reset_mock()
                self.client.send_control.reset_mock()
                self.args.base_url, self.args.restart_target_override = base_url, override
                step = {"restart_dcserver": {"target": declared} if declared else {}}
                rc, report, _ = self.main_result(self.scenario("E-X", [{"send_prompt": "hello"}, step]))
                row = report["scenarios"][0]
                self.assertEqual((rc, row["status"]), (1, "fail"))
                self.assertEqual(row["failure_attribution"]["source"], "config")
                self.assertIn("does not match base URL", row["reason"])
                self.client.send_control.assert_not_called()
                self.client.send_prompt.assert_not_called()
        restart.assert_not_called()


class E37CodexModelLocalControl(unittest.TestCase):
    """Runs the shipped E-37 YAML on a fake clock; each simulated request costs REQUEST_S."""

    NOTICE = "`/model` 은 로컬에서 끝나는 Codex 컨트롤이라 provider 턴을 만들지 않았습니다."
    REQUEST_S = 0.05

    def run_e37(self, fault: str | None = None, request_s: float = REQUEST_S) -> dict:
        scenario = driver.yaml.safe_load(
            (ROOT / "tests/e2e/tui_relay/scenarios/E-37-codex-model-local-control.yaml").read_text()
        )
        clock, messages, sent, rows = [1000.0], [], {}, []

        def post(content: str, author: str = "7") -> str:
            mid = str(100 + len(messages))
            messages.append({"id": mid, "content": content, "author": {"id": author, "bot": True}, "type": 0})
            return mid

        def turn(owner: str, start: float, stop: float, sources: list | None = None) -> None:
            rows.append((start, stop, {"channel_id": "42", "user_msg_id": owner, "source_message_ids": sources or []}))

        def request() -> float:
            started = clock[0]
            clock[0] += request_s
            return started

        class Client:
            base_url = "http://agentdesk.test"

            def send_control(self, channel_id, content):  # noqa: ARG002
                return {"id": "1"}

            def send(self, channel_id, content):  # noqa: ARG002
                now, mid = request(), post(content, author=assertions.OUR_BOT_ID)
                if content == "/model":
                    sent["/model"] = mid
                    post(E37CodexModelLocalControl.NOTICE)
                    if fault == "model_turn_open_at_first_read":
                        turn(mid, now + 0.02, now + 0.5)
                elif "AFTER-MODEL" in content:
                    sent["prompt"] = mid
                    if fault == "prompt_behind_model_turn":
                        turn(sent["/model"], now, now + 0.5)
                    admitted = now + {"prompt_behind_model_turn": 0.5, "prompt_behind_active_owner": 1.5,
                                      "slow_admission": 100.0,
                                      "admission_just_before_deadline": request_s + 29.9,
                                      "admission_just_after_deadline": request_s + 30.05}.get(fault, 0.1)
                    merged = [int(sent["/model"]), int(mid)] if fault == "merged_sources" else None
                    turn(mid, admitted, admitted + 1.0, sources=merged)
                    if fault == "extra_reply":
                        post("GPT-5.6 Codex임.")
                    post(("GPT-5.6 Codex임.\n" if fault == "reply_merged" else "") + "[E2E:E37:AFTER-MODEL]")
                else:
                    post("[E2E:E37:WARM]")
                return {"message_id": mid}

            def fetch_messages(self, channel_id, *, limit=50, after_id=None):  # noqa: ARG002
                now = request()
                seen = [m for m in messages if int(m["id"]) > int(after_id or 0)]
                if "notice_seen" not in sent and any(E37CodexModelLocalControl.NOTICE == m["content"] for m in seen):
                    sent["notice_seen"] = clock[0]
                    if fault == "model_turn_opens_after_notice":
                        turn(sent["/model"], now + 0.3, now + 0.8)
                return seen

        client = Client()

        def fake_wait(**kwargs):
            observed = client.fetch_messages(kwargs["channel_id"], after_id=kwargs["after_id"])
            return next((m for m in observed if kwargs["needle"] in m["content"]), None), observed

        def fake_api(base_url, path, *, timeout=5.0):  # noqa: ARG001
            now = request()
            if path == "/api/health":
                return 200, {"status": "healthy", "ok": True, "fully_recovered": True, "degraded_reasons": []}
            mailbox = _idle_mailbox("42", "codex")
            if fault == "prompt_behind_active_owner" and "prompt" in sent:
                mailbox["active_user_message_id"] = int(sent["/model"])
            # Only the pre-prompt read starts after the 5s quiet period; no inflight read sees this turn.
            quiet_end = sent.get("notice_seen", float("inf")) + 5.0
            if fault == "model_owner_at_boundary_only" and "prompt" not in sent and now >= quiet_end:
                mailbox.update(agent_turn_status="active", active_user_message_id=int(sent["/model"]))
            queued = (fault == "model_left_queued" and "/model" in sent and "prompt" not in sent) or (
                fault == "queue_at_admission" and "prompt" in sent)
            if queued:
                mailbox["queue_depth"] = mailbox["relay_health"]["queue_depth"] = 1
            return 200, _health_detail(mailbox)

        def sleep(seconds):
            clock[0] += seconds

        def inflight(path):  # noqa: ARG001
            return next((row for start, stop, row in rows if start <= clock[0] < stop), None)

        args = Namespace(cell="codex-pipe", channel_id="42", thread_channel_id=None,
                         queue_runtime_root="/tmp/agentdesk-e2e-test-runtime")
        with (
            patch("run_tui_relay.time.sleep", side_effect=sleep),
            patch("run_tui_relay.time.monotonic", side_effect=lambda: clock[0]),
            patch("run_tui_relay._read_api_json", side_effect=fake_api),
            patch("run_tui_relay._read_provider_inflight", side_effect=inflight),
            patch("run_tui_relay.wait_for_discord_text_with_tui_idle_draft_guard", side_effect=fake_wait),
            patch("run_tui_relay.assert_cell_idle", return_value={"status": "idle", "mailboxes_seen": 1}),
        ):
            return driver.run_one_cell(scenario=scenario, cell="codex-pipe", channel_id="42", client=client,
                                       run_id="run-1", dry_run=False, args=args)

    def test_passes_when_model_stays_local_and_prompt_with_empty_sources_is_admitted(self):
        record = self.run_e37()
        self.assertEqual(record["local_control"]["queue_depth_at_admission"], 0)
        self.assertTrue(all(row["passed"] for row in record["assertions"]))
        result = {"assertions": []}
        driver._merge_record_into_result(result, record)  # the CLI report keeps the step evidence
        self.assertEqual(result["local_control"]["prompt_message_id"], record["local_control"]["prompt_message_id"])
        self.assertIn("max_read_gap_s", result["local_control"])

    def test_admission_bound_uses_the_observation_time_near_the_deadline(self):
        # 0.07s requests make reads land at 29.92s and 30.09s, with the loop's own deadline check at 29.99s.
        record = self.run_e37("admission_just_before_deadline", request_s=0.07)
        self.assertLessEqual(record["local_control"]["admission_latency_s"], 30)
        with self.assertRaisesRegex(assertions.AssertionError, "not admitted within"):
            self.run_e37("admission_just_after_deadline", request_s=0.07)

    def test_fails_on_each_wrong_model_turn_queue_or_reply_that_a_read_can_see(self):
        for fault, reason in (
            ("model_turn_open_at_first_read", "provider turn active"),
            ("model_turn_opens_after_notice", "provider turn active"),
            ("model_left_queued", "still queued"),
            ("model_owner_at_boundary_only", "left the mailbox busy"),
            ("prompt_behind_model_turn", "not admitted first"),
            ("prompt_behind_active_owner", "queued behind message"),
            ("queue_at_admission", "queue not empty when admission was observed"),
            ("merged_sources", "merged sources"),
            ("slow_admission", "not admitted within"),
            ("extra_reply", "unexpected relay body"),
            ("reply_merged", "unexpected relay body"),
        ):
            with self.subTest(fault=fault), self.assertRaisesRegex(assertions.AssertionError, reason):
                self.run_e37(fault)



class TurnActiveProbe(unittest.TestCase):
    """E-63 proceeds only while the target is still busy on the listed send."""

    def test_busy_on_listed_send_passes_idle_or_other_turn_fails(self):
        hold = "1510404747188768880"
        probe = lambda box, ids: driver._assert_target_turn_active(  # noqa: E731
            {"mailboxes": [box]}, channel_id="99", cell="claude-tui", allowed_ids=ids)
        self.assertEqual(probe(_busy_mailbox(), {hold})["active_user_message_id"], hold)
        for label, box, ids, reason in (
                ("turn already ended", _idle_mailbox("99", "claude"), {hold}, "is idle"),
                ("another message's turn", _busy_mailbox(), {"1510404747188768881"}, "is not one of")):
            with self.subTest(label=label):
                with self.assertRaisesRegex(assertions.AssertionError, reason):
                    probe(box, ids)

if __name__ == "__main__":
    unittest.main()
