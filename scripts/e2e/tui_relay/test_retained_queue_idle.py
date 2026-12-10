"""Retained history must not hide pending work or block an otherwise idle cell."""

from __future__ import annotations

import copy
import json
import sys
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import post_deploy_turn_smoke as smoke  # noqa: E402
import run_tui_relay as driver  # noqa: E402


class RetainedQueueIdle(unittest.TestCase):
    CHANNEL = "900000000000000050"

    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.target = self.root / f"discord_pending_queue/codex/discord_7a14995f62164ef1/{self.CHANNEL}.json"
        self.target.parent.mkdir(parents=True)
        self.retained = {
            "input": {
                "identity": {"primary": 1, "queued_generation": 1, "sources": []},
                "original": {"message_id": 1, "text": "보관된 입력", "queued_generation": 1},
                "phase": "reserved",
                "attempt": {"nonce": "unsent", "provider": "codex",
                            "target": {"host": "tmux", "owner": "fixture", "root": "/fixture",
                                       "execution_nonce": "fixture"},
                            "source": {"kind": "pre_source", "expected_session_id": None,
                                       "expected_transcript": None, "binding_watermark": None}},
            },
            "disposition": "known_not_sent",
            "reason": {"kind": "rejected", "reason": "known_not_sent: vetoed: composer_refused: Codex TUI warm follow-up"},
            "notice": {"kind": "retained_retry_required", "enqueued": True},
        }
        self.snapshot = {"version": 2, "items": [], "head_injection": None,
                         "retained_inputs": [self.retained], "terminal_identities": [], "admission_binds": []}

    def assert_busy(self, payload, busy):
        self.target.write_text(json.dumps(payload), encoding="utf-8")
        self.assertEqual(bool(driver._runtime_queue_violations(
            runtime_root=self.root, provider="codex", channel_id=self.CHANNEL)), busy)
        with patch.object(driver, "_read_health_detail", return_value={"mailboxes": []}):
            self.assertEqual(bool(smoke.preflight_busy_reasons(
                base_url="http://offline.invalid", cell="codex-tui", channel_id=self.CHANNEL,
                runtime_root=self.root)), busy)

    def test_completed_resend_notice_only_is_idle(self):
        self.assert_busy(self.snapshot, False)

    def test_other_known_completed_notices_are_idle(self):
        for disposition, kind in (("opaque_unsent", "retained_retry_required"), (None, "unconfirmed")):
            with self.subTest(disposition=disposition):
                self.retained["disposition"] = disposition
                self.retained["notice"]["kind"] = kind
                self.assert_busy(self.snapshot, False)

    def test_owner_requeue_and_owed_notice_stay_busy(self):
        for disposition, kind in (("known_not_sent", "retained_retry_required"),
                                  ("opaque_unsent", "retained_retry_required"), (None, "unconfirmed")):
            with self.subTest(disposition=disposition):
                self.retained["disposition"] = disposition
                self.retained["notice"] = {"kind": kind, "enqueued": False}
                self.assert_busy(self.snapshot, True)

    def test_completed_retained_does_not_hide_other_waiting_work(self):
        waiting = (("items", [{"message_id": 2}]), ("head_injection", self.retained["input"]),
                   ("admission_binds", [{"receipt": "r", "at": {"kind": "attempt"}}]),
                   ("retained_inputs", [self.retained, {**self.retained, "notice": {"enqueued": False}}]))
        self.assertEqual(self.target.stem, self.CHANNEL)
        for key, value in waiting:
            with self.subTest(key=key):
                self.assert_busy({**self.snapshot, key: value}, True)
        self.assert_busy({**self.snapshot, "admission_binds": [{"receipt": "r", "at": {"kind": "settled"}}]}, False)

    def test_attempt_bind_of_the_completed_retained_input_is_idle(self):
        at = {"kind": "attempt", "identity": self.retained["input"]["identity"],
              "attempt": self.retained["input"]["attempt"]}
        self.assert_busy({**self.snapshot, "admission_binds": [{"receipt": "r", "at": at}]}, False)
        def changed(path, value):
            bind = copy.deepcopy(at)
            node = bind
            for key in path[:-1]:
                node = node[key]
            node[path[-1]] = value
            return bind
        others = [changed(("attempt", "nonce"), "other"), changed(("identity", "primary"), 2),
                  changed(("attempt", "provider"), "claude"), changed(("attempt", "target", "owner"), "other"),
                  changed(("attempt", "source", "kind"), "other")]
        for other in others:
            with self.subTest(other=other):
                self.assert_busy({**self.snapshot, "admission_binds": [{"receipt": "r", "at": other}]}, True)
        owed = {**self.retained, "notice": {"kind": "retained_retry_required", "enqueued": False}}
        self.assert_busy({**self.snapshot, "retained_inputs": [owed], "admission_binds": [{"receipt": "r", "at": at}]}, True)
        blank = {**self.retained, "input": {}}
        for bind in ({"kind": "attempt"}, {"kind": "attempt", "identity": None, "attempt": None},
                     {"kind": "attempt", "identity": {}, "attempt": {}}):
            with self.subTest(bind=bind):
                self.assert_busy({**self.snapshot, "retained_inputs": [blank], "admission_binds": [{"receipt": "r", "at": bind}]}, True)

    def test_told_start_rejected_input_closes_only_its_own_opaque_bind(self):
        # The 11-16 E-50 queue's start-rejected original and the opaque bind receipt the runtime wrote for it.
        source = {"message_id": 1570629691600015441, "queued_generation": 553}
        original = {"author_id": 900000000000000018, "author_is_bot": True, **source, "created_at_wall_time_ms": 1794537701861,
                    "source_message_ids": [source["message_id"]],
                    "source_message_queued_generations": [{**source, "enqueued_at_epoch_us": 1794537701860997}],
                    "text": "응답에 정확히 한 줄로 [E2E:E50:bd44bdb2e758-20261113T024049Z-18899-E-50-claude-tui:T1] 만 출력해줘.",
                    "reply_context": '\u001eagentdesk.retry-prompt.v1\n{"version":1,"legacy_rendered":false,"raw":null,'
                                     '"selected":{"recovery":null,"feedback":null,"wip":null}}',
                    "has_reply_boundary": False, "merge_consecutive": False, "channel_id": 940000000050001,
                    "channel_name": None, "override_channel_id": None}
        identity = {"primary": source["message_id"], "queued_generation": 553, "sources": [source]}
        entry = {"input": {"identity": identity, "original": original, "phase": "reserved",
                           "attempt": None, "payload": None, "confirmation_deadline_ms": None},
                 "reason": {"kind": "rejected", "reason": "start_rejected: herdr launch current_session: fixture",
                            "start_failure": {"kind": "opaque", "failures": 5}},
                 "disposition": "known_not_sent", "notice": {"kind": "retained_retry_required", "enqueued": True}}
        bind = {"receipt": "tk:discord-d6c893c7c9f47d5db4ec8868608b3721:2f6615842a765733b2a939bc81b0e645",
                "at": {"kind": "opaque"}}
        told = {**self.snapshot, "retained_inputs": [entry], "admission_binds": [bind]}
        self.assert_busy(told, False)
        waiting = {"items": [{"message_id": 2}], "head_injection": self.retained["input"], "owed_drop_receipts": [{}],
                   "admission_binds": [{**bind, "receipt": bind["receipt"][:-1] + "0"}],
                   "retained_inputs": [{**entry, "input": {**entry["input"], "attempt": self.retained["input"]["attempt"]}}]}
        for key, value in waiting.items():
            with self.subTest(key=key):
                self.assert_busy({**told, key: value}, True)

    def test_told_refusals_are_history_and_untold_ones_are_waiting(self):
        # The 11-29 E-50 queue kept one front refused as readiness_unproven; four deploys skipped the cell on it.
        identity = {"primary": 2, "queued_generation": 656, "sources": [{"message_id": 2, "queued_generation": 656}]}
        front = {"input": {"identity": identity}, "members": [{"identity": identity, "fingerprint": "f"}],
                 "reason": "readiness_unproven", "notice": {"kind": "readiness_unproven", "enqueued": True},
                 "refused_at_ms": 1795960034823}
        attempt = {"nonce": "n", "provider": "claude",
                   "target": {"host": "h", "owner": "o", "root": "r", "execution_nonce": "e"},
                   "source": {"kind": "existing", "session_id": "s", "transcript": "t", "file": [1, 2], "offset": 3}}
        pre_source = {"kind": "pre_source", "expected_session_id": None, "expected_transcript": "t"}
        refusals = {"refused_fronts": front, "refused_inputs": {**front, "input": {"identity": identity, "attempt": attempt}}}
        for key, told in refusals.items():
            notice, member = told["notice"], told["members"][0]
            waiting = [None, {}, *({k: v for k, v in told.items() if k != name} for name in told),
                       *({**told, "notice": {**notice, "enqueued": value}} for value in (False, 1, None)),
                       {**told, "notice": {"enqueued": True}}, {**told, "refused_at_ms": True}, {**told, "reason": None},
                       {**told, "input": {}}, {**told, "input": {"identity": {}}}, {**told, "members": [None]},
                       {**told, "members": [{**member, "fingerprint": 1}]}, {**told, "members": [{**member, "identity": {}}]}]
            waiting += [{**told, "refused_at_ms": -1}, {**told, "refused_at_ms": 2 ** 64}]
            for bad in (None, {}, {"message_id": 2}, {"message_id": -1, "queued_generation": 1}):
                for shape in ({"sources": [bad]}, {"primary": bad}, {"primary": -1}, {"queued_generation": 2 ** 64}):
                    broken = {**identity, **shape}
                    waiting += [{**told, "input": {**told["input"], "identity": broken}},
                                {**told, "members": [{**member, "identity": broken}]}]
            if key == "refused_inputs":
                waiting += [front, {**told, "input": {**told["input"], "attempt": {}}}]
                for name, value in (("nonce", 1), ("provider", None), ("target", {}), ("source", {}), ("source", {"kind": "other"}),
                                    ("target", {**attempt["target"], "root": 1}), ("source", {**attempt["source"], "file": [1]}),
                                    ("source", {**attempt["source"], "offset": -1}), ("source", {**pre_source, "expected_transcript": 1})):
                    waiting.append({**told, "input": {**told["input"], "attempt": {**attempt, name: value}}})
            with self.subTest(key=key):
                self.assert_busy({**self.snapshot, key: [told]}, False)
                if key == "refused_inputs":
                    pre = {**told, "input": {**told["input"], "attempt": {**attempt, "source": pre_source}}}
                    self.assert_busy({**self.snapshot, key: [pre]}, False)
                for value in waiting:
                    with self.subTest(value=value):
                        self.assert_busy({**self.snapshot, key: [told, value]}, True)
                self.assert_busy({**self.snapshot, key: [told], "items": [{"message_id": 3}]}, True)
                self.assert_busy({**self.snapshot, key: told}, True)

    def test_unknown_dispositions_and_notice_shapes_stay_busy(self):
        for disposition in ("future", [], {}, 1):
            with self.subTest(disposition=disposition):
                self.assert_busy({**self.snapshot, "retained_inputs": [{**self.retained, "disposition": disposition}]}, True)
        for notice in (None, [], "sent", {}, {"kind": "retained_retry_required"},
                       {"kind": "future", "enqueued": True}, {"kind": "unconfirmed", "enqueued": True},
                       {"kind": "retained_retry_required", "enqueued": 1},
                       {"kind": "retained_retry_required", "enqueued": "true"},
                       {**self.retained["notice"], "future": True}):
            with self.subTest(notice=notice):
                self.assert_busy({**self.snapshot, "retained_inputs": [{**self.retained, "notice": notice}]}, True)
        for entry in (None, [], "retained", {}):
            with self.subTest(entry=entry):
                self.assert_busy({**self.snapshot, "retained_inputs": [entry]}, True)

    def test_shared_cleared_unconfirmed_cases_match_the_runtime(self):
        # The runtime's v2_holds_input test reads the same cases with the same `busy` verdicts.
        cases = json.loads((Path(__file__).parent / "tests/fixtures/queue_v2_cleared_unconfirmed_cases.json")
                           .read_text(encoding="utf-8"))
        self.assertEqual(len(cases["cases"]), 26)
        for case in cases["cases"]:
            with self.subTest(case=case["name"]):
                snapshot = copy.deepcopy(cases["base"])
                snapshot["retained_inputs"][0].update(case.get("retained", {}))
                snapshot.update(case.get("set", {}))
                self.assert_busy(snapshot, case["busy"])

    def test_legacy_payload_is_not_given_the_v2_exception(self):
        self.assert_busy([self.retained], True)
        self.assert_busy([{"message_id": 2}], True)
        self.assert_busy([], False)
        legacy = copy.deepcopy(self.snapshot)
        del legacy["version"]
        self.assert_busy(legacy, True)

    def test_shared_told_retained_inputs_leave_deploy_idle(self):
        cases = json.loads((Path(__file__).parent / "tests/fixtures/queue_v2_cleared_unconfirmed_cases.json")
                           .read_text(encoding="utf-8"))
        told = [case for case in cases["cases"] if case["name"] in (
            "told_known_not_sent_single_with_original_bind", "told_unconfirmed_single_with_original_bind")]
        self.assertEqual(len(told), 2)
        for case in told:
            with self.subTest(case=case["name"]):
                self.assertIs(case["busy"], False)
                snapshot = copy.deepcopy(cases["base"])
                snapshot["retained_inputs"][0].update(case["retained"])
                self.assertEqual(len(snapshot["retained_inputs"]), 1)
                entry = snapshot["retained_inputs"][0]
                bind = snapshot["admission_binds"][0]["at"]
                self.assertEqual(bind["identity"], entry["input"]["identity"])
                self.assertEqual(bind["attempt"], entry["input"]["attempt"])
                self.assert_busy(snapshot, case["busy"])

    def test_missing_notice_or_malformed_receipts_stay_busy(self):
        entry = copy.deepcopy(self.retained)
        del entry["notice"]
        self.assert_busy({**self.snapshot, "retained_inputs": [entry]}, True)
        for receipts in (None, {}, "future"):
            with self.subTest(receipts=receipts):
                self.assert_busy({**self.snapshot, "owed_drop_receipts": receipts}, True)


if __name__ == "__main__":
    unittest.main()
