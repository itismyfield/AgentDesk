"""Bounded observation of post-clear native identity, with an offline clock."""

import copy
import json
import os
import tempfile
import unittest
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import Mock, patch

import yaml

from .. import assertions, clear_fresh_session, scenario_schema


OLD = "00000000-0000-4000-8000-000000000001"
NEW = "00000000-0000-4000-8000-000000000002"

RESTORE_FAILURES = (("no_count", "does not report its restored pair count"),
                    ("no_recall", "does not recall the pre-clear turn"))


def first_summary(behavior):
    count = "" if behavior == "no_count" else "\n-# (최근 대화 2개를 읽어들였습니다)"
    return f"-# ⏱️ 3초 (19:05){count}"


def answer(marker, secret, behavior):
    recalls = marker.endswith(":RECALL]") and secret and behavior != "no_recall"
    return f"{marker}\n{secret}" if recalls else marker


class ClearFreshSessionTests(unittest.TestCase):
    def capture(self, record, session, label="before", **changes):
        payload = {"provider": "claude", "channel_id": "42", "raw_provider_session_id": session}
        payload.update(changes)
        return clear_fresh_session.capture(lambda *_: (200, payload), base_url="http://fixture",
                                           channel_id="42", provider="claude", label=label, record=record)

    def test_distinct_observed_ids_prove_fresh(self):
        record = {}
        self.capture(record, OLD)
        self.capture(record, NEW, "after")
        clear_fresh_session.assert_changed({"before": "before", "after": "after"}, record=record)

    def test_resumed_old_id_fails(self):
        record = {}
        self.capture(record, OLD)
        self.capture(record, OLD, "after")
        with self.assertRaisesRegex(assertions.AssertionError, "resumed"):
            clear_fresh_session.assert_changed({"before": "before", "after": "after"}, record=record)

    def test_absent_capture_is_not_fresh(self):
        record = {}
        self.capture(record, OLD)
        with self.assertRaisesRegex(assertions.AssertionError, "before/after"):
            clear_fresh_session.assert_changed({"before": "before", "after": "after"}, record=record)

    def test_empty_null_and_non_uuid_id_fail(self):
        for session in (None, "", "unknown", OLD + " "):
            with self.subTest(session=session), self.assertRaisesRegex(assertions.AssertionError, "observed"):
                self.capture({}, session)

    def test_foreign_channel_and_provider_fail(self):
        for changes in ({"channel_id": "43"}, {"provider": "codex"}):
            with self.subTest(changes=changes), self.assertRaisesRegex(assertions.AssertionError, "mismatched"):
                self.capture({}, OLD, **changes)

    def test_http_failure_is_not_identity(self):
        with self.assertRaisesRegex(assertions.AssertionError, "unavailable"):
            clear_fresh_session.capture(lambda *_: (503, {}), base_url="http://fixture", channel_id="42",
                                       provider="claude", label="before", record={})


