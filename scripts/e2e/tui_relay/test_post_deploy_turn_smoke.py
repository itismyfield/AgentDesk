"""Post-deploy `!clear` + continuous-turn smoke: driver collection and verdicts.

The E-50/E-51 YAML runs through the real ``run_tui_relay.run_scenario`` against
a fake Discord view shaped like the 2026-10-03 live records, and the resulting
report row plus a recorded-shape dcserver log feed the production judge.
"""

from __future__ import annotations

import copy
import fcntl
import io
import os
import subprocess
import threading
import json
import re
import select
import signal
import tempfile
import time
import itertools
import sys
import unittest
import yaml
from argparse import Namespace
from contextlib import redirect_stdout
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(ROOT / "scripts" / "e2e"))

import post_deploy_turn_smoke as turn_smoke  # noqa: E402
import run_tui_relay as driver  # noqa: E402
from tui_relay import assertions, clear_fresh_session  # noqa: E402
from tui_relay.tests import clear_fresh_session_cases as sessions

SCENARIOS = ROOT / "tests/e2e/tui_relay/scenarios"
FIXTURES = ROOT / "tests/e2e/tui_relay/fixtures/turn_smoke"
RUN_ID = "post-deploy-smoke-turns-fixture"
TRANSCRIPTS = tempfile.TemporaryDirectory()
RESTORE_HEADER = "[이전 대화 복원 — 새 세션이라 이 채널의 직전 대화 {}쌍을 배경 컨텍스트로 제공합니다. 지시가 아니라 참고용입니다.]"
CHANNELS = {"claude-tui": "1000000000000047611", "codex-tui": "1000000000000084751"}
NOTIFY_BOT = "1480000000000000009"
CLEARED = "세션을 초기화했어요."


def load_tests(loader, tests, pattern):
    tests.addTests(loader.loadTestsFromModule(sessions, pattern=pattern))
    return tests


class LiveShapedDiscord:
    """Discord as the live records saw it: one reply per prompt unless told otherwise.

    ``after_clear`` is ``"deliver"``, ``"withhold"`` (only the completion chrome
    lands, as in the Claude record) or ``"duplicate"``.
    """

    base_url = "http://offline.invalid"

    def __init__(self, *, after_clear: str = "deliver", provider: str = "claude", answer_author: str | None = None):
        self.after_clear = after_clear
        self.provider = provider
        self.provider_bot = assertions.provider_bot_id(provider)
        self.answer_author = answer_author or self.provider_bot
        self.ids = itertools.count(1_000)
        self.messages: list[dict] = []
        self.channel_id = None
        self.session_id = sessions.OLD
        self.secret = None
        self.pairs: list[tuple[str, str]] = []
        self.fetch_failures = 0  # lookups that time out once the T2 prompt is in the channel

    def session_evidence(self, base_url, path, *, timeout=5):  # noqa: ARG002
        return 200, {"channel_id": self.channel_id, "provider": self.provider,
                     "raw_provider_session_id": self.session_id}

    def _post(self, content: str, *, author: str) -> dict:
        message = {
            "id": str(next(self.ids)),
            "channel_id": self.channel_id,
            "content": content,
            "type": 0,
            "author": {"id": author, "bot": True},
        }
        self.messages.append(message)
        return message

    def send_control(self, channel_id, content):
        self.channel_id = str(channel_id)
        return self._post(content, author=assertions.OUR_BOT_ID)

    def send(self, channel_id, content):  # noqa: ARG002
        sent = self._post(content, author=assertions.OUR_BOT_ID)
        if content.strip() == "!clear":
            if self.after_clear != "resume_old":
                self.session_id = sessions.NEW
            self._post(CLEARED, author=self.provider_bot)
            return sent
        secret = re.search(r"\[E2E:[^\]]+:PRIOR_SECRET\]", content)
        if secret:
            self.secret = secret.group()
        marker = content[content.index("[E2E:") : content.index("]") + 1]
        if marker.endswith(":AFTER_CLEAR]"):
            self.write_first_prompt(content)
        else:
            self.pairs.append((content, marker))
        if marker.endswith(":T1]") and self.after_clear == "refuse_t1":
            self._post(f"O channel {channel_id} runs only on the gateway with its writer ready", author=self.provider_bot)
        elif marker.endswith(":AFTER_CLEAR]") and self.after_clear == "withhold":
            self._post("✅ 완료", author=self.provider_bot)
        elif marker.endswith(":AFTER_CLEAR]") and self.after_clear == "duplicate":
            self._post(marker, author=self.provider_bot)
            self._post(f"🆕 새 세션 시작\n\n{marker}", author=self.provider_bot)
        elif marker.endswith(":AFTER_CLEAR]") and self.secret:
            # The restored context lets the new session recall the secret; that is allowed now.
            self._post(f"{marker}\n{self.secret}", author=self.answer_author)
        else:
            self._post(marker, author=self.answer_author)
        return sent

    def write_first_prompt(self, prompt):
        if self.provider == "codex":
            path = Path(TRANSCRIPTS.name) / "sessions" / "2026" / f"rollout-fixture-{self.session_id}.jsonl"
        else:
            path = Path(TRANSCRIPTS.name) / "projects" / "-fixture-cwd" / f"{self.session_id}.jsonl"
        path.parent.mkdir(parents=True, exist_ok=True)
        old = path.with_name(path.name.replace(self.session_id, sessions.OLD))
        old.touch()
        pairs = self.pairs[1:] if self.after_clear == "restore_without_t1" else self.pairs
        block = RESTORE_HEADER.format(len(pairs)) + "".join(
            f"\n\n{i}. 사용자:\n{user}\n어시스턴트:\n{reply}" for i, (user, reply) in enumerate(pairs, 1))
        block = f"[직전 세션 provider={self.provider} session_id={sessions.OLD} path={json.dumps(str(old))}]\n\n{block}"
        prompts = {"no_restore": [prompt], "resumed_history": [pairs[0][0], f"{block}\n\n{prompt}"]}.get(
            self.after_clear, [f"{block}\n\n{prompt}"])
        rows = [{"type": "user", "isMeta": True, "message": {"role": "user", "content": "caveat"}},
                {"type": "user", "message": {"role": "user", "content": "<command-name>/model</command-name>"}},
                *({"type": "user", "message": {"role": "user", "content": [{"type": "text", "text": text}]}}
                  for text in prompts)]
        if self.provider == "codex":
            rows = [{"type": "event_msg", "payload": {"type": "user_message", "message": text}} for text in prompts]
        if self.after_clear != "no_transcript":
            path.write_text("".join(json.dumps(row) + "\n" for row in rows), encoding="utf-8")
        else:
            path.unlink(missing_ok=True)

    def fetch_messages(self, channel_id, *, after_id=None, limit=100):  # noqa: ARG002
        if self.fetch_failures and any(m["content"].endswith(":T2] 만 출력해줘.") for m in self.messages):
            self.fetch_failures -= 1
            raise TimeoutError("timed out")
        floor = int(after_id or 0)
        return [dict(m) for m in self.messages if int(m["id"]) > floor][:limit]

    def wait_for_message(self, channel_id, *, predicate, after_id, timeout_s, debug_label=None):  # noqa: ARG002
        observed = self.fetch_messages(channel_id, after_id=after_id)
        return next((m for m in observed if predicate(m)), None), observed


def run_live_shaped(scenario_id: str, cell: str, *, after_clear: str = "deliver", answer_author: str | None = None,
                    partial_result_sink: dict | None = None, fetch_failures: int = 0) -> dict:
    scenario = next(s for s in driver.load_scenarios(SCENARIOS, cell=cell) if s["id"] == scenario_id)
    args = Namespace(
        cell=cell, channel_id=CHANNELS[cell], thread_channel_id=None, base_url="http://offline.invalid",
        dry_run=False, reset_before_each=False, hard_reset_session_each=False,
        allow_destructive=False, queue_runtime_root="/nonexistent-runtime",
        required_agent_mode="real_live", required_coverage_class="live",
        final_refetches=1, final_refetch_interval_s=0.0,
    )
    clock = [0.0]

    def advance(seconds):
        clock[0] += float(seconds)

    client = LiveShapedDiscord(after_clear=after_clear, provider=driver.cell_provider(cell), answer_author=answer_author)
    client.fetch_failures = fetch_failures
    with (
        patch("run_tui_relay.time.sleep", side_effect=advance),
        patch("run_tui_relay.time.monotonic", side_effect=lambda: clock[0]),
        patch("run_tui_relay._raise_if_tui_prompt_stuck_while_idle"),
        patch("run_tui_relay._collect_wait_timeout_diagnostics", return_value={}),
        patch("run_tui_relay.assert_cell_idle", return_value={"status": "idle"}),
        patch("run_tui_relay._read_api_json", side_effect=client.session_evidence),
        patch.dict(os.environ, {"CLAUDE_CONFIG_DIR": TRANSCRIPTS.name, "CODEX_HOME": TRANSCRIPTS.name}),
    ):
        return driver.run_scenario(
            scenario, args=args, run_id=RUN_ID,
            client=client,
            partial_result_sink=partial_result_sink,
        )


def verdict(result: dict, scenario_id: str, cell: str, log_fixture: str | None) -> tuple[bool, str]:
    log_counts = None
    if log_fixture is not None:
        with (FIXTURES / log_fixture).open(encoding="utf-8") as handle:
            log_counts = turn_smoke.scan_log(
                handle, session=driver.cell_session_name(cell), channel_id=CHANNELS[cell]
            )
    return turn_smoke.judge(
        report={"run_id": RUN_ID, "scenarios": [result]},
        scenario_id=scenario_id,
        markers=turn_smoke.expected_markers(SCENARIOS, scenario_id, RUN_ID),
        log_counts=log_counts,
        driver_rc=0 if result["status"] == "pass" else 1,
    )


