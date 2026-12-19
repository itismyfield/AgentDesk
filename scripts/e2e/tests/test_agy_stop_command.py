import base64
import json
from pathlib import Path
import sys
import tempfile
import unittest
import uuid
from unittest import mock

REPO = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(REPO))
from scripts.dev_instance.driver_admission import Admission  # noqa: E402
from scripts.dev_instance.files import InstanceError  # noqa: E402
from scripts.e2e.agy_cell import driver, judge, scenario  # noqa: E402
from scripts.e2e.tests.test_agy_cell import (  # noqa: E402
    ADMITTED, BOT, CHANNEL, E66_KEYS, FOOTER, MANIFEST, READY_DETAIL, AcpServer, Cell, acp_delivery, good)


class StopServer(AcpServer):
    def __init__(self, root, failure=None):
        super().__init__(READY_DETAIL)
        self.root, self.failure = Path(root), failure
        self.session = "00000000-0000-4000-8000-000000000001"
        self.execution, self.log_id = uuid.uuid4(), uuid.uuid4()
        self.send_announce = mock.Mock(side_effect=self.stop)
        self.stop_id = None

    def deliver(self, base, agent, text, author, guid, deadline):
        reply = super().deliver(base, agent, text, author, guid, deadline)
        name = guid.rsplit("-", 1)[1]
        if name == "stop_followup" and self.failure == "no_followup_start":
            raise InstanceError("fixture followup delivery refused")
        if name != "stop_command":
            body = "\n".join(judge.long_lines("r1")) if name == "L" else text.rsplit(" ", 1)[-1]
            if name != "stop_followup" or self.failure != "followup":
                acp_delivery(self.root, "r1", name, terminal={"Done": {"conversation": self.session, "body": body}})
            return reply
        message = int(self.inputs[-1][0])
        self.key = {"destination": int(CHANNEL), "id": message, "nonce": str(uuid.UUID(int=message))}
        self.row = {"version": 5, "key": self.key, "ended": None,
                    "live": {"execution_nonce": str(self.execution), "cards": []}, "footer": None}
        self.path = self.root / "o_store" / CHANNEL / "agy-delivery" / f"{message}.json"
        self.path.write_text(json.dumps(self.row))
        self.relay = self.root / "ar" / self.execution.hex / "relay"
        self.relay.mkdir(parents=True)
        self.stream = bytearray()
        self.frame(kind="header", header={"destination": int(CHANNEL), "execution_nonce": str(self.execution),
                   "log_id": str(self.log_id), "config_id": "fixture", "wire_version": 1, "log_version": 1,
                   "procedure_version": 1})
        key = "foreground-prompt:" + self.key["nonce"]
        self.action(key, {"kind": "foreground_prompt", **self.key}, "session/prompt", 3)
        if self.failure == "already_cancelled":
            self.cancel_frames()
        return reply

    def frame(self, **frame):
        offset, payload = len(self.stream), json.dumps(frame).encode()
        self.stream.extend(len(payload).to_bytes(8, "big") + payload + bytes(32))
        (self.relay / "relay.log").write_bytes(self.stream)
        (self.relay / "durable-end").write_text(json.dumps(
            {"log_id": str(self.log_id), "end": len(self.stream), "digest": [0] * 32}))
        return offset

    def action(self, key, intent, method, rpc_id):
        cause = self.frame(kind="intent", epoch=1, body=intent)
        request = {"jsonrpc": "2.0", "method": method, "params": {"sessionId": self.session}}
        if rpc_id:
            request.update(id=rpc_id)
            request["params"]["prompt"] = [{"type": "text", "text": "fixture"}]
        start = self.frame(kind="accepted", epoch=1, action={"key": key, "cause": cause, "members": [],
                           "direction": "Request" if rpc_id else "Notification", "rpc_id": rpc_id,
                           "raw_b64": base64.b64encode(json.dumps(request).encode()).decode()})
        self.frame(kind="write_result", accepted_start=start, complete=True)

    def cancel_frames(self):
        self.action("cancel:foreground-prompt:" + self.key["nonce"], {"kind": "recorded_cancel", "prompt": 3},
                    "session/cancel", None)
        if self.failure == "escalated":
            self.frame(kind="exit", code=None, signal=15)
            self.frame(kind="seal")
        else:
            response = {"jsonrpc": "2.0", "id": 3, "result": {
                "stopReason": "refusal" if self.failure == "refusal" else "cancelled"}}
            self.frame(kind="inbound", raw_b64=base64.b64encode(json.dumps(response).encode()).decode())

    def stop(self, channel, text):
        if (channel, text) != (CHANNEL, "!stop"):
            raise AssertionError("unexpected control input")
        if self.failure == "send_unconfirmed":
            raise InstanceError("fixture stop delivery unconfirmed")
        self.stop_id = str(int(scenario.snowflake_at(self.wall())) + 1)
        consumed = self.root / "runtime/last_message/antigravity" / f"{channel}.consumed.json"
        consumed.parent.mkdir(parents=True)
        consumed.write_text(json.dumps([] if self.failure == "not_consumed" else [int(self.stop_id)]))
        if self.failure == "timeout":
            return self.stop_id
        if self.failure not in ("unrelated", "cancelled_during_lease"):
            self.cancel_frames()
        self.footer_id = str(int(self.stop_id) + 1)
        self.row.update(ended="Footer" if self.failure == "unsettled" else "Complete",
                        recorded={"terminal": "Failed", "footer": "-# Antigravity 실행 실패"},
                        footer={"message": int(self.footer_id), "bot": int(BOT)})
        if self.failure == "normal_done":
            self.row["recorded"]["terminal"] = {"Done": {"conversation": self.session, "body": "not cancelled"}}
        self.path.write_text(json.dumps(self.row))
        return self.stop_id

    def wall(self):
        return 1420070401 + self.now

    def local(self, url, deadline):
        row = super().local(url, deadline)
        if not self.delivered or not self.delivered[-1][2].endswith("-stop_command") or "turn-lease" not in url:
            return row
        if self.failure == "late_done_slow_lease" and self.now == self.inputs[-1][1] + 5:
            self.now += 4
        if self.failure == "cancelled_during_lease" and not self.stop_id:
            self.cancel_frames()
        if self.failure == "budget":
            self.now = 90
        if self.failure == "unregistered" and self.stop_id:
            raise InstanceError("missing mailbox")
        if self.failure == "lease" and self.stop_id:
            row = {"user_message_id": self.key["id"], "turn_nonce": self.key["nonce"]}
        if row is not None:
            row.update(provider="antigravity", channel_id=int(CHANNEL))
            if self.failure == "foreign":
                row.update(user_message_id=self.key["id"] + 1)
        return row

    def channel_messages(self, channel, after):
        if not self.delivered[-1][2].endswith("-stop_command"):
            return super().channel_messages(channel, after)
        if not self.stop_id or not getattr(self, "footer_id", None):
            return []
        row = {"id": self.footer_id, "channel_id": channel, "author": {"id": BOT, "bot": True},
               "content": "-# Antigravity 실행 실패"}
        if self.failure == "already_stopping_reply":
            return [row, {**row, "id": str(int(row["id"]) + 1), "content": "이미 중지 중이에요.",
                          "message_reference": {"message_id": self.stop_id}}]
        if self.failure == "wrong_receipt":
            return [{**row, "id": str(int(row["id"]) + 1)}]
        if self.failure in ("check_done", "checkmark", "plain_done"):
            chrome = {"check_done": "-# ✅ 완료", "checkmark": "-# ✅ · model", "plain_done": "-# 완료"}
            return [{**row, "content": chrome[self.failure]}]
        if self.failure == "done_footer" or (
                self.failure in ("late_done", "late_done_slow_lease") and self.now >= self.inputs[-1][1] + 6):
            return [row, {**row, "id": str(int(row["id"]) + 1), "content": FOOTER}]
        return [row]