class AfterClearCaptureTests(unittest.TestCase):
    def setUp(self):
        self.elapsed = 0.0
        self.record = {"clear_provider_sessions": {
            "before_clear": {"provider": "claude", "session_id": OLD}}}
        self.enterContext(patch.object(clear_fresh_session, "time", SimpleNamespace(
            monotonic=lambda: self.elapsed, sleep=self.advance), create=True))

    def advance(self, seconds):
        self.assertGreater(seconds, 0)
        self.elapsed += seconds

    def evidence(self, session, **changes):
        return 200, {"provider": "claude", "channel_id": "42",
                     "raw_provider_session_id": session, **changes}

    def capture(self, read, label="after_clear"):
        return clear_fresh_session.capture(read, base_url="http://fixture", channel_id="42",
                                           provider="claude", label=label, record=self.record)

    def assert_changed(self):
        clear_fresh_session.assert_changed(
            {"before": "before_clear", "after": "after_clear"}, record=self.record)

    def test_null_then_new_id_passes(self):
        read = Mock(side_effect=[self.evidence(None), self.evidence(NEW)])
        self.assertEqual(self.capture(read)["session_id"], NEW)
        self.assert_changed()
        self.assertEqual(read.call_count, 2)
        self.assertGreater(self.elapsed, 0)
        self.assertEqual(self.record["clear_provider_sessions"]["before_clear"]["session_id"], OLD)

    def test_null_until_deadline_keeps_observed_id_failure(self):
        read = Mock(return_value=self.evidence(None))
        with self.assertRaisesRegex(assertions.AssertionError,
                                    "^clear requires an observed native provider session ID$"):
            self.capture(read)
        self.assertGreater(read.call_count, 1)
        self.assertEqual(self.elapsed, clear_fresh_session.AFTER_CLEAR_CAPTURE_TIMEOUT_S)
        self.assertLessEqual(self.elapsed, 30)
        self.assertLessEqual(read.call_args.kwargs["timeout"],
                             clear_fresh_session.AFTER_CLEAR_CAPTURE_INTERVAL_S)
        self.assertNotIn("after_clear", self.record["clear_provider_sessions"])

    def test_old_id_then_new_id_passes(self):
        read = Mock(side_effect=[self.evidence(OLD), self.evidence(OLD), self.evidence(NEW)])
        self.assertEqual(self.capture(read)["session_id"], NEW)
        self.assert_changed()
        self.assertEqual(read.call_count, 3)
        self.assertEqual(self.elapsed, 2 * clear_fresh_session.AFTER_CLEAR_CAPTURE_INTERVAL_S)

    def test_old_id_until_deadline_fails(self):
        read = Mock(return_value=self.evidence(OLD))
        with self.assertRaisesRegex(assertions.AssertionError, "pre-clear native provider session at deadline"):
            self.capture(read)
        self.assertGreater(read.call_count, 1)
        self.assertEqual(self.elapsed, clear_fresh_session.AFTER_CLEAR_CAPTURE_TIMEOUT_S)
        self.assertNotIn("after_clear", self.record["clear_provider_sessions"])

    def test_new_id_read_after_deadline_is_not_fresh(self):
        read = Mock()

        def delayed(*args, **kwargs):
            if read.call_count == 1:
                return self.evidence(None)
            self.elapsed = clear_fresh_session.AFTER_CLEAR_CAPTURE_TIMEOUT_S + 0.01
            return self.evidence(NEW)

        read.side_effect = delayed
        with self.assertRaisesRegex(assertions.AssertionError, "observed native provider session ID"):
            self.capture(read)
        self.assertEqual(read.call_count, 2)
        self.assertNotIn("after_clear", self.record["clear_provider_sessions"])

    def test_unavailable_or_foreign_evidence_fails_without_retry(self):
        for response in ((503, {}), (200, []), self.evidence(None, channel_id="43"),
                         self.evidence(None, provider="codex")):
            with self.subTest(response=response):
                self.elapsed = 0
                read = Mock(side_effect=[self.evidence(None), response, self.evidence(NEW)])
                with self.assertRaisesRegex(assertions.AssertionError, "unavailable or mismatched"):
                    self.capture(read)
                self.assertEqual(read.call_count, 2)
                self.assertEqual(self.elapsed, clear_fresh_session.AFTER_CLEAR_CAPTURE_INTERVAL_S)

    def test_before_clear_null_still_fails_without_retry(self):
        read = Mock(side_effect=[self.evidence(None), self.evidence(NEW)])
        with self.assertRaisesRegex(assertions.AssertionError, "observed native provider session ID"):
            self.capture(read, label="before_clear")
        self.assertEqual(read.call_count, 1)
        self.assertEqual(self.elapsed, 0)

    def transcript_root(self, variable):
        root = self.enterContext(tempfile.TemporaryDirectory())
        self.enterContext(patch.dict(os.environ, {variable: root}))
        return Path(root)

    def after_record(self, provider):
        return {"clear_provider_sessions": {label: {"provider": provider, "session_id": sid}
                                           for label, sid in (("before_clear", OLD), ("after_clear", NEW))}}

    def test_e51_codex_cells_plan_capture_and_clear_assertions(self):
        scenarios = Path(__file__).resolve().parents[4] / "tests/e2e/tui_relay/scenarios"
        scenario = yaml.safe_load((scenarios / "E-51-codex-clear-and-turns.yaml").read_text())
        ops = ["provider_session_changed", "fresh_session_first_prompt", "restored_context_present",
               "previous_session_reference", "restored_pairs_reported", "prior_turn_recalled"]
        planned = clear_fresh_session.plan(scenario, cell="codex-herdr")
        self.assertEqual([s["capture_provider_session"]["label"] for s in planned["steps"]
                          if clear_fresh_session.owns(s)], ["before_clear", "after_clear"])
        self.assertEqual([next(iter(s)) for s in planned["assertions"][-6:]], ops)
        self.assertEqual(clear_fresh_session.plan(scenario, cell="codex-pipe"), scenario)

    def test_codex_first_prompt_reads_rollout_user_input(self):
        path = self.transcript_root("CODEX_HOME") / "sessions/2026/12/18" / f"rollout-test-{NEW}.jsonl"
        path.parent.mkdir(parents=True)

        def event(text):
            return {"type": "event_msg", "payload": {"type": "user_message", "message": text}}

        def item(*parts, kinds=()):
            return {"type": "response_item", "payload": {"type": "message", "role": "user",
                    "content": [{"type": "input_text", "text": part} for part in parts],
                    "internal_chat_message_metadata_passthrough": {"content_item_kinds": kinds}}}

        env = "<environment_context>cwd</environment_context>"
        agents = "# AGENTS.md instructions for /tmp/project\n\n<INSTRUCTIONS>rules</INSTRUCTIONS>"
        setup = [event(env), item(agents, env), item("context", kinds=["agents_md.instructions"]),
                 item("!pwd", kinds=["shell.user_command"])]
        for row, expected in ((event("actual input"), "actual input"), (item("one", "two"), "one\ntwo"),
                              (item(agents, kinds=["user.text"]), agents)):
            with self.subTest(expected=expected):
                path.write_text("\n".join(json.dumps(r) for r in [*setup, row, event("later")]))
                self.assertEqual(clear_fresh_session.first_prompt({"session": "after_clear"},
                                 record=self.after_record("codex")), expected)

    def test_previous_session_reference_requires_pre_clear_id_and_existing_path(self):
        path = Path(self.enterContext(tempfile.TemporaryDirectory())) / 'prior "turn" [1].jsonl'
        path.touch()
        params = {"previous_session_reference": {"session": "after_clear", "before": "before_clear"}}
        for provider in ("claude", "codex"):
            line = f"[직전 세션 provider={provider} session_id={OLD} path={json.dumps(str(path))}]"
            for prompt in ("no reference", f"[직전 세션 session_id={OLD}]", line.replace(OLD, NEW),
                           line.replace("turn", "missing"), line.replace(provider, "foreign"), line):
                with self.subTest(prompt=prompt), patch.object(clear_fresh_session, "first_prompt", return_value=prompt):
                    if prompt == line:
                        clear_fresh_session.run_assertion(params, record=self.after_record(provider))
                    else:
                        with self.assertRaises(assertions.AssertionError):
                            clear_fresh_session.run_assertion(params, record=self.after_record(provider))

    def test_codex_rollout_lookup_fails_closed_on_zero_or_many_matches(self):
        root = self.transcript_root("CODEX_HOME") / "sessions"
        for count in (0, 2):
            for i in range(count):
                path = root / str(i) / f"rollout-test-{NEW}.jsonl"
                path.parent.mkdir(parents=True)
                path.touch()
            with self.subTest(count=count), self.assertRaisesRegex(assertions.AssertionError, f"found {count}"):
                clear_fresh_session.first_prompt({"session": "after_clear"}, record=self.after_record("codex"))