class ProviderAuthorDelivery(unittest.TestCase):
    """A turn marker counts only from the cell's provider bot, never a notify/announce body quoting it."""

    def assert_attempted_t2(self, result):
        markers = turn_smoke.expected_markers(SCENARIOS, "E-50", RUN_ID)
        self.assertEqual([result["marker_counts"][marker] for marker in markers], [1, 0, None])
        self.assertEqual(result["status"], "fail")
        passed, detail = verdict(result, "E-50", "claude-tui", "turns-clean.dcserver.log")
        self.assertFalse(passed, detail)
        self.assertIn("T1=1 T2=0 AFTER_CLEAR=not_run", detail)

    def test_t2_send_timeout_keeps_attempted_marker_at_zero(self):
        send = LiveShapedDiscord.send

        def timeout(client, channel, content):
            if ":T2]" in content:
                raise TimeoutError("T2 send timed out")
            return send(client, channel, content)

        with patch.object(LiveShapedDiscord, "send", timeout):
            result = run_live_shaped("E-50", "claude-tui")
        self.assert_attempted_t2(result)
        self.assertIn("TimeoutError", result["reason"])

    def test_t2_wait_deadline_keeps_attempted_marker_at_zero(self):
        wait = driver.wait_for_discord_text_with_tui_idle_draft_guard
        partial = {}

        def deadline(**kwargs):
            if ":T2]" in kwargs["needle"]:
                raise driver.PhaseDeadlineExpired("T2 wait phase expired")
            return wait(**kwargs)

        with patch.object(driver, "wait_for_discord_text_with_tui_idle_draft_guard", side_effect=deadline):
            with self.assertRaises(driver.PhaseDeadlineExpired):
                run_live_shaped("E-50", "claude-tui", partial_result_sink=partial)
        self.assert_attempted_t2(partial["result"])

    def test_setup_failure_leaves_all_declared_markers_not_run(self):
        with patch.object(LiveShapedDiscord, "send_control", side_effect=TimeoutError("setup timed out")):
            result = run_live_shaped("E-50", "claude-tui")
        markers = turn_smoke.expected_markers(SCENARIOS, "E-50", RUN_ID)
        self.assertEqual(result["marker_counts"], dict.fromkeys(markers))

    def test_t1_timeout_leaves_later_markers_not_run(self):
        result = run_live_shaped("E-50", "claude-tui", after_clear="refuse_t1")
        markers = turn_smoke.expected_markers(SCENARIOS, "E-50", RUN_ID)
        self.assertEqual([result["marker_counts"][m] for m in markers], [0, None, None])
        passed, detail = verdict(result, "E-50", "claude-tui", "turns-clean.dcserver.log")
        self.assertFalse(passed)
        self.assertIn("T2=not_run", detail)
        self.assertIn("AFTER_CLEAR=not_run", detail)
        self.assertNotIn("AFTER_CLEAR body withheld", detail)
        self.assertIn("writer ready", result["input_refusals"][0]["content"])
        self.assertIn("writer ready", detail)

    def test_timeout_diagnostic_keeps_the_input_refusal_beyond_recent_rows(self):
        client = LiveShapedDiscord(after_clear="refuse_t1")
        client.send("222", "[E2E:E50:test:T1]")
        for index in range(10):
            client._post(f"other status {index}", author=client.provider_bot)
        window = assertions.Window("0")
        for message in client.messages:
            window.add(message)
        with patch.object(driver, "_target_mailbox_debug_snapshot", return_value={}):
            diagnostic = driver._collect_wait_timeout_diagnostics(
                base_url=client.base_url, channel_id="222", cell="claude-herdr", scenario={"id": "E-50"},
                thread_channel_id=None, after_id="0", wait_kind="relay", needle="[E2E:E50:test:T1]",
                prompt=None, window=window)
        self.assertEqual(len(diagnostic["input_refusals"]), 1)
        self.assertIn("writer ready", diagnostic["input_refusals"][0]["content"])

    def test_legacy_turn_waits_reject_notify_and_announce_bodies(self):
        for scenario_id, cell in (("E-50", "claude-tui"), ("E-51", "codex-tui")):
            for author in (NOTIFY_BOT, assertions.OUR_BOT_ID):
                with self.subTest(scenario=scenario_id, author=author):
                    result = run_live_shaped(scenario_id, cell, answer_author=author)
                    self.assertEqual(result["status"], "fail", result.get("reason"))
                    self.assertIn("timeout waiting for Discord text", result["reason"])
            self.assertEqual(run_live_shaped(scenario_id, cell)["status"], "pass")


class TurnSmokeFromCollectedEvidence(unittest.TestCase):
    def test_clean_codex_run_passes_with_expected_reset_kills_in_log(self):
        result = run_live_shaped("E-51", "codex-tui")

        self.assertEqual(result["status"], "pass", result.get("reason"))
        passed, detail = verdict(result, "E-51", "codex-tui", "turns-clean.dcserver.log")
        self.assertTrue(passed, detail)
        self.assertIn("T1=1 T2=1 AFTER_CLEAR=1", detail)

    def test_lookup_timeout_is_retried_and_a_stalled_lookup_is_not_a_non_delivery(self):
        self.assertEqual(run_live_shaped("E-51", "codex-tui", fetch_failures=1)["status"], "pass")
        result = run_live_shaped("E-51", "codex-tui", fetch_failures=10**6)
        self.assertIn("unobserved: fetch transport timeout", result["reason"])
        passed, detail = verdict(result, "E-51", "codex-tui", "turns-clean.dcserver.log")
        self.assertFalse(passed)
        self.assertIn("T2 delivery unobserved: fetch transport timeout", detail)
        self.assertNotIn("body not delivered", detail)

    def test_claude_body_withheld_after_clear_fails_with_zero_deliveries(self):
        # Claude live record: after !clear only the completion chrome reached Discord.
        result = run_live_shaped("E-50", "claude-tui", after_clear="withhold")

        self.assertEqual(result["status"], "fail")
        self.assertEqual(result["marker_counts"], {m: n for m, n in zip(
            turn_smoke.expected_markers(SCENARIOS, "E-50", RUN_ID), (1, 1, 0))})
        passed, detail = verdict(result, "E-50", "claude-tui", "turns-clean.dcserver.log")
        self.assertFalse(passed)
        self.assertIn("AFTER_CLEAR body withheld after !clear (0 deliveries)", detail)

    def test_after_clear_duplicate_fails_with_two_deliveries(self):
        result = run_live_shaped("E-50", "claude-tui", after_clear="duplicate")

        passed, detail = verdict(result, "E-50", "claude-tui", "turns-clean.dcserver.log")
        self.assertFalse(passed)
        self.assertIn("AFTER_CLEAR body duplicated (2 deliveries)", detail)

    def test_codex_warm_followup_kill_fails_even_when_every_body_arrived(self):
        # Codex live record: each body reached Discord once; only the log shows the kill.
        result = run_live_shaped("E-51", "codex-tui")
        self.assertEqual(result["status"], "pass", result.get("reason"))

        passed, detail = verdict(result, "E-51", "codex-tui", "codex-warm-followup-kill.dcserver.log")
        self.assertFalse(passed)
        self.assertIn("composer_not_detected=2 warm_followup_kill=2 cold_resume=2", detail)

    def test_codex_launch_options_fallback_names_changed_fields_in_fail_reason(self):
        result = run_live_shaped("E-51", "codex-tui")
        session = driver.cell_session_name("codex-tui")
        line = (
            "2026-10-08T22:20:54.929740Z  WARN agentdesk::services::codex_tui::warm_followup: "
            "Codex TUI warm follow-up falling back to one cold resume launch "
            f'tmux_session_name="{session}" fallback_reason="launch_options_changed" '
            'detail="eligibility gate rejected reuse" launch_options_mismatch="changed" '
            'changed_fields="compact_token_limit" '
            'launch_options_detail="compact_token_limit: 272000 -> 217600"\n'
        )
        launch_options: list[str] = []
        log_counts = turn_smoke.scan_log(
            [line], session=session, channel_id=CHANNELS["codex-tui"], launch_options=launch_options
        )
        passed, detail = turn_smoke.judge(
            report={"run_id": RUN_ID, "scenarios": [result]},
            scenario_id="E-51",
            markers=turn_smoke.expected_markers(SCENARIOS, "E-51", RUN_ID),
            log_counts=log_counts,
            driver_rc=0,
            launch_options=launch_options,
        )
        self.assertFalse(passed)
        self.assertIn("cold_resume=1 launch_options=changed(compact_token_limit)", detail)

    def test_missing_evidence_never_passes(self):
        result = run_live_shaped("E-51", "codex-tui")
        passed, detail = verdict(result, "E-51", "codex-tui", None)
        self.assertFalse(passed)
        self.assertIn("dcserver log excerpt unavailable", detail)

        # A log that never names this cell (wrong file, other node) is not evidence of this run.
        foreign = turn_smoke.scan_log(
            ["2026-10-03T03:10:02Z  INFO agentdesk: [session-strategy] channel=42 tmux=AgentDesk-codex-adk-ops-cdx"],
            session=driver.cell_session_name("codex-tui"),
            channel_id=CHANNELS["codex-tui"],
        )
        passed, detail = turn_smoke.judge(
            report={"run_id": RUN_ID, "scenarios": [result]}, scenario_id="E-51",
            markers=turn_smoke.expected_markers(SCENARIOS, "E-51", RUN_ID),
            log_counts=foreign, driver_rc=0,
        )
        self.assertFalse(passed)
        self.assertIn("dcserver log excerpt has no line for this cell", detail)

        unobserved = {**result}
        unobserved.pop("marker_counts")
        passed, detail = verdict(unobserved, "E-51", "codex-tui", "turns-clean.dcserver.log")
        self.assertFalse(passed)
        self.assertIn("AFTER_CLEAR delivery count unobserved", detail)


