import base64
import contextlib
import io
import json
from pathlib import Path
import sys
import tempfile
import unittest
import urllib.error
import uuid
from unittest import mock

REPO = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(REPO))
from scripts.dev_instance.driver_admission import Admission, IdentityRefused  # noqa: E402
from scripts.dev_instance.files import InstanceError  # noqa: E402
from scripts.e2e.agy_cell import driver, instance, judge, scenario  # noqa: E402
from scripts.e2e.tests.test_agy_cell import (  # noqa: E402
    ADMITTED, BOT, CHANNEL, E66_KEYS, FOOTER, HEAD, MANIFEST, READY_DETAIL, AcpServer, Cell, CellFixture,
    acp_delivery, good)


class StopServer(AcpServer):
    def __init__(self, root, failure=None):
        super().__init__(READY_DETAIL)
        self.home, self.failure = Path(root), failure
        self.root = self.home / ".adk/dev/instances/inst"
        self.record = self.root / "runtime/instance-run.json"
        self.record.parent.mkdir(parents=True)
        self.before = {**ADMITTED.run, "head": HEAD, "pid": 73, "live_ready": True, "verified": True}
        self.profile = {**MANIFEST["profile"], "name": "agy-acp", "human_user": "42"}
        self.frames, self.restarted, self.steer_id = [], False, None
        self.session = "00000000-0000-4000-8000-000000000001"
        self.send_command = mock.Mock(side_effect=self.stop)
        self.stop_id = None

    def deliver(self, base, agent, text, author, guid, deadline):
        reply = super().deliver(base, agent, text, author, guid, deadline)
        name = guid.rsplit("-", 1)[1]
        if name == "stop_followup" and self.failure == "no_followup_start":
            raise InstanceError("fixture followup delivery refused")
        if name not in ("stop_command", "input_while_busy"):
            body = "\n".join(judge.long_lines("r1")) if name == "L" else text.rsplit(" ", 1)[-1]
            unfinished = name == "stop_followup" and self.failure == "followup"
            changed = name == "restart_followup" and self.failure == "different_conversation"
            acp_delivery(self.root, "r1", name, stage=None if unfinished else "Complete",
                         terminal={"Done": {"conversation": str(uuid.uuid4()) if changed else self.session, "body": body}})
            return reply
        self.execution, self.log_id = uuid.uuid4(), uuid.uuid4()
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
        if name == "input_while_busy":
            self.send_command.side_effect = self.steer
            self.anchor = scenario.snowflake_at(self.wall())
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

    def action(self, key, intent, method, rpc_id, members=None):
        cause = self.frame(kind="intent", epoch=1, body=intent)
        request = {"jsonrpc": "2.0", "method": method, "params": {"sessionId": self.session}}
        if rpc_id:
            request.update(id=rpc_id)
            request["params"]["prompt"] = [{"type": "text", "text": "fixture"}]
        start = self.frame(kind="accepted", epoch=1, action={"key": key, "cause": cause, "members": members or [],
                           "direction": "Request" if rpc_id else "Notification", "rpc_id": rpc_id,
                           "raw_b64": base64.b64encode(json.dumps(request).encode()).decode()})
        self.frame(kind="write_result", accepted_start=start, complete=True)
        return start

    def cancel_frames(self):
        self.action("cancel:foreground-prompt:" + self.key["nonce"], {"kind": "recorded_cancel", "prompt": 3},
                    "session/cancel", None)
        if self.failure in ("escalated", "escalated_as_stopped"):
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
                        recorded={"terminal": {"Done": {"conversation": self.session, "body": "NO_REPLY"}},
                                  "footer": "-# ⏹ 중단 · 3초 (12:33)"},
                        footer={"message": int(self.footer_id), "bot": int(BOT)})
        if self.failure == "normal_done":
            self.row["recorded"]["footer"] = FOOTER
        if self.failure in ("escalated", "cancelled_as_failed"):
            self.row["recorded"] = {"terminal": "Failed", "footer": "-# ⚠️ 오류 · 3초 (12:33)\nprovider가 응답을 완료하지 못했어요."}
        self.path.write_text(json.dumps(self.row))
        return self.stop_id

    def steer(self, channel, text):
        if channel != CHANNEL or text.startswith(("!", "/", "DISPATCH:")) or "AGY66-r1-RESUMED" not in text:
            raise AssertionError("expected a plain, run-specific steering prompt")
        if self.failure == "steer_unconfirmed":
            raise InstanceError("steering delivery unconfirmed")
        self.steer_id = str(int(scenario.snowflake_at(self.wall())) + 1)
        if self.failure == "missing_write":
            return self.steer_id
        message = int(self.steer_id) + int(self.failure == "other_message")
        self.steer_start = self.action(f"steering-prompt:{self.key['nonce']}:{message}",
                                       {"kind": "steering_prompt", **self.key, "message": message},
                                       "session/prompt", 4, [f"discord:{channel}:{message}"])
        if self.failure == "duplicate_write":
            self.frame(kind="write_result", accepted_start=self.steer_start, complete=True)
        if self.failure == "early_end":
            self.row.update(ended="Footer", recorded={"terminal": "Failed"})
            self.path.write_text(json.dumps(self.row))
        return self.steer_id

    def up(self, argv, **kwargs):
        self.argv = argv
        stream = io.StringIO()
        child = mock.Mock(stdin=stream)
        child.poll.return_value = None

        def flush():
            payload = stream.getvalue()
            if not payload.endswith("\n") or len(payload.splitlines()) != len(self.frames) + 1:
                raise AssertionError("expected one newline-delimited control frame")
            frame = json.loads(payload.splitlines()[-1])
            self.frames.append(frame)
            if len(self.frames) == 1:
                self.record.write_text(json.dumps(self.before))
            elif self.failure == "broken_pipe":
                raise BrokenPipeError()
            elif self.failure != "refused":
                self.resume(frame)

        stream.flush = flush
        return contextlib.nullcontext(child)

    def resume(self, frame):
        after = {**self.before, "pid": 74, "restarted_from": 73, "restart_custody": frame["turn"]}
        after.update({"same_pid": {"pid": 73}, "foreign_pid": {"restarted_from": 72},
                      "new_nonce": {"nonce": "n2"}, "new_binary": {"binary_sha256": "c" * 64},
                      "no_custody": {"restart_custody": None}}.get(self.failure, {}))
        self.record.write_text(json.dumps(after))
        if self.failure == "new_relay":
            new_log = uuid.uuid4()
            self.stream = self.stream.replace(str(self.log_id).encode(), str(new_log).encode())
            self.log_id = new_log
            self.frame(kind="seal")
        if self.failure == "new_execution":
            self.row["live"]["execution_nonce"] = str(uuid.uuid4())
        if self.failure == "new_turn":
            self.row["key"]["nonce"] = str(uuid.uuid4())
        if self.failure == "duplicate_after":
            self.frame(kind="write_result", accepted_start=self.steer_start, complete=True)
        body = "other" if self.failure == "no_marker" else "AGY66-r1-RESUMED"
        terminal = "Failed" if self.failure == "failed" else {"Done": {"conversation": self.session, "body": body}}
        if self.failure == "pending_card":
            self.row["live"]["cards"] = [{"receipt": None, "pending": {"attempt": "HandedOff"}}]
        self.answer = int(self.steer_id) + 1
        self.row.update(ended="Complete", recorded={"terminal": terminal, "steered": [int(self.steer_id)]},
                        receipts=[{"message": self.answer, "bot": int(BOT)}],
                        footer={"message": self.answer + 1, "bot": int(BOT)})
        if self.failure == "missing_steering":
            self.row["recorded"]["steered"] = []
        if self.failure == "missing_receipt":
            self.row["receipts"] = []
        self.path.write_text(json.dumps(self.row))

    def admit(self, *args, **kwargs):
        run = json.loads(self.record.read_text())
        manifest = {**MANIFEST, "root": str(self.root), "profile": self.profile}
        if "restarted_from" in run:
            if self.failure == "new_manifest":
                manifest["head"] = "e" * 40
            if self.failure == "temporary" and not self.restarted:
                self.restarted = True
                raise IdentityRefused("health unavailable")
            self.restarted = True
        return Admission(manifest, run, ADMITTED.observed)

    def client(self, admitted, deadline):
        if "restarted_from" not in admitted.run:
            return self
        self.resumed_at = self.now
        return mock.Mock(channel_messages=self.posts)

    def posts(self, channel, after):
        if self.delivered[-1][2].endswith("-restart_followup"):
            return super().channel_messages(channel, after)
        if after != self.anchor:
            raise AssertionError("lost original observation boundary")
        if self.failure == "read_error":
            raise InstanceError("Discord unavailable")
        row = {"id": str(self.answer), "channel_id": channel, "author": {"id": BOT, "bot": True},
               "content": "AGY66-r1-RESUMED"}
        if self.failure == "truncated":
            return [row] * 100
        footer = {**row, "id": str(self.answer + 1), "content": FOOTER if self.failure != "no_footer" else "x"}
        if self.failure == "wrong_post":
            row["id"] = str(self.answer + 3)
        if self.failure == "duplicate_post" or (self.failure == "slow_duplicate" and self.now >= self.resumed_at + 5):
            return [row, footer, {**row, "id": str(self.answer + 2)}]
        return [row, footer]

    def wall(self):
        return 1420070401 + self.now

    def local(self, url, deadline):
        row = super().local(url, deadline)
        if self.delivered and self.delivered[-1][2].endswith(("-input_while_busy", "-restart_followup")):
            if "health/detail" not in url:
                row["test_instance"]["pid"] = 74 if self.restarted else 73
                if self.failure == "wrong_health":
                    row["test_instance"]["pid"] = 75
                return row
            if self.delivered[-1][2].endswith("-restart_followup"):
                return row
            mailbox = row["mailboxes"][0]
            if self.restarted:
                if self.failure == "slow_duplicate" and self.now == self.resumed_at + 4:
                    self.now += 4
                if self.failure == "no_mailbox":
                    return {"mailboxes": []}
                if self.failure != "held":
                    mailbox.update(has_cancel_token=False, active_user_message_id=None, agent_turn_status="idle")
                else:
                    mailbox.update(has_cancel_token=True, agent_turn_status="active")
            elif self.failure == "foreign_input":
                mailbox.update(active_user_message_id=self.key["id"] + 1)
            elif self.failure == "ended_before_send":
                self.row.update(ended="Footer", recorded={"terminal": "Failed"})
                self.path.write_text(json.dumps(self.row))
            elif self.steer_id and self.failure == "out_of_time":
                self.now = 90
            elif self.steer_id and self.failure == "queued":
                mailbox.update(queue_depth=1, queue_holds_input=True)
            else:
                mailbox.update(has_cancel_token=True, agent_turn_status="active", active_user_message_id=self.key["id"])
            return row
        if not self.delivered or not self.delivered[-1][2].endswith("-stop_command") or "health/detail" not in url:
            return row
        if self.failure == "budget":
            self.now = 90
        if self.failure == "late_done_slow_lease" and self.now == self.inputs[-1][1] + 5:
            self.now += 4
        if self.failure == "cancelled_during_lease" and self.stop_id is None:
            self.cancel_frames()
        if self.failure == "unregistered" and self.stop_id:
            return {**row, "mailboxes": [], "mailbox_observation_failures": [{
                "provider": "antigravity", "channel_id": int(CHANNEL), "read": "snapshot",
                "observation_failure": "unreachable"}]}
        mailbox = row["mailboxes"][0]
        if self.failure == "busy" and self.stop_id:
            mailbox.update(has_cancel_token=True, agent_turn_status="active")
        if self.failure == "foreign":
            mailbox.update(active_user_message_id=self.key["id"] + 1)
        return row

    def channel_messages(self, channel, after):
        if self.delivered[-1][2].endswith("-input_while_busy"):
            if self.restarted:
                raise AssertionError("stale Discord client")
            if self.failure == "early_footer":
                return [{"id": str(int(after) + 1), "author": {"id": BOT, "bot": True}, "content": FOOTER}]
            return []
        if not self.delivered[-1][2].endswith("-stop_command"):
            return super().channel_messages(channel, after)
        if not self.stop_id or not getattr(self, "footer_id", None):
            return []
        row = {"id": self.footer_id, "channel_id": channel, "author": {"id": BOT, "bot": True},
               "content": self.row["recorded"]["footer"]}
        if self.failure == "already_stopping":
            return [row, {**row, "id": str(int(row["id"]) + 1), "content": "이미 중지 중이에요.",
                          "message_reference": {"message_id": self.stop_id}}]
        if self.failure == "wrong_receipt":
            return [{**row, "id": str(int(row["id"]) + 1)}]
        if self.failure in ("check_done", "checkmark", "plain_done"):
            chrome = {"check_done": "-# ✅ 완료", "checkmark": "-# ✅ · model", "plain_done": "-# 완료"}
            return [{**row, "content": chrome[self.failure]}]
        if self.failure == "done_footer" or (self.failure in ("late_done", "late_done_slow_lease") and self.now >= self.inputs[-1][1] + 6):
            return [row, {**row, "id": str(int(row["id"]) + 1), "content": FOOTER}]
        return [row]