class ScenarioPlanTests(unittest.TestCase):
    def setUp(self):
        path = Path(__file__).resolve().parents[4] / "tests/e2e/tui_relay/scenarios/E-50-claude-clear-and-turns.yaml"
        self.scenario = yaml.safe_load(path.read_text())

    def test_each_target_cell_adds_six_explicit_assertions_and_two_captures(self):
        planned = clear_fresh_session.plan(self.scenario, cell="claude-herdr")
        scenario_schema.validate_scenario_schema(planned)
        self.assertEqual(len(planned["assertions"]), len(self.scenario["assertions"]) + 6)
        self.assertEqual(planned["assertions"][-6:], self.scenario["fresh_session_after_clear"]["assertions"])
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
        planned = clear_fresh_session.plan(self.scenario, cell="claude-herdr")
        steps = planned["steps"]
        clear = next(i for i, step in enumerate(steps) if step.get("send_discord_prompt", "").strip() == "!clear")
        self.assertEqual(steps[clear - 1], {"capture_provider_session": {"label": "before_clear"}})
        self.assertEqual(steps[-1]["wait_for_discord_text"], "[E2E:E50:{run_id}:RECALL]")
        self.assertEqual(steps[-3], {"capture_provider_session": {"label": "after_clear"}})
        self.assertEqual(steps[-4]["wait_for_discord_text"], "[E2E:E50:{run_id}:AFTER_CLEAR]")
        self.assertEqual(clear_fresh_session.plan(planned, cell="claude-herdr"), planned)

    def test_clear_plan_rejects_a_message_with_trailing_words(self):
        clear = next(step for step in self.scenario["steps"] if step.get("send_discord_prompt") == "!clear")
        clear["send_discord_prompt"] = "!clear now"
        with self.assertRaisesRegex(ValueError, "one text !clear"):
            clear_fresh_session.plan(self.scenario, cell="claude-herdr")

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
                clear_fresh_session.plan(scenario, cell="claude-herdr")


if __name__ == "__main__":
    unittest.main()