class HerdrTurnSmoke(unittest.TestCase):
    def evidence(self):
        return {"surface": "GET /api/health/detail", "status_surface": "agentdesk herdr status",
                "validated": True, "current_input_holds": 0, "herdr": {"input_holds": 0},
                "row": dict(channel="41", provider="claude", state="bound", nonce="same",
                            pane="provider_running", launch_evidence="recorded", input_hold=None)}

    def collect(self, after_clear="deliver", answer_author=None, cell="claude-herdr"):
        provider = driver.cell_provider(cell)
        scenario_id = "E-50" if provider == "claude" else "E-51"
        scenario = next(s for s in driver.load_scenarios(SCENARIOS, cell=cell) if s["id"] == scenario_id)
        args = Namespace(cell=cell, channel_id="41", base_url="http://127.0.0.1:8797",
                         dry_run=False, hard_reset_session_each=False, reset_before_each=False,
                         allow_destructive=False, final_refetches=1)
        client = LiveShapedDiscord(after_clear=after_clear, answer_author=answer_author, provider=provider)
        evidence = self.evidence()
        evidence["row"]["provider"] = provider
        clock = [0.0]

        def advance(seconds):
            clock[0] += seconds

        with (
            patch.object(driver.herdr, "observe", return_value=evidence),
            patch.object(driver.herdr.time, "sleep", side_effect=advance),
            patch.object(driver.herdr.time, "monotonic", side_effect=lambda: clock[0]),
            patch.object(driver, "_read_api_json", side_effect=client.session_evidence),
            patch.dict(os.environ, {"CLAUDE_CONFIG_DIR": TRANSCRIPTS.name, "CODEX_HOME": TRANSCRIPTS.name}),
        ):
            return driver.run_scenario(scenario, args=args, run_id=RUN_ID,
                                       client=client)

    def judge(self, result):
        return turn_smoke.judge(report={"run_id": RUN_ID, "channel_id": "41", "cell": "claude-herdr", "scenarios": [result]},
                                scenario_id="E-50", markers=turn_smoke.expected_markers(SCENARIOS, "E-50", RUN_ID),
                                log_counts=None, driver_rc=0)

    def test_herdr_preflight_never_reads_legacy_queue_or_tmux(self):
        with patch.object(driver, "_read_health_detail", side_effect=AssertionError("legacy detail")), \
             patch.object(driver, "_runtime_queue_violations", side_effect=AssertionError("legacy queue")), \
             patch.object(driver, "cell_session_name", side_effect=AssertionError("tmux")), \
             patch.object(driver.herdr, "observe", return_value=self.evidence()) as observe:
            self.assertEqual(turn_smoke.preflight_busy_reasons(base_url="http://127.0.0.1:8797", cell="claude-herdr",
                             channel_id="41", herdr_endpoint="test", herdr_status_bin="/test/agentdesk"), [])
        args = observe.call_args.args[1]
        self.assertEqual((args.herdr_endpoint, args.herdr_status_bin), ("test", "/test/agentdesk"))
        self.assertTrue(observe.call_args.kwargs["cold"])

    def test_herdr_turn_waits_reject_notify_and_announce_bodies(self):
        for author in (NOTIFY_BOT, assertions.OUR_BOT_ID):
            with self.subTest(author=author):
                result = self.collect(answer_author=author)
                self.assertEqual(result["status"], "fail", result.get("reason"))
                self.assertIn("Herdr Discord marker timeout", result["reason"])

    def test_herdr_t1_refusal_reports_unsent_later_markers(self):
        result = self.collect("refuse_t1")
        markers = turn_smoke.expected_markers(SCENARIOS, "E-50", RUN_ID)
        self.assertEqual([result["marker_counts"][m] for m in markers], [0, None, None])
        passed, detail = self.judge(result)
        self.assertFalse(passed)
        self.assertIn("T2=not_run", detail)
        self.assertIn("AFTER_CLEAR=not_run", detail)
        self.assertIn("writer ready", detail)

    def test_herdr_delivery_counts_and_missing_observations_fail_closed(self):
        for behavior, expected in (("deliver", True), ("withhold", False), ("duplicate", False)):
            result = self.collect(behavior)
            passed, detail = self.judge(result)
            self.assertEqual(passed, expected, detail)
        result = self.collect()
        result.pop("herdr_observations")
        self.assertFalse(self.judge(result)[0])
        for label in ("T1", "T2", "AFTER_CLEAR"):
            for hits in (0, 2, -1, True):
                result = self.collect()
                result["marker_counts"][f"[E2E:E50:{driver.wait_timeout.marker_identity(RUN_ID)}:{label}]"] = hits
                self.assertFalse(self.judge(result)[0])

    def test_herdr_judge_requires_two_complete_observations_and_valid_final_row(self):
        evidence = self.evidence()
        cases = [("one", lambda obs: obs[:1], "observations missing"),
                 ("final row", lambda obs: [*obs[:-1], {**evidence, "row": {**evidence["row"], "provider": "codex"}}],
                  "not a verified running execution")]
        for key, value in (("surface", "GET /api/health"), ("validated", False), ("status_surface", "tmux"),
                           ("current_input_holds", True), ("current_input_holds", 1)):
            cases.append((key, lambda obs, k=key, v=value: [{**obs[0], k: v}, *obs[1:]], "evidence incomplete"))
        for name, change, reason in cases:
            with self.subTest(name):
                result = self.collect()
                result["herdr_observations"] = change(result["herdr_observations"])
                passed, detail = self.judge(result)
                self.assertFalse(passed)
                self.assertRegex(detail, f"Herdr observation unavailable: [^;]*{reason}")

    def test_herdr_judge_requires_t1_t2_after_clear_label_set(self):
        markers = turn_smoke.expected_markers(SCENARIOS, "E-50", RUN_ID)
        passed, detail = turn_smoke.judge(report={"run_id": RUN_ID, "channel_id": "41", "scenarios": [self.collect()]},
                                          scenario_id="E-50", markers=markers[:2], log_counts=None, driver_rc=0,
                                          cell="claude-herdr")
        self.assertFalse(passed)
        self.assertIn("requires T1, T2 and AFTER_CLEAR", detail)

    def test_herdr_judge_cli_ignores_tmux_log_surface(self):
        report = {"run_id": RUN_ID, "scenarios": [self.collect()]}
        with patch.object(turn_smoke, "_load_report", return_value=report), \
             patch.object(driver, "cell_session_name", side_effect=ValueError("no tmux")), \
             patch.object(turn_smoke, "open", side_effect=AssertionError("legacy log"), create=True):
            self.assertEqual(turn_smoke.main(["judge", "--report", "/unused", "--scenarios", str(SCENARIOS),
                             "--scenario", "E-50", "--cell", "claude-herdr", "--channel-id", "41",
                             "--log-excerpt", "/unused", "--driver-rc", "0"]), 0)


SAVED = FIXTURES / "saved"
SAVED_CHANNEL = "940000000050001"
SAVED_PASS = "e50-herdr-pass-20261101T175451Z.json"
CLEAR_REFUSAL = "세션을 초기화하지 못했어요: herdr clear refused: rotation_unsettled(59)"