class StopCommand(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = temporary.name
        profile = {**MANIFEST["profile"], "name": "agy-acp", "human_user": "42"}
        self.admitted = Admission({**MANIFEST, "root": self.root, "profile": profile}, ADMITTED.run, ADMITTED.observed)

    def test_cancel_evidence_rejects_cancel_before_after_frontier(self):
        server = StopServer(self.root)
        (server.root / "o_store" / CHANNEL / "agy-delivery").mkdir(parents=True)
        server.deliver("", "antigravity", "stop", "42", "agy-e2e-r1-stop_command", 90)
        manifest = self.admitted.manifest
        _, proof = scenario.agy_acp_evidence.turn_state(manifest, server.key["id"])
        server.cancel_frames()
        frontier = len(server.stream)
        evidence = scenario.agy_acp_evidence.cancel_evidence(manifest, proof, after=frontier)
        self.assertEqual(evidence[2], "other_terminal")

    def test_e66_stop_contract_is_acp_only(self):
        spec = scenario.load_spec(driver.SPEC)
        self.assertEqual(spec["pending"], ["input_while_busy", "restart_resume"])
        self.assertEqual([step["name"] for step in spec["turns"]], ["T1", "L", "T2", "stop_command", "stop_followup"])
        cell = Cell(good)
        with mock.patch.object(scenario, "inflight_session", return_value="s1"):
            headless = scenario.run_e65(ADMITTED, cell, spec, local=cell.local, clock=cell.clock,
                                        sleep=cell.sleep, run_id="r1")
        self.assertEqual((headless["status"], headless["transmissions"]), ("PASS", 3))
        profile = Path(self.root) / "profile"
        profile.write_text("agy-headless")
        report = driver.report(headless, {"state_dir": Path(self.root), "profile": profile}, "r1")
        self.assertEqual([item["key"] for item in report["assertions"]], E66_KEYS)
        missing = driver.report(headless, {"state_dir": Path(self.root), "profile": profile}, "missing", "agy-acp")
        self.assertEqual((missing["status"], missing["reason"]), ("FAIL", "incomplete_e66_assertions"))

    def test_e66_stop_requires_current_cancel_failed_release_no_done_and_a_completed_followup(self):
        cases = [(None, None), ("escalated", None), ("timeout", "stop_not_cancelled"),
                 ("lease", "lease_not_released"), ("unsettled", "stop_not_settled"),
                 ("done_footer", "unexpected_completion_footer"), ("followup", "followup_not_completed"),
                 ("unrelated", "stop_not_cancelled"), ("refusal", "stop_not_cancelled"),
                 ("unregistered", "lease_not_released"), ("late_done", "unexpected_completion_footer"),
                 ("normal_done", "unexpected_completion_footer"), ("not_consumed", "stop_command_not_consumed"),
                 ("wrong_receipt", "failed_footer_unobserved"), ("budget", "stop_not_sent"),
                 ("check_done", "unexpected_completion_footer"), ("checkmark", "unexpected_completion_footer"),
                 ("plain_done", "unexpected_completion_footer"), ("send_unconfirmed", "stop_send_unconfirmed"),
                 ("late_done_slow_lease", "unexpected_completion_footer"),
                 ("cancelled_during_lease", "stop_not_sent"),
                 ("already_stopping_reply", "stop_command_rejected"),
                 ("no_followup_start", "followup_not_started"),
                 ("foreign", "stop_not_sent"), ("already_cancelled", "stop_not_sent")]
        for mode, reason in cases:
            with self.subTest(mode=mode), tempfile.TemporaryDirectory(dir=self.root) as temp:
                temp = str(Path(temp).resolve())
                server = StopServer(temp, mode)
                admitted = Admission({**self.admitted.manifest, "root": temp}, ADMITTED.run, ADMITTED.observed)
                with mock.patch.object(scenario, "admit", return_value=admitted):
                    result = scenario.execute(Path(temp), "inst", scenario.load_spec(driver.SPEC),
                                              profiles=("agy-acp",), rest_factory=lambda *_: server, local=server.local,
                                              clock=server.clock, sleep=server.sleep, wall=server.wall,
                                              run_id="r1", send=server.deliver, budget_until=90 if mode == "budget" else None)
                profile = Path(temp) / "profile"
                profile.write_text("agy-acp")
                report = driver.report(result, {"state_dir": Path(temp), "profile": profile}, "r1")
                by_key = {row["key"]: row["status"] for row in report["assertions"]}
                self.assertIn("E-66/stop_command", by_key)
                expected = "FAIL" if reason else "PASS"
                self.assertEqual((result["status"], by_key["E-66/stop_command"]), (expected, expected), result)
                if reason:
                    self.assertIn(reason, result["reasons"]["stop_command"])
                else:
                    self.assertEqual(result["transmissions"], 6)
                    self.assertEqual(result["stop_command"]["message_id"], server.stop_id)
                    self.assertTrue(result["stop_command"]["consumed"])
                    self.assertEqual(list(result["inputs"]), ["T1", "L", "T2", "stop_command", "stop_followup"])
                if mode == "already_stopping_reply":
                    self.assertTrue(result["stop_command"]["rejected"])
                if mode in ("foreign", "already_cancelled", "cancelled_during_lease", "budget"):
                    server.send_announce.assert_not_called()
                else:
                    server.send_announce.assert_called_once_with(CHANNEL, "!stop")
                self.assertEqual(any(guid.endswith("-stop_followup") for _, _, guid in server.delivered),
                                 mode in (None, "escalated", "followup", "no_followup_start"))


if __name__ == "__main__":
    unittest.main()