class StopCommand(CellFixture):
    def setUp(self):
        super().setUp()
        (self.root / "profile").write_text('{"name": "agy-acp", "human_user": "42"}')
        (self.root / "admission").write_text('{"kind": "admission"}')
        binary = self.root / "worktree/target/debug/agentdesk"
        binary.parent.mkdir(parents=True)
        binary.write_bytes(b"bin")

    def drive(self, server, cell="agy-acp", *, http=False):
        def live(*args, **kwargs):
            return instance.live_run(*args, **kwargs, popen=server.up, clock=server.clock, sleep=server.sleep)

        def execute(*args, **kwargs):
            source = server if cell == "agy-acp" else Cell(good)
            factory = server.client if cell == "agy-acp" else lambda *_: source
            return scenario.execute(*args, **kwargs, rest_factory=factory, local=source.local, clock=source.clock,
                                    sleep=source.sleep, wall=server.wall, run_id="r1", send=None if http else server.deliver)

        with (mock.patch.object(Path, "home", return_value=server.home),
              mock.patch.object(scenario, "admit", side_effect=server.admit)):
            report = driver.run(self.config, HEAD, "r1", cell, inherited=lambda: None,
                                ensure=lambda *_: "inst", live=live, execute=execute, clock=server.clock,
                                budget_s=90 if server.failure in ("budget", "out_of_time") else 480)
        return report, json.loads(Path(report["evidence_paths"][0]).read_text())

    def test_startup_writer_and_exact_conflict_retry_only_before_first_input(self):
        for message, expected in (("unique provider runtime unavailable", "PASS"), ("unrelated conflict", "FAIL")):
            with self.subTest(message=message), tempfile.TemporaryDirectory(dir=self.root) as temp:
                server = StopServer(temp)
                server.detail = {}
                def ready(seconds):
                    server.now += seconds
                    server.detail = READY_DETAIL

                server.sleep = ready
                def deliver(request, **_kwargs):
                    args = json.loads(request.data)
                    self.assertEqual(args["channel_id"], CHANNEL)
                    reply = server.deliver(None, "antigravity", args["text"], args["author_discord_user_id"],
                                           args["origin_id"], None)
                    return io.BytesIO(json.dumps(reply).encode())

                conflict = urllib.error.HTTPError(MANIFEST["api"]["self_url"], 409, "", {},
                                                  io.BytesIO(json.dumps({"error": message}).encode()))
                responses = iter([conflict])
                def post(request, **options):
                    if error := next(responses, None):
                        raise error
                    return deliver(request, **options)

                context = contextlib.nullcontext(mock.Mock(open=post))
                with mock.patch.object(scenario.identity, "_transport", return_value=context):
                    report, result = self.drive(server, http=True)
                self.assertEqual(report["status"], expected)
                if expected == "PASS":
                    self.assertTrue(result["restart_resume"]["observed"])
                    self.assertIn("restart_followup", result["inputs"])
                else:
                    self.assertEqual(result["inputs"], {})
                    self.assertIn("send_unconfirmed", result["reasons"]["T1"])

    def test_e66_stop_contract_is_acp_only(self):
        spec = scenario.load_spec(driver.SPEC)
        self.assertNotIn("pending", spec)
        self.assertEqual([step["name"] for step in spec["turns"]],
                         ["T1", "L", "T2", "stop_command", "stop_followup", "input_while_busy", "restart_resume", "restart_followup"])
        server = StopServer(self.root)
        server.profile = MANIFEST["profile"]
        report, headless = self.drive(server, "agy-headless")
        self.assertEqual((headless["status"], headless["transmissions"]), ("PASS", 3))
        self.assertNotIn("--agy-acp-restart-once", server.argv)
        self.assertEqual(server.frames, [{"kind": "admission"}])
        self.assertEqual([item["key"] for item in report["assertions"]], E66_KEYS)
        missing = driver.report(headless, instance.load_config(self.config), "missing", "agy-acp")
        self.assertEqual((missing["status"], missing["reason"]), ("FAIL", "incomplete_e66_assertions"))

    def test_e66_stop_requires_current_cancel_failed_release_no_done_and_a_completed_followup(self):
        cases = [(None, None), ("escalated", None), ("timeout", "stop_not_cancelled"),
                 ("busy", "mailbox_not_idle"), ("unsettled", "stop_not_settled"),
                 ("done_footer", "unexpected_completion_footer"), ("followup", "followup_not_completed"),
                 ("escalated_as_stopped", "stop_not_cancelled"), ("cancelled_as_failed", "stop_not_cancelled"),
                 ("unrelated", "stop_not_cancelled"), ("refusal", "stop_not_cancelled"),
                 ("unregistered", "mailbox_not_idle"), ("late_done", "unexpected_completion_footer"),
                 ("normal_done", "unexpected_completion_footer"), ("not_consumed", "stop_command_not_consumed"),
                 ("wrong_receipt", "failed_footer_unobserved"), ("budget", "stop_not_sent"),
                 ("check_done", "unexpected_completion_footer"), ("checkmark", "unexpected_completion_footer"),
                 ("plain_done", "unexpected_completion_footer"), ("send_unconfirmed", "stop_send_unconfirmed"),
                 ("no_followup_start", "followup_not_started"),
                 ("foreign", "stop_not_sent"), ("already_cancelled", "stop_not_sent"),
                 ("late_done_slow_lease", "unexpected_completion_footer"),
                 ("cancelled_during_lease", "stop_not_sent"), ("already_stopping", "stop_command_rejected")]
        for mode, reason in cases:
            with self.subTest(mode=mode), tempfile.TemporaryDirectory(dir=self.root) as temp:
                temp = str(Path(temp).resolve())
                server = StopServer(temp, mode)
                report, result = self.drive(server)
                by_key = {row["key"]: row["status"] for row in report["assertions"]}
                self.assertIn("E-66/stop_command", by_key)
                expected = "FAIL" if reason else "PASS"
                self.assertEqual((result["status"], by_key["E-66/stop_command"]), (expected, expected), result)
                if reason:
                    self.assertIn(reason, result["reasons"]["stop_command"])
                    self.assertEqual("observation_failed" in result["reasons"]["stop_command"], mode == "send_unconfirmed")
                else:
                    self.assertIn("restart_followup", result["inputs"])
                    self.assertEqual(result["stop_command"]["message_id"], server.stop_id)
                    self.assertTrue(result["stop_command"]["consumed"])
                    self.assertIn("stop_followup", result["inputs"])
                if mode in ("foreign", "already_cancelled", "budget", "cancelled_during_lease"):
                    server.send_command.assert_not_called()
                else:
                    self.assertEqual(server.send_command.call_args_list.count(mock.call(CHANNEL, "!stop")), 1)
                self.assertEqual(any(guid.endswith("-stop_followup") for _, _, guid in server.delivered),
                                 mode in (None, "escalated", "followup", "no_followup_start"))

    def test_busy_steering_and_owned_restart_complete_the_same_acp_turn_once(self):
        steering_failures = {
            "foreign_input": "active_input_mismatch", "ended_before_send": "turn_ended_before_steer",
            "early_footer": "turn_ended_before_steer",
            "early_end": "turn_ended_before_restart", "queued": "steering_queued",
            "missing_write": "steering_write_missing", "other_message": "steering_write_missing",
            "duplicate_write": "steering_write_invalid", "out_of_time": "budget_exhausted",
            "steer_unconfirmed": "steering_send_unconfirmed",
        }
        restart_failures = {
            "different_conversation": "restart_followup_not_continued",
            "missing_steering": "steering_custody_mismatch",
            "broken_pipe": "restart_send_unconfirmed", "refused": "restart_unobserved",
            "foreign_pid": "restart_origin_mismatch", "same_pid": "restart_pid_unchanged",
            "new_nonce": "restart_nonce_mismatch", "new_binary": "restart_binary_mismatch",
            "new_manifest": "restart_manifest_mismatch", "no_custody": "restart_custody_mismatch",
            "new_relay": "steering_relay_changed", "new_execution": "turn_proof_mismatch",
            "new_turn": "turn_proof_mismatch", "duplicate_after": "steering_write_invalid",
            "wrong_health": "restart_health_mismatch", "missing_receipt": "receipts_missing",
            "failed": "acp_terminal_failed", "pending_card": "cards_pending", "no_marker": "acp_marker_missing",
            "duplicate_post": "duplicate_post", "slow_duplicate": "duplicate_post", "wrong_post": "unmatched_post",
            "truncated": "observation_truncated", "no_footer": "no_completion_footer",
            "held": "mailbox_not_idle", "no_mailbox": "mailbox_not_idle", "read_error": "observation_failed",
        }
        for mode, reason in {None: None, "temporary": None, **steering_failures, **restart_failures}.items():
            with self.subTest(mode=mode), tempfile.TemporaryDirectory(dir=self.root) as temp:
                server = StopServer(temp, mode)
                report, result = self.drive(server)
                assertions = {item["key"]: item for item in report["assertions"]}
                busy, resume = "input_while_busy", "restart_resume"
                self.assertEqual([assertions[f"E-66/{name}"]["status"] for name in (busy, resume, "scenario")],
                                 ["FAIL" if mode in steering_failures else "PASS", *["FAIL" if reason else "PASS"] * 2])
                self.assertEqual(report["status"], "FAIL" if reason else "PASS")
                self.assertIn("--agy-acp-restart-once", server.argv)
                self.assertEqual(server.frames[0], {"kind": "admission"})
                self.assertEqual("restart_followup" in result["inputs"], reason is None or mode in ("wrong_health", "different_conversation"))
                self.assertEqual(len(set(server.delivered)), len(server.delivered))
                self.assertEqual(result["inputs"][busy], str(server.key["id"]))
                self.assertEqual(result[busy]["message_id"], server.steer_id)
                self.assertEqual(len(server.frames), 1 if mode in steering_failures else 2)
                if mode in steering_failures:
                    self.assertFalse(assertions["E-66/restart_resume"]["complete"])
                else:
                    proof = {"id": server.key["id"], "nonce": str(uuid.UUID(int=server.key["id"])),
                             "execution": str(server.execution)}
                    self.assertEqual(server.frames[1], {"root": str(server.root), "nonce": "n1", "pid": 73,
                                                        "action": "agy-acp-restart", "turn": proof})
                    self.assertEqual(result[busy]["turn"], proof)
                if reason:
                    self.assertIn(reason, result["reasons"][busy if mode in steering_failures else resume])
                    if reason == "duplicate_post":
                        self.assertEqual(result[resume]["duplicate_posts"], 1)
                else:
                    self.assertTrue(all(item["complete"] for item in assertions.values()))
                    self.assertEqual(result[busy]["relay_id"], str(server.log_id))
                    evidence = result[resume]
                    self.assertEqual((evidence["pid_before"], evidence["pid_after"], evidence["restart_custody"]),
                                     (73, 74, proof))
                    self.assertEqual((evidence["response_ids"], evidence["duplicate_posts"]), ([str(server.answer)], 0))
                    self.assertEqual((evidence["terminal"], evidence["mailbox_idle"]), ("Done", True))
                    self.assertGreaterEqual(server.now, server.resumed_at + judge.LATE_WINDOW_S)


if __name__ == "__main__":
    unittest.main()