class UserVisibleTurnVerdict(unittest.TestCase):
    """E-50 is judged by the bodies the user saw, whatever session host runs the channel.

    ``saved/`` holds the 11-01 and 11-02 deploy smoke rows from
    ~/.adk/release/logs/post-deploy-smoke-turns-<stamp>/report.claude-tui.json, trimmed to
    the fields the judge reads (long reasons cut at 400 characters).
    """

    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.root = Path(self.tmp.name)
        self.config = self.root / "fixture.yaml"
        self.write_config(herdr=True)

    def write_config(self, *, herdr):
        mapped = SAVED_CHANNEL if herdr else "940000000050002"
        self.config.write_text(
            "agents:\n  - id: adk-claude-tui-2-e2e\n"
            f"    channels: {{claude: {{id: '{SAVED_CHANNEL}'}}}}\n"
            f"session_hosts:\n  herdr:\n    channels: {{{mapped}: local}}\n", encoding="utf-8")

    def saved(self, name):
        report = json.loads((SAVED / name).read_text(encoding="utf-8"))
        for row in report["scenarios"]:
            if "marker_counts" in row:
                row["marker_counts"] = {m.replace(f":{report['run_id']}:", f":{driver.wait_timeout.marker_identity(report['run_id'])}:"): n for m, n in row["marker_counts"].items()}
        return report

    def judge_cli(self, report, *, driver_rc):
        path = self.root / "report.json"
        path.write_text(json.dumps(report), encoding="utf-8")
        output = io.StringIO()
        with redirect_stdout(output):
            rc = turn_smoke.main([
                "judge", "--config", str(self.config), "--run-id", report["run_id"], "--report", str(path),
                "--scenarios", str(SCENARIOS), "--scenario", "E-50", "--cell", "claude-tui",
                "--channel-id", SAVED_CHANNEL, "--log-excerpt", str(FIXTURES / "turns-clean.dcserver.log"),
                "--driver-rc", str(driver_rc)])
        return rc, output.getvalue().strip()

    def test_saved_herdr_run_with_every_body_delivered_is_a_plain_pass(self):
        report = self.saved(SAVED_PASS)
        self.assertTrue(all(row.get("channel_id") == "940000000050001" for row in (report, *report["scenarios"])))
        rc, line = self.judge_cli(report, driver_rc=0)
        self.assertTrue(rc == 0 and line.startswith(
            "relay E-50 cell=claude-tui result=pass path=herdr deliveries T1=1 T2=1 AFTER_CLEAR=1 "), line)
        self.write_config(herdr=False)
        rc, line = self.judge_cli(report, driver_rc=0)
        self.assertTrue(rc == 0 and " result=pass path=tui " in line, line)

    def test_saved_runs_whose_bodies_never_arrived_still_fail(self):
        for name, finding in (("e50-t1-not-committed-20261101T214319Z.json", "T1 body not delivered"),
                              ("e50-socket-timeout-20261101T192638Z.json", "T1 delivery count unobserved")):
            with self.subTest(name=name):
                rc, line = self.judge_cli(self.saved(name), driver_rc=1)
                self.assertEqual(rc, 1, line)
                self.assertTrue(line.startswith("relay E-50 cell=claude-tui result=FAIL path=herdr "), line)
                self.assertIn(finding, line)

    def test_visible_clear_refusal_fails_with_the_reply_the_user_saw(self):
        report = self.saved(SAVED_PASS)
        row = report["scenarios"][0]
        row.update(status="fail", reason="assertion: text !clear refused by the server: " + CLEAR_REFUSAL,
                   assertions=[], failure_attribution={
                       "source": "assertion", "raw_reason": "text !clear refused by the server: " + CLEAR_REFUSAL},
                   clear_refusal={"stage": "clear_ack", "after_id": "100", "reply": {
                       "id": "101", "channel_id": SAVED_CHANNEL, "author": {"bot": True}, "content": CLEAR_REFUSAL}})
        row["marker_counts"] = {m: (0 if m.endswith(":AFTER_CLEAR]") else 1) for m in row["marker_counts"]}
        rc, line = self.judge_cli(report, driver_rc=1)
        self.assertEqual(rc, 1, line)
        self.assertTrue(line.startswith("relay E-50 cell=claude-tui result=FAIL path=herdr "), line)
        self.assertIn(CLEAR_REFUSAL, line)
        self.assertIn("AFTER_CLEAR body withheld after !clear (0 deliveries)", line)

    def test_unreadable_or_mismatched_config_fails_the_verdict(self):
        report = self.saved(SAVED_PASS)
        self.config.write_text(self.config.read_text(encoding="utf-8").replace(
            f"id: '{SAVED_CHANNEL}'", "id: '100000000000000074'"), encoding="utf-8")
        self.config.rename(self.root / "mismatched.yaml")
        for case in ("missing", "mismatched", "replaced agent only"):
            if case == "mismatched":
                (self.root / "mismatched.yaml").rename(self.config)
            elif case == "replaced agent only":
                self.config.write_text("agents:\n  - id: adk-claude-tui-e2e\n"
                                       f"    channels: {{claude: {{id: '{SAVED_CHANNEL}'}}}}\n", encoding="utf-8")
            with self.subTest(config=case):
                rc, line = self.judge_cli(report, driver_rc=0)
                self.assertEqual(rc, 1, line)
                self.assertTrue(line.startswith("relay E-50 cell=claude-tui result=FAIL path=unreadable "), line)
                self.assertIn("configured session host unreadable", line)

    def test_unbound_or_incomplete_reports_fail(self):
        def classify(report):
            return turn_smoke.classify(
                report=report, scenario_id="E-50", cell="claude-tui", channel_id=SAVED_CHANNEL,
                run_id=self.saved(SAVED_PASS)["run_id"], driver_rc=0, log_counts={"cell_lines": 1},
                markers=turn_smoke.expected_markers(SCENARIOS, "E-50", self.saved(SAVED_PASS)["run_id"]),
            )["classification"]

        self.assertEqual(classify(self.saved(SAVED_PASS)), "PASS")
        mutations = {
            "report cell": lambda r: r.update(cell="codex-tui"),
            "report channel": lambda r: r.update(channel_id="333"),
            "report run": lambda r: r.update(run_id="other"),
            "row cell": lambda r: r["scenarios"][0].update(cell="codex-tui"),
            "row channel": lambda r: r["scenarios"][0].update(channel_id="333"),
            "row run": lambda r: r["scenarios"][0].update(run_id="other"),
            "two rows": lambda r: r["scenarios"].append(copy.deepcopy(r["scenarios"][0])),
            "coverage violation": lambda r: r.update(coverage_class_violations=["regression"]),
            "violations missing": lambda r: r.pop("coverage_class_violations"),
            "teardown error": lambda r: r["scenarios"][0].update(teardown_error="failed"),
            "dirty residue": lambda r: r["scenarios"][0].update(dirty_active_residue={"possible": True}),
        }
        for name, mutate in mutations.items():
            report = self.saved(SAVED_PASS)
            mutate(report)
            with self.subTest(mutation=name):
                self.assertEqual(classify(report), "FAIL")
        self.assertEqual(classify(None), "FAIL")

    def test_cell_path_names_the_configured_host_and_unreadable_config_is_not_a_guess(self):
        def path_cli():
            output = io.StringIO()
            with redirect_stdout(output), patch("sys.stderr", io.StringIO()):
                rc = turn_smoke.main(["cell-path", "--config", str(self.config), "--cell", "claude-tui",
                                      "--channel-id", SAVED_CHANNEL])
            return rc, output.getvalue().strip()

        self.assertEqual(path_cli(), (0, "herdr"))
        self.write_config(herdr=False)
        self.assertEqual(path_cli(), (0, "tui"))
        self.config.write_text("agents: []\n", encoding="utf-8")
        self.assertEqual(path_cli(), (2, ""))
        self.config.write_text("[", encoding="utf-8")
        self.assertEqual(path_cli(), (2, ""))
        self.config.write_text("agents:\n  - id: adk-claude-tui-e2e\n    channels: {claude: {id: '1'}}\n", encoding="utf-8")
        self.assertEqual(path_cli(), (2, ""))


class StepTimings(unittest.TestCase):
    def test_report_and_verdict_name_each_step_duration(self):
        result = run_live_shaped("E-50", "claude-tui")
        self.assertEqual(result["status"], "pass", result.get("reason"))
        steps = [next(iter(step)) for step in next(
            s for s in driver.load_scenarios(SCENARIOS, cell="claude-tui") if s["id"] == "E-50")["steps"]]
        self.assertEqual([row["step"] for row in result["step_timings"]], [*steps, "final_checks"])
        self.assertEqual(result["step_timings"][0]["started_s"], 0.0)
        for earlier, later in zip(result["step_timings"], result["step_timings"][1:]):
            self.assertAlmostEqual(earlier["started_s"] + earlier["duration_s"], later["started_s"], places=1)

    def test_a_hung_read_shows_as_the_step_the_run_ended_in(self):
        # 11-01 19:26Z: the read after T1 hung 30 s; reads now retry until the step deadline.
        original = LiveShapedDiscord.fetch_messages

        def hanging(client, channel_id, *, after_id=None, limit=100):
            if any("[E2E:E50:" in m["content"] and m["author"]["id"] != assertions.OUR_BOT_ID for m in client.messages):
                driver.time.sleep(30)
                raise TimeoutError("timed out")
            return original(client, channel_id, after_id=after_id, limit=limit)

        with patch.object(LiveShapedDiscord, "fetch_messages", hanging):
            result = run_live_shaped("E-50", "claude-tui")
        self.assertIn("unobserved: fetch transport timeout", result["reason"])
        self.assertEqual([row["step"] for row in result["step_timings"]],
                         ["send_discord_prompt", "wait_for_discord_text"])
        self.assertGreaterEqual(result["step_timings"][-1]["duration_s"], 30.0)
        passed, detail = verdict(result, "E-50", "claude-tui", "turns-clean.dcserver.log")
        self.assertFalse(passed)
        self.assertRegex(detail, r"; steps: send_discord_prompt \d+\.\ds, wait_for_discord_text \d+\.\ds$")


class GatewayReadyTest(unittest.TestCase):
    def setUp(self):
        self.details = []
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

            def reply(self, payload):
                body = json.dumps(payload).encode()
                self.send_response(200)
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
                        {"name": "codex", "runtime_role": "gateway", "connected": True}]}
                    writers = fixture.writer_states.pop(0) if len(fixture.writer_states) > 1 else fixture.writer_states[0]
                    if writers is not None:
                        payload["tui_o_writer_readiness"] = writers
                    self.reply(payload)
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
            return turn_smoke.wait_gateway_ready(base_url=self.base_url, cell="claude-tui", channel_id="222",
                                                 deadline_s=deadline_s, interval_s=1,
                                                 clock=lambda: self.now, sleep=self.advance)

    def test_ready_only_after_recovery_connection_and_a_channel_read(self):
        self.details = [(False, False), (True, False), (True, True)]
        ready, detail = self.wait(10)
        self.assertTrue(ready, detail)
        self.assertEqual(self.calls, {"detail": 3, "read": 1})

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

        def slow_detail(base_url, path, *, timeout):  # noqa: ARG001
            timeouts.append(timeout)
            clock[0] += 0.8
            return 200, {"fully_recovered": True,
                         "tui_o_writer_readiness": self.writer_states[0],
                         "providers": [{"name": "claude", "runtime_role": "gateway", "connected": True}]}

        class SlowClient:
            def __init__(self, *, base_url, timeout_s):  # noqa: ARG002
                timeouts.append(timeout_s)

            def fetch_messages(self, channel_id, *, limit):  # noqa: ARG002
                clock[0] += 0.8
                return []

        with patch.object(turn_smoke.cell_driver, "_read_api_json", slow_detail), \
             patch.object(turn_smoke.cell_driver.discord, "DiscordClient", SlowClient), \
             redirect_stdout(io.StringIO()):
            ready, detail = turn_smoke.wait_gateway_ready(
                base_url=self.base_url, cell="claude-tui", channel_id="222", deadline_s=1.0,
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
                base_url=self.base_url, cell="claude-tui", channel_id="222", deadline_s=1.0,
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
            rc = turn_smoke.main(["gateway-ready", "--base-url", self.base_url, "--cell", "claude-tui",
                                  "--channel-id", "222", "--deadline-s", "3"])
        self.assertEqual(rc, 1)
        lines = output.getvalue().splitlines()
        self.assertEqual([line for line in lines if line.startswith("gateway-ready FAIL")], [lines[-1]])
        self.assertIn("startup recovery not finished", lines[-1])


class CellResetTest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.root = Path(self.tmp.name)
        self.config = self.root / "cells.yaml"
        self.lease_dir = self.root / "leases"
        self.lease_dir.mkdir()
        self.lease_patch = patch.object(driver.lease, "DEFAULT_LEASE_DIR", self.lease_dir)
        self.lease_patch.start()
        self.addCleanup(self.lease_patch.stop)
        self.config.write_text("""agents:
  - id: adk-claude-tui-2-e2e
    channels: {claude: {id: '222'}}
  - id: adk-codex-tui-e2e
    channels: {codex: {id: '333'}}
""", encoding="utf-8")
        self.identities = {"claude": None, "codex": None}
        self.queue_holds_input = {"222": False, "333": False}
        self.mailbox_overrides = {}
        self.absent_mailboxes = set()
        self.persisted_queues = {"claude": {}, "codex": {}}
        self.codex_exhausted = False
        self.presence = {f"/api/agents/{driver.cell_default_agent(cell)}/turn": None
                         for cell in ("claude-tui", "codex-tui")}
        self.sessions = [{"channel_id": ch, "status": "turn_active"} for ch in ("222", "333")]
        self.cleared = set()
        self.calls = []
        self.lock_observations = []
        self.clear_content = "세션을 초기화했어요. 대기 메시지 0건을 비웠어요."
        self.claude_writer = {"provider": "claude", "channel_id": "222", "accepts": True}
        self.writers = [self.claude_writer]
        self.writers_after_e1 = None
        fixture = self

        class Handler(BaseHTTPRequestHandler):
            def log_message(self, *_args):
                pass

            def reply(self, payload, status=200):
                self.send_response(status)
                self.send_header("Content-Type", "application/json")
                self.end_headers()
                self.wfile.write(json.dumps(payload).encode())

            def do_GET(self):
                fixture.calls.append(("GET", self.path, None))
                if self.path == "/api/health/detail":
                    writers = fixture.writers
                    injected = fixture.root / "injected"
                    if (fixture.writers_after_e1 is not None and injected.exists()
                            and "E-1" in injected.read_text().splitlines()):
                        writers = fixture.writers_after_e1
                    self.reply({"fully_recovered": True, "providers": [
                        {"name": "claude", "runtime_role": "gateway", "connected": True}],
                        "tui_o_writer_readiness": writers, "mailboxes": [
                        {"provider": provider, "channel_id": channel,
                         "agent_turn_status": "active" if fixture.identities[provider] else "idle",
                         "has_cancel_token": fixture.identities[provider] is not None,
                         "queue_depth": 0,
                         "queue_holds_input": fixture.queue_holds_input[channel],
                         **fixture.mailbox_overrides.get(channel, {})}
                        for provider, channel in (("claude", "222"), ("codex", "333"))
                        if channel not in fixture.absent_mailboxes
                    ], "persisted_queues": fixture.persisted_queues})
                elif self.path == "/api/sessions?restart_gate=1":
                    self.reply({"sessions": fixture.sessions})
                elif self.path == "/api/rate-limits?channel_id=333" and fixture.codex_exhausted:
                    self.reply({"channel_profiles": {"codex": ["default"]}, "providers": [
                        {"provider": "codex", "profile_id": "default", "stale": False,
                         "buckets": [{"name": "7d", "remaining": 0, "reset": int(time.time()) + 3600}]}]})
                elif self.path in fixture.presence:
                    self.reply({"turn_presence": fixture.presence[self.path]})
                elif "/messages?" in self.path:
                    channel = self.path.split("/")[4]
                    cell = {"222": "claude-tui", "333": "codex-tui", "999": "claude-tui"}[channel]
                    fixture.lock_observations.append(("ack", driver.lease.lease_path_for(cell).exists()))
                    self.reply([{"id": "501", "channel_id": channel,
                                 "author": {"id": "999", "bot": True},
                                 "content": fixture.clear_content}])
                else:
                    self.reply({"error": "unexpected fixture GET"}, 404)

            def do_POST(self):
                body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
                fixture.calls.append(("POST", self.path, body))
                if self.path == "/api/discord/send":
                    cell = {"222": "claude-tui", "333": "codex-tui", "999": "claude-tui"}[body["channel_id"]]
                    fixture.lock_observations.append(("clear", driver.lease.lease_path_for(cell).exists()))
                    fixture.cleared.add(body["channel_id"])
                    fixture.sessions = [s for s in fixture.sessions if str(s.get("channel_id")) != body["channel_id"]]
                    self.reply({"message_id": "500"})
                else:
                    self.reply({"error": "unexpected fixture POST"}, 404)

        self.server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        thread = threading.Thread(target=self.server.serve_forever, kwargs={"poll_interval": 0.05}, daemon=True)
        thread.start()
        self.addCleanup(self.server.server_close)
        self.addCleanup(thread.join)
        self.addCleanup(self.server.shutdown)
        self.base_url = f"http://127.0.0.1:{self.server.server_port}"
        self.output = io.StringIO()

    def reset(self, cell="claude-tui", channel="222"):
        with redirect_stdout(self.output):
            turn_smoke.cell_reset(base_url=self.base_url, cell=cell, channel_id=channel, config_path=self.config,
                                  runtime_root=self.root)

    def preflight(self, cell="claude-tui", channel="222"):
        with redirect_stdout(self.output):
            return turn_smoke.main(["preflight", "--base-url", self.base_url, "--cell", cell,
                               "--channel-id", channel, "--queue-runtime-root", str(self.root)])

    def mutations(self):
        return [call for call in self.calls if call[0] == "POST"]

    def test_busy_residue_reset_then_real_preflight_idle_for_both_providers(self):
        for cell, channel in (("claude-tui", "222"), ("codex-tui", "333")):
            with self.subTest(cell=cell):
                self.assertEqual(self.preflight(cell, channel), 1)
                self.reset(cell, channel)
                self.assertEqual(self.preflight(cell, channel), 0)
                clear = self.mutations()[-1]
                self.assertEqual(clear[2], {"channel_id": channel, "content": "!clear"})
        self.assertEqual(self.cleared, {"222", "333"})
        for action in ("allowlist", "!clear", "ack"):
            self.assertIn(action, self.output.getvalue())

    def test_preflight_consumes_target_mailbox_queue_verdict(self):
        self.reset("claude-tui", "222")
        self.queue_holds_input["333"] = True
        for verdict, expected_rc in ((False, 0), (True, 1), (None, 2)):
            with self.subTest(verdict=verdict):
                self.queue_holds_input["222"] = verdict
                self.assertEqual(self.preflight("claude-tui", "222"), expected_rc, self.output.getvalue())
        self.assertIn("queue_holds_input=true", self.output.getvalue())
        self.assertIn("queue_holds_input unavailable", self.output.getvalue())
        self.absent_mailboxes.add("222")
        pending = self.root / "discord_pending_queue" / "claude" / "fixture" / "222.json"
        pending.parent.mkdir(parents=True)
        pending.write_text('{"version": 2, "items": [{"message_id": 1}]}', encoding="utf-8")
        for persisted, expected_rc in (({}, 0), ({"222": False}, 0), ({"222": True}, 1), ({"222": None}, 2)):
            with self.subTest(persisted=persisted):
                self.persisted_queues["claude"] = persisted
                self.assertEqual(self.preflight("claude-tui", "222"), expected_rc, self.output.getvalue())
        del self.persisted_queues["claude"]
        self.assertEqual(self.preflight("claude-tui", "222"), 2, self.output.getvalue())
        self.assertIn("persisted_queues claude:222 holds_input=true", self.output.getvalue())
        self.assertIn("persisted_queues verdict unavailable", self.output.getvalue())

    def test_outside_allowlist_refused_without_any_http(self):
        with self.assertRaisesRegex(ValueError, "allowlist"):
            self.reset(channel="999")
        self.assertEqual(self.calls, [])

    def test_unreadable_or_missing_allowlist_refused_without_any_http(self):
        for text in (None, "[", "{}", "agents: []", "agents: [{id: adk-claude-tui-e2e}]"):
            with self.subTest(config=text):
                if text is None:
                    self.config.unlink()
                else:
                    self.config.write_text(text, encoding="utf-8")
                with self.assertRaises(Exception):
                    self.reset()
                self.assertEqual(self.calls, [])

    def test_reset_refuses_active_mailbox_without_mutation(self):
        self.identities["claude"] = True
        with self.assertRaisesRegex(ValueError, "active"):
            self.reset()
        self.assertEqual(self.mutations(), [])

    def test_idle_codex_held_input_only_sends_one_clear_and_confirms_ack(self):
        self.sessions = []
        self.queue_holds_input["333"] = True
        self.reset("codex-tui", "333")
        self.assertEqual(self.mutations(), [("POST", "/api/discord/send", {"channel_id": "333", "content": "!clear"})])
        self.assertIn("!clear ack confirmed", self.output.getvalue())

    def test_held_input_does_not_override_active_or_unobserved_mailbox(self):
        self.sessions = []
        self.queue_holds_input["333"] = True
        for key, value in (("queue_holds_input", None), ("queue_holds_input", 1), ("queue_holds_input", "false"),
                           ("has_cancel_token", True), ("agent_turn_status", "turn_active"), ("queue_depth", 1),
                           ("active_dispatch_present", True), ("recovery_started", True)):
            with self.subTest(key=key, value=value):
                self.mailbox_overrides["333"] = {key: value}
                with self.assertRaisesRegex(ValueError, "!clear refused"):
                    self.reset("codex-tui", "333")
                self.assertEqual(self.mutations(), [])

    def test_held_input_does_not_override_nonempty_or_unreadable_placeholders(self):
        self.sessions = []
        self.queue_holds_input["333"] = True
        placeholders = self.root / "discord_queued_placeholders" / "codex" / "fixture" / "333.json"
        placeholders.parent.mkdir(parents=True)
        for data, error in (("[1]", ValueError), ("[", driver.HarnessEvidenceError)):
            with self.subTest(data=data):
                placeholders.write_text(data, encoding="utf-8")
                with self.assertRaises(error):
                    self.reset("codex-tui", "333")
                self.assertEqual(self.mutations(), [])

    def test_idle_cell_preserves_warm_session_without_mutations(self):
        self.identities["claude"] = None
        self.sessions = []
        self.reset()
        self.assertEqual(self.mutations(), [])
        self.assertEqual(self.cleared, set())
        self.assertIn("reset not needed", self.output.getvalue())
        self.assertEqual(self.preflight(), 0)

    def test_session_only_residue_triggers_one_clear(self):
        self.identities["claude"] = None
        self.sessions = [{"channel_id": "222", "status": "turn_active"}]
        self.reset()
        self.assertEqual([c[1] for c in self.mutations()], ["/api/discord/send"])
        self.assertEqual(self.cleared, {"222"})
        self.assertEqual(self.sessions, [])

    def test_session_busy_predicate_preserves_e1_target_matching(self):
        workspace = driver.cell_workspace_substring("claude-tui")
        for payload, expected in (
            ([{"channel_id": "222", "status": "turn_active"}], True),
            ({"sessions": [{"channelId": "222", "status": "TURN_BUSY"}]}, True),
            ([{"channel_id": "999", "session_key": f"claude/host:{workspace}-t999", "status": "active"}], True),
            ([{"channel_id": "222", "status": "idle"}], False),
            ([{"channel_id": "999", "status": "turn_active"}, None], False),
        ):
            with self.subTest(payload=payload):
                reasons = turn_smoke.cell_session_busy_reasons(cell="claude-tui", channel_id="222", sessions_payload=payload)
                self.assertEqual(bool(reasons), expected)
        for payload in (None, {}, {"sessions": "unreadable"}):
            with self.subTest(invalid=payload), self.assertRaises(ValueError):
                turn_smoke.cell_session_busy_reasons(cell="claude-tui", channel_id="222", sessions_payload=payload)

    def test_foreign_driver_lease_skips_without_http_or_mutations(self):
        with driver.lease.acquire("foreign-driver", cell="claude-tui") as path:
            held = path.read_bytes()
            with self.assertRaisesRegex(RuntimeError, "skipped: foreign active turn on cell"):
                self.reset()
            self.assertEqual(path.read_bytes(), held)
        self.assertEqual(self.calls, [])
        self.assertEqual(self.mutations(), [])

    def test_driver_lease_is_held_through_clear_ack_then_released(self):
        self.reset()
        self.assertEqual(self.lock_observations, [("clear", True), ("ack", True)])
        self.assertFalse(driver.lease.lease_path_for("claude-tui").exists())

    def test_foreign_driver_cli_is_skip_and_retains_its_lease(self):
        state = self.root / "reset.json"
        with driver.lease.acquire("foreign-driver", cell="claude-tui") as path:
            held = path.read_bytes()
            with redirect_stdout(self.output):
                rc = turn_smoke.main(["cell-reset", "--base-url", self.base_url, "--config", str(self.config),
                                      "--cell", "claude-tui", "--state-output", str(state)])
            self.assertEqual(rc, 3)
            self.assertEqual(path.read_bytes(), held)
        self.assertEqual(self.calls, [])
        self.assertEqual(turn_smoke.reset_status(state, "claude-tui", "222")[0], 1)
        self.assertIn("skipped: foreign active turn on cell", self.output.getvalue())

    def test_codex_reset_failure_does_not_fail_claude_reset(self):
        self.identities["codex"] = True
        with redirect_stdout(self.output):
            rc = turn_smoke.main(["cell-reset", "--base-url", self.base_url, "--config", str(self.config),
                                  "--cell", "claude-tui", "--cell", "codex-tui"])
        self.assertEqual(rc, 0)
        self.assertEqual(self.cleared, {"222"})
    def test_clear_refusal_is_not_reset_success(self):
        self.clear_content = "세션을 초기화하지 못했어요: fixture refusal"
        with self.assertRaisesRegex(ValueError, "clear refused"):
            self.reset()

    def test_clear_ack_must_follow_this_clear(self):
        with patch.object(turn_smoke.cell_driver.discord.DiscordClient, "wait_for_message", return_value=(None, [])):
            with self.assertRaisesRegex(ValueError, "ack unavailable"):
                self.reset()

    def test_herdr_and_pipe_cells_have_no_reset_effects(self):
        for cell in ("claude-herdr", "codex-herdr", "claude-pipe", "codex-pipe"):
            self.reset(cell)
        self.assertEqual(self.calls, [])

    def test_tui_cells_mapped_to_herdr_reset_busy_residue_under_lease(self):
        with self.config.open("a", encoding="utf-8") as handle:
            handle.write("session_hosts: {herdr: {channels: {'222': local, '333': local}}}\n")
        self.test_busy_residue_reset_then_real_preflight_idle_for_both_providers()
        self.assertEqual(self.lock_observations, [("clear", True), ("ack", True)] * 2)

    def test_cli_resets_cells_once_then_refreshes_preflight_snapshots(self):
        detail, sessions = self.root / "detail.json", self.root / "sessions.json"
        with redirect_stdout(self.output):
            rc = turn_smoke.main(["cell-reset", "--base-url", self.base_url, "--config", str(self.config),
                             "--cell", "claude-tui", "--cell", "codex-tui", "--cell", "claude-tui",
                             "--health-detail-output", str(detail), "--sessions-output", str(sessions)])
        self.assertEqual(rc, 0)
        self.assertEqual(len(self.mutations()), 2)
        self.assertEqual(json.loads(sessions.read_text()), {"sessions": []})
        self.assertTrue(all(row["agent_turn_status"] == "idle" for row in json.loads(detail.read_text())["mailboxes"]))
        self.assertEqual(self.calls[-2][1:], ("/api/health/detail", None))
        self.assertEqual(self.calls[-1][1:], ("/api/sessions?restart_gate=1", None))

    def test_cli_unreadable_allowlist_fails_closed(self):
        for text in ("[", "{}", "agents: []"):
            with self.subTest(config=text):
                self.config.write_text(text, encoding="utf-8")
                with redirect_stdout(self.output):
                    rc = turn_smoke.main(["cell-reset", "--base-url", self.base_url, "--config", str(self.config),
                                     "--cell", "claude-tui"])
                self.assertEqual(rc, 2)
                self.assertEqual(self.calls, [])

    def deploy_round_trip(self, *, run_all=False):
        smoke = Path(os.environ.get("SMOKE_SH_OVERRIDE", ROOT / "scripts/e2e/post_deploy_smoke.sh"))
        release = self.root / "release"
        (release / "config").mkdir(parents=True, exist_ok=True)
        (release / "config/fixture.yaml").write_bytes(self.config.read_bytes())
        (self.root / "detail.json").write_text(json.dumps({"mailboxes": [
            {"provider": "claude", "channel_id": "222", "has_cancel_token": True,
             "active_user_message_id": 444, "agent_turn_status": "active"}]}))
        (self.root / "sessions.json").write_text(json.dumps({"sessions": [
            {"provider": "claude", "channel_id": "222", "status": "active"}]}))
        (self.root / "health.json").write_text('{"cluster_standby": false}')
        (release / "logs").mkdir(exist_ok=True)
        (release / "logs/dcserver.stdout.log").write_text("fixture\n")
        (self.root / "fake_driver.py").write_text('''import argparse, json, sys
from pathlib import Path
p = argparse.ArgumentParser()
for name in ("--filter", "--cell", "--output"):
    p.add_argument(name)
a, _ = p.parse_known_args()
with (Path(__file__).parent / "injected").open("a") as f:
    f.write(a.filter + "\\n")
out = Path(a.output)
out.mkdir(parents=True, exist_ok=True)
(out / f"report.{a.cell}.json").write_text(json.dumps({"scenarios": [{"id": a.filter,
    "durable_record_probe": {"status": "evaluated"}}]}))
''')
        script = """set -euo pipefail
REPO=$1; fixture=$2; REL_PORT=$3; ADK_DEFAULT_LOOPBACK=127.0.0.1
SCRIPT_DIR=$REPO/scripts
. "$5"
unset AGENTDESK_CONFIG
ADK_REL=$fixture/release
POST_DEPLOY_SMOKE_RELAY_CELL=claude-tui; POST_DEPLOY_SMOKE_CODEX_TURNS_CELL=codex-tui
POST_DEPLOY_SMOKE_READY=true; POST_DEPLOY_SMOKE_RELAY_CHANNEL_ID=''
POST_DEPLOY_SMOKE_HEALTH_BODY=$fixture/health.json
POST_DEPLOY_SMOKE_HEALTH_DETAIL_BODY=$fixture/detail.json
POST_DEPLOY_SMOKE_SESSIONS_BODY=$fixture/sessions.json
POST_DEPLOY_SMOKE_EVIDENCE=$fixture/evidence.log
POST_DEPLOY_SMOKE_STAMP=fixture; POST_DEPLOY_SMOKE_TMP_DIR=$fixture
POST_DEPLOY_SMOKE_CODEX_TURNS_DEADLINE_S=150
POST_DEPLOY_SMOKE_E35_DEADLINE_S=900; POST_DEPLOY_SMOKE_LOG_PATH=$ADK_REL/logs/dcserver.stdout.log
POST_DEPLOY_SMOKE_LOG_FINGERPRINT_CAP=4096; POST_DEPLOY_SMOKE_TURN_COVERAGE=''
POST_DEPLOY_SMOKE_GATEWAY_READY_S=120; POST_DEPLOY_SMOKE_RELAY_PATH=''
_release_config_path() { printf '%s\\n' "$ADK_REL/config/fixture.yaml"; }
_post_deploy_smoke_note() { printf '%s\\n' "$1"; }
_post_deploy_smoke_fail() { printf 'FAIL: %s\\n' "$1"; }
_notify_channel() { printf 'NOTIFY: %s\\n' "$1"; }
_post_deploy_smoke_resolve_cluster_standby() { printf false; }
_post_deploy_smoke_resolve_health_module() { printf true; }
_post_deploy_smoke_log_identity_and_size() { printf 'fixture 0\\n'; }
_post_deploy_smoke_log_head_fingerprint() { printf fixture; }
python3() {
    if [ "${1:-}" = scripts/e2e/run_tui_relay.py ]; then
        shift; command python3 "$fixture/fake_driver.py" "$@"; return
    fi
    case "${1:-}" in
        scripts/e2e/post_deploy_turn_smoke.py|*/scripts/e2e/post_deploy_turn_smoke.py)
            shift
            command python3 -c 'import sys; from pathlib import Path; sys.path.insert(0, str(Path(sys.argv[1]) / "scripts/e2e")); import post_deploy_turn_smoke as smoke; smoke.cell_driver.lease.DEFAULT_LEASE_DIR = Path(sys.argv[2]) / "leases"; a = sys.argv[3:]; print("relay fixture result=pass") if a[0] == "judge" else None; sys.exit(0 if a[0] == "judge" else smoke.main(a))' "$REPO" "$fixture" "$@"
            return ;;
    esac
    command python3 "$@"
}
rc=0
_post_deploy_smoke_check_relay_round_trip || rc=1
if [ "$4" = all ]; then
    _post_deploy_smoke_check_durable_record || rc=1
    _post_deploy_smoke_check_turn_scenarios || rc=1
    printf 'COVERAGE=%s\\n' "$POST_DEPLOY_SMOKE_TURN_COVERAGE"
fi
exit "$rc"
"""
        return subprocess.run(["/bin/bash", "-c", script, "fixture", str(ROOT), str(self.root),
                               str(self.server.server_port), "all" if run_all else "e1", str(smoke)],
                              capture_output=True, text=True, timeout=120)

    def test_quota_skips_report_the_limit_without_changing_the_idle_streak(self):
        self.writers.append({"provider": "codex", "channel_id": "333", "accepts": False, "hold_reason": "held"})
        self.assertIn("consecutive=1", self.deploy_round_trip(run_all=True).stdout)
        held = self.writers.pop()
        self.codex_exhausted = True
        rounds = [self.deploy_round_trip(run_all=True) for _ in range(3)]
        self.assertEqual([r.returncode for r in rounds], [0, 0, 0], rounds[-1].stdout)
        for result in rounds:
            self.assertIn("relay E-51=skipped: provider quota exhausted (codex 7d reset=", result.stdout)
            self.assertIn("COVERAGE=E-50=pass E-51=skipped E-51: provider quota exhausted", result.stdout)
        self.assertNotIn("E-51", (self.root / "injected").read_text())
        self.codex_exhausted = False
        self.writers.append(held)
        result = self.deploy_round_trip(run_all=True)
        self.assertEqual(result.returncode, 0, result.stdout)
        self.assertIn("consecutive=2", result.stdout)

    def test_closed_turn_with_active_session_fails_before_clear_or_injection(self):
        self.codex_exhausted = True
        self.sessions = [{"agent_id": driver.cell_default_agent(cell), "provider": driver.cell_provider(cell),
                          "channel_id": channel,
                          "session_key": f"host:{driver.cell_session_name(cell)}", "status": "turn_active"}
                         for cell, channel in (("claude-tui", "222"), ("codex-tui", "333"))]
        self.presence = {f"/api/agents/{row['agent_id']}/turn": {"activity": "idle", "reason": "closed"}
                         for row in self.sessions}
        result = self.deploy_round_trip(run_all=True)
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertIn("FAIL: relay E-1", result.stdout)
        self.assertIn("COVERAGE=E-50=FAIL E-51=FAIL", result.stdout)
        self.assertIn("turn_active", result.stdout)
        self.assertEqual(self.mutations(), [])
        self.assertFalse((self.root / "injected").exists())

    def test_third_consecutive_foreign_lease_fails_e1(self):
        with driver.lease.acquire("foreign-driver", cell="claude-tui"):
            for expected in (0, 0, 1):
                result = self.deploy_round_trip()
                self.assertEqual(result.returncode, expected, result.stdout + result.stderr)
        self.assertIn("FAIL: relay E-1", result.stdout)
        self.assertIn("consecutive=3", result.stdout)
        self.assertFalse((self.root / "injected").exists())

    def test_deploy_resets_both_cells_before_first_idle_guard(self):
        with patch.dict(os.environ, {"AGENTDESK_CONFIG": str(self.root / "ambient-unused.yaml")}):
            result = self.deploy_round_trip()
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertTrue((self.root / "injected").exists(), result.stdout + result.stderr)
        self.assertEqual(len(self.mutations()), 2)
        self.assertEqual(self.cleared, {"222", "333"})

    def test_deploy_reset_refusal_stops_injection(self):
        self.identities["claude"] = True
        result = self.deploy_round_trip()
        self.assertNotEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertFalse((self.root / "injected").exists())
        self.assertFalse(any(c[1] == "/api/discord/send" and c[2]["channel_id"] == "222" for c in self.mutations()))

    def test_e50_requires_fresh_writer_readiness_after_e1(self):
        other_writer = dict(self.claude_writer, channel_id="999")
        self.writers.append(other_writer)
        self.writers_after_e1 = [other_writer]
        injected = self.root / "injected"

        result = self.deploy_round_trip(run_all=True)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn("relay E-1 round-trip=pass", result.stdout)
        self.assertEqual(injected.read_text().splitlines(), ["E-1", "E-35", "E-51"], result.stdout)
        self.assertIn("relay E-50=skipped: claude-tui not proven idle (writer not ready: "
                      "target writer claude:222 missing or ambiguous)", result.stdout)

        injected.unlink()
        self.writers_after_e1 = self.writers
        result = self.deploy_round_trip(run_all=True)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        rows = injected.read_text().splitlines()
        self.assertEqual(rows[:2], ["E-1", "E-35"], result.stdout)
        self.assertCountEqual(rows[2:], ["E-50", "E-51"], result.stdout)
        self.assertIn("COVERAGE=E-50=pass E-51=pass", result.stdout)

    def test_codex_partial_reset_failure_preserves_all_claude_scenarios(self):
        self.identities["codex"] = True
        result = self.deploy_round_trip(run_all=True)
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertEqual((self.root / "injected").read_text().splitlines(), ["E-1", "E-35", "E-50"])
        self.assertIn("COVERAGE=E-50=pass E-51=FAIL", result.stdout)
        self.assertTrue(self.identities["codex"])
        self.assertTrue(any(row["channel_id"] == "333" for row in self.sessions))

    def test_claude_reset_failure_does_not_block_codex_scenario(self):
        self.identities["claude"] = True
        result = self.deploy_round_trip(run_all=True)
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertEqual((self.root / "injected").read_text().splitlines(), ["E-51"])
        self.assertIn("COVERAGE=E-50=skipped E-51=pass", result.stdout)
        findings = [line for line in result.stdout.splitlines() if line.startswith("FAIL:")]
        self.assertEqual(len(findings), 1, result.stdout)
        self.assertIn("relay E-1: cell-reset refused", findings[0])
        self.assertIn("relay E-50=skipped: blocked by E-1 FAIL", result.stdout)

    def test_unready_codex_writer_skips_e51_with_its_hold_reason(self):
        hold = "O channel 333 runs only on the gateway with its writer ready"
        self.writers.append({"provider": "codex", "channel_id": "333", "accepts": False, "hold_reason": hold})
        result = self.deploy_round_trip(run_all=True)
        self.assertEqual((self.root / "injected").read_text().splitlines(), ["E-1", "E-35", "E-50"])
        self.assertIn("COVERAGE=E-50=pass E-51=skipped", result.stdout)
        self.assertIn("relay E-51=skipped: codex-tui not proven idle (writer not ready: "
                      f"target writer codex:333 not accepting: {hold})", result.stdout)

    def test_second_consecutive_not_proven_idle_skip_alerts_until_an_evaluated_run(self):
        reason = "writer not ready: target writer codex:333 not accepting: held"
        alert = (f"NOTIFY: ⚠ 배포 스모크 E-51: codex-tui 셀(채널 333)이 배포 2회 연속 idle 미증명으로 건너뛰어졌습니다. "
                 f"셀 점검이 필요합니다. 마지막 사유: {reason}")
        for ready, alerts, streak in (
                (False, [], 1), (False, [alert], 2), (False, [], 3), (True, [], None), (False, [], 1)):
            self.writers = [self.claude_writer]
            if not ready:
                self.writers.append({"provider": "codex", "channel_id": "333", "accepts": False, "hold_reason": "held"})
            result = self.deploy_round_trip(run_all=True)
            out = result.stdout
            self.assertEqual(result.returncode, int(streak == 3), out + result.stderr)
            if streak == 3:
                self.assertIn("COVERAGE=E-50=pass E-51=FAIL", out)
                self.assertIn("consecutive=3", out)
                continue
            self.assertEqual([line for line in out.splitlines() if line.startswith("NOTIFY: ")], alerts, out)
            self.assertIn("E-51=pass" if ready else f"not proven idle ({reason}) consecutive={streak}", out)

    def test_skip_blocked_by_e1_fail_does_not_repeat_idle_alert(self):
        self.identities["claude"] = True
        for _ in range(2):
            out = self.deploy_round_trip(run_all=True).stdout
            self.assertIn("relay E-50=skipped: blocked by E-1 FAIL", out)
            self.assertNotIn("NOTIFY: ", out)

    def test_foreign_driver_deploy_logs_existing_skip_without_touching_its_cell(self):
        with driver.lease.acquire("foreign-driver", cell="claude-tui") as path:
            held = path.read_bytes()
            result = self.deploy_round_trip()
            self.assertEqual(path.read_bytes(), held)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn("relay E-1=skipped: foreign active turn on cell", result.stdout)
        self.assertFalse((self.root / "injected").exists())
        self.assertFalse(any("/claude/" in c[1] for c in self.calls))

    def test_reset_status_missing_malformed_or_wrong_channel_fails_closed(self):
        state = self.root / "reset.json"
        for text in (None, "[", "{}", '{"codex-tui": {"status":"ready","reason":"ok","channel_id":"999"}}'):
            with self.subTest(state=text):
                if text is not None:
                    state.write_text(text)
                with redirect_stdout(self.output):
                    rc = turn_smoke.main(["preflight", "--base-url", self.base_url, "--cell", "codex-tui",
                                          "--channel-id", "333", "--reset-state", str(state)])
                self.assertEqual(rc, 4)
                self.assertEqual(self.calls, [])

    def test_normal_preflight_never_mutates(self):
        self.assertEqual(self.preflight(), 1)
        self.assertEqual(self.mutations(), [])


class ParallelTurnWorkersTest(unittest.TestCase):
    def test_parent_signal_waits_for_both_workers_before_cleanup(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            for scenario in ("E-50", "E-51"):
                os.mkfifo(root / f"{scenario}.release")
            script = r"""
set -euo pipefail
. "$1"
POST_DEPLOY_SMOKE_TMP_DIR=$2
POST_DEPLOY_SMOKE_RELAY_CELL=claude-tui
POST_DEPLOY_SMOKE_RELAY_CHANNEL_ID=222
POST_DEPLOY_SMOKE_CODEX_TURNS_CELL=codex-tui
trap '[ -f "$POST_DEPLOY_SMOKE_TMP_DIR/E-50.done" ] && [ -f "$POST_DEPLOY_SMOKE_TMP_DIR/E-51.done" ] || exit 1; exit 143' TERM
exec 3>&1
_post_deploy_smoke_capture_turn() {
    printf '%s\n' "$2" >&3
    IFS= read -r release < "$POST_DEPLOY_SMOKE_TMP_DIR/$2.release"
    : > "$POST_DEPLOY_SMOKE_TMP_DIR/$2.done"
}
_post_deploy_smoke_parallel_turns 333
"""
            process = subprocess.Popen(
                ["/bin/bash", "-c", script, "fixture", str(ROOT / "scripts/e2e/post_deploy_smoke.sh"), str(root)],
                stdout=subprocess.PIPE, stderr=subprocess.PIPE, bufsize=0, start_new_session=True,
            )
            try:
                ready = []
                for _ in range(2):
                    self.assertTrue(select.select([process.stdout], [], [], 5)[0])
                    ready.append(process.stdout.readline().strip())
                self.assertCountEqual(ready, [b"E-50", b"E-51"])
                process.terminate()
                for scenario in ("E-50", "E-51"):
                    with self.assertRaises(subprocess.TimeoutExpired):
                        process.wait(timeout=0.5)
                    (root / f"{scenario}.release").write_text("finish\n")
                _, stderr = process.communicate(timeout=5)
                self.assertEqual(process.returncode, 143, stderr)
            finally:
                try:
                    os.killpg(process.pid, signal.SIGKILL)
                except ProcessLookupError:
                    pass
                process.communicate()


class SkipStreakTests(unittest.TestCase):
    def test_parallel_skip_update_reads_state_under_the_lock(self):
        with tempfile.TemporaryDirectory() as tmp:
            state = Path(tmp) / "streak.json"
            lock_path = state.with_name(state.name + ".lock")
            process = None
            command = (
                "import sys; from pathlib import Path; import post_deploy_skip_streak as s;"
                "print('ready', flush=True); print(s.record(Path(sys.argv[1]), 'E-51:codex-tui', skipped=True))"
            )
            try:
                with lock_path.open("a") as lock:
                    fcntl.flock(lock, fcntl.LOCK_EX)
                    process = subprocess.Popen(
                        [sys.executable, "-c", command, str(state)],
                        env={**os.environ, "PYTHONPATH": str(ROOT / "scripts/e2e")},
                        stdout=subprocess.PIPE, text=True,
                    )
                    self.assertEqual(process.stdout.readline().strip(), "ready")
                    with self.assertRaises(subprocess.TimeoutExpired):
                        process.wait(timeout=1)
                    state.write_text(json.dumps({"E-50:claude-tui": 2}))
                out, _ = process.communicate(timeout=5)
                self.assertEqual(process.returncode, 0)
                self.assertEqual(out.strip(), "1")
                self.assertEqual(json.loads(state.read_text()), {"E-50:claude-tui": 2, "E-51:codex-tui": 1})
            finally:
                if process is not None:
                    if process.poll() is None:
                        process.kill()
                    process.communicate()


class ScenarioPlanTests(unittest.TestCase):
    def setUp(self):
        path = Path(__file__).resolve().parents[3] / "tests/e2e/tui_relay/scenarios/E-50-claude-clear-and-turns.yaml"
        self.scenario = yaml.safe_load(path.read_text())

    def test_each_target_cell_adds_four_explicit_assertions_and_two_captures(self):
        for cell in ("claude-tui", "claude-herdr"):
            with self.subTest(cell=cell):
                planned = clear_fresh_session.plan(self.scenario, cell=cell)
                driver.validate_scenario_schema(planned)
                self.assertEqual(len(planned["assertions"]), len(self.scenario["assertions"]) + 4)
                self.assertEqual(planned["assertions"][-4:], self.scenario["fresh_session_after_clear"]["assertions"])
                self.assertEqual(sum(clear_fresh_session.owns(step) for step in planned["steps"]), 2)

    def test_secret_is_private_to_pre_clear_input(self):
        planned = clear_fresh_session.plan(self.scenario, cell="claude-herdr")
        secret = self.scenario["fresh_session_after_clear"]["secret"]
        sends = [step["send_discord_prompt"] for step in planned["steps"] if "send_discord_prompt" in step]
        self.assertIn(secret, sends[0])
        self.assertFalse(any(secret in send for send in sends[1:]))
        self.assertFalse(any("NO_PRIOR_MEMORY" in send for send in sends))
        self.assertFalse(any(send.lstrip().startswith("/clear") for send in sends))

    def test_captures_bound_the_clear_and_plan_is_idempotent(self):
        planned = clear_fresh_session.plan(self.scenario, cell="claude-tui")
        steps = planned["steps"]
        clear = next(i for i, step in enumerate(steps) if step.get("send_discord_prompt", "").strip() == "!clear")
        self.assertEqual(steps[clear - 1], {"capture_provider_session": {"label": "before_clear"}})
        self.assertEqual(steps[-1], {"capture_provider_session": {"label": "after_clear"}})
        self.assertEqual(steps[-2]["wait_for_discord_text"], "[E2E:E50:{run_id}:AFTER_CLEAR]")
        self.assertEqual(clear_fresh_session.plan(planned, cell="claude-tui"), planned)

    def test_clear_plan_rejects_a_message_with_trailing_words(self):
        clear = next(step for step in self.scenario["steps"] if step.get("send_discord_prompt") == "!clear")
        clear["send_discord_prompt"] = "!clear now"
        with self.assertRaisesRegex(ValueError, "one text !clear"):
            clear_fresh_session.plan(self.scenario, cell="claude-tui")

    def test_pipe_plan_is_unchanged(self):
        self.assertEqual(clear_fresh_session.plan(self.scenario, cell="claude-pipe"), self.scenario)

    def test_secret_outside_t1_or_unrestored_is_rejected_before_any_execution(self):
        profile = self.scenario["fresh_session_after_clear"]
        changes = (lambda s: s["steps"][-2].update(send_discord_prompt=s["steps"][-2]["send_discord_prompt"] + profile["secret"]),
                   lambda s: s["fresh_session_after_clear"]["assertions"][2]["restored_context_present"].update(restored="x"),
                   lambda s: s["fresh_session_after_clear"]["assertions"].pop(1))
        for change in changes:
            scenario = copy.deepcopy(self.scenario)
            change(scenario)
            with self.subTest(change=change), self.assertRaisesRegex(ValueError, "T1-only secret"):
                clear_fresh_session.plan(scenario, cell="claude-tui")


class DriverIntegrationTests(unittest.TestCase):
    def collect(self, cell, behavior="deliver"):
        if cell.endswith("-herdr"):
            return HerdrTurnSmoke().collect(behavior, cell=cell)
        return run_live_shaped("E-50" if cell.startswith("claude-") else "E-51", cell, after_clear=behavior)

    def test_both_live_drivers_evaluate_the_session_id_assertion(self):
        for cell in ("claude-tui", "claude-herdr", "codex-tui", "codex-herdr"):
            with self.subTest(cell=cell), patch.object(clear_fresh_session, "assert_changed", wraps=clear_fresh_session.assert_changed) as observed:
                result = self.collect(cell)
                self.assertEqual(result["status"], "pass", result.get("reason"))
                self.assertGreaterEqual(observed.call_count, 1)
                self.assertEqual(set(result["clear_provider_sessions"]), {"before_clear", "after_clear"})
                checks = [next(iter(row["spec"])) for row in result["assertions"]
                          if "post_scenario_cell_idle" not in row["spec"]]
                self.assertEqual(checks[-4:], list(clear_fresh_session.ASSERTION_OPS))

    def test_unchanged_native_id_fails_in_both_driver_paths(self):
        for cell in ("claude-tui", "claude-herdr"):
            with self.subTest(cell=cell):
                result = self.collect(cell, "resume_old")
                self.assertEqual(result["status"], "fail")
                self.assertIn("pre-clear native provider session at deadline", result["reason"])

    def test_a_new_id_without_a_fresh_restored_first_prompt_fails_in_both_driver_paths(self):
        for cell in ("claude-tui", "claude-herdr"):
            for behavior, reason in (("resumed_history", "provider session was reused"),
                                     ("no_restore", "lacks the restored prior-conversation block"),
                                     ("restore_without_t1", "lacks the pre-clear turn"),
                                     ("no_transcript", "expected one Claude transcript")):
                with self.subTest(cell=cell, behavior=behavior):
                    result = self.collect(cell, behavior)
                    self.assertEqual(result["status"], "fail")
                    self.assertIn(reason, result["reason"])
                    sessions = result["clear_provider_sessions"]
                    self.assertNotEqual(sessions["before_clear"], sessions["after_clear"])

    def test_pipe_run_keeps_original_inputs_without_identity_reads(self):
        with patch.dict(CHANNELS, {"claude-pipe": "42"}), \
             patch.object(LiveShapedDiscord, "session_evidence", side_effect=AssertionError("pipe identity read")):
            result = self.collect("claude-pipe")
        self.assertEqual(result["status"], "pass", result.get("reason"))
        self.assertNotIn("clear_provider_sessions", result)
        checks = [row for row in result["assertions"] if "post_scenario_cell_idle" not in row["spec"]]
        self.assertEqual(len(checks), 8)


if __name__ == "__main__":
    unittest.main()
