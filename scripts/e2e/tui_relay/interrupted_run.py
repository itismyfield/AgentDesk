from __future__ import annotations

import os
from pathlib import Path
import sys
import time

from .scenario_schema import STEP_OPTIONS
from . import assertions, herdr, interrupted_live, interrupted_tool_result, source_compare, wait_timeout


class Run:
    def __init__(self, driver, args, scenario, client, run_id, record):
        self.driver, self.args, self.scenario = driver, args, scenario
        self.client, self.run_id, self.record = client, run_id, record
        self.ctx = self.lock = self.setup_id = self.start_message_id = self.proof = None
        self.attempted = False
        self.before_rows = self.before_messages = self.post_signal_messages = self.exit_messages = None
        self.resumed = self.file_identity = self.exit_rows = None

    def prepare(self):
        sys.path.insert(0, str(Path(__file__).resolve().parents[3]))
        try:
            import fcntl
            from scripts.dev_instance.files import _open_dir, safe_absolute
            from . import herdr_interrupt
        finally:
            sys.path.pop(0)
        self.ctx = herdr_interrupt.admit(self.driver, self.args, self.scenario, self.run_id)
        self.lock = _open_dir(self.ctx.root)
        fcntl.flock(self.lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        self.lease = herdr_interrupt._lease(self.args, self.run_id)
        if self.client.base_url != self.ctx.cell.base_url:
            raise self.driver.HarnessEvidenceError("sender is not the admitted instance")
        detail = self.check()
        herdr.detail_ready(self.driver, 200, detail, allowed=[], channel=self.ctx.channel_id)
        herdr.clean_turn(herdr.ready(detail, endpoint=self.args.herdr_endpoint, channel=self.ctx.channel_id))
        self.idle(detail)
        writers = [r for r in detail.get("tui_o_writer_readiness", []) if isinstance(r, dict)
                   and str(r.get("channel_id")) == self.ctx.channel_id and r.get("provider") == "claude"]
        if (len(writers) != 1 or writers[0].get("accepts") is not True
                or "hold_reason" not in writers[0] or writers[0]["hold_reason"] is not None):
            raise self.driver.HarnessEvidenceError("no accepting Claude writer for admitted channel")
        self.log = safe_absolute(self.ctx.root / "logs" / "dcserver.stdout.log")
        self.cursor = interrupted_live.log_cursor(self.log)

    def check(self):
        from . import herdr_interrupt

        self.ctx.verify()
        if herdr_interrupt._lease(self.args, self.run_id) != self.lease:
            raise self.driver.HarnessEvidenceError("cell lease changed")
        detail = self.ctx.get("/api/health/detail")
        if detail.get("boot_incarnation") != self.ctx.boot_incarnation:
            raise self.driver.HarnessEvidenceError("dcserver boot changed")
        return detail

    def idle(self, detail):
        channel = self.ctx.channel_id
        mailboxes = detail.get("mailboxes")
        if (isinstance(mailboxes, list) and all(isinstance(box, dict) and self.driver._mailbox_channel_id(box)
                                                for box in mailboxes)
                and not any(self.driver._mailbox_channel_id(box) == channel for box in mailboxes)):
            providers = [p for p in detail.get("providers", []) if isinstance(p, dict) and p.get("name") == "claude"]
            held = (detail.get("persisted_queues") or {}).get("claude")
            if (len(providers) == 1 and providers[0].get("runtime_state_complete") is True
                    and providers[0].get("connected") is True and providers[0].get("restart_pending") is False
                    and not detail.get("mailbox_observation_failures") and detail.get("fully_recovered") is True
                    and isinstance(held, dict) and held.get(channel, False) is False
                    and all(type(obj.get(key)) is int and obj[key] == 0 for obj, key in
                            [(providers[0], "active_turns"), (providers[0], "queue_depth"),
                             (detail, "global_active"), (detail, "global_finalizing")])):
                return
        self.driver._assert_health_target_idle(detail, channel_id=channel, cell=self.args.cell)

    def rows(self):
        from . import herdr_interrupt

        session, key, path, file_id = herdr_interrupt._transcript(self.ctx)
        if ((session, key, str(path)) != (self.proof["session_id"], self.proof["session_key"],
                                         self.proof["transcript_path"])
                or self.file_identity is not None and self.file_identity != file_id):
            raise self.driver.HarnessEvidenceError("native session or transcript replaced")
        self.file_identity = file_id
        return self.pinned_rows()

    def pinned_rows(self):
        from scripts.dev_instance.files import safe_absolute

        path = safe_absolute(self.proof["transcript_path"])
        info = path.lstat()
        if (info.st_dev, info.st_ino) != self.file_identity or info.st_size > 16 * 1024 * 1024:
            raise self.driver.HarnessEvidenceError("native transcript identity or read budget changed")
        rows = list(source_compare.transcript_rows(path, with_line_numbers=True))
        after = path.lstat()
        if (after.st_dev, after.st_ino, after.st_size, after.st_mtime_ns, after.st_ctime_ns) != (
                info.st_dev, info.st_ino, info.st_size, info.st_mtime_ns, info.st_ctime_ns):
            raise self.driver.HarnessEvidenceError("native transcript changed during read")
        return rows

    def messages(self):
        rows = self.ctx.discord.fetch_messages(self.ctx.channel_id, after_id=self.setup_id, limit=100)
        if (len(rows) >= 100 or any(not str(r.get("id") or "").isdigit()
                                    or int(r["id"]) <= int(self.setup_id) for r in rows)
                or len({str(r["id"]) for r in rows}) != len(rows)):
            raise self.driver.HarnessEvidenceError("incomplete Discord observation window")
        return rows

    def snapshot(self, proof):
        self.proof = proof
        self.before_messages = self.messages()
        self.before_rows = self.rows()

    def kill(self, options):
        from . import herdr_interrupt

        if not self.start_message_id or self.attempted:
            raise self.driver.HarnessEvidenceError("missing START or interruption already attempted")
        self.attempted = True
        receipt = herdr_interrupt.kill_tui_process(self.driver, self.args, context=self.ctx, run_id=self.run_id,
                                                  options=options, snapshot=self.snapshot,
                                                  start_message_id=self.start_message_id)
        self.record["provider_interruption"] = {key: value for key, value in receipt.items()
                                                if key != "transcript_path"}
        self.proof = receipt
        self.post_signal_messages = self.messages()
        return receipt

    def identity(self):
        return {"channel_id": self.ctx.channel_id, "execution_nonce": self.proof["execution_nonce"],
                "provider_pid": self.proof["pid"], "provider_start": self.proof["started"]}

    def observe_exit(self, timeout):
        if self.proof is None:
            raise self.driver.HarnessEvidenceError("no bound provider interruption")
        end = time.monotonic() + timeout
        starts = interrupted_tool_result.witness(self.before_rows, run_id=self.run_id,
                                                  session_id=self.proof["session_id"])["rows"].get("start", [])
        start = starts[0] if len(starts) == 1 else None
        while True:
            detail = self.check()
            try:
                self.idle(detail)
            except assertions.AssertionError:
                settled = False
            else:
                settled = True
            matched = interrupted_live.matched_exit(interrupted_live.log_since(self.log, self.cursor), self.identity())
            if settled and matched:
                self.exit_rows, self.exit_messages = self.pinned_rows(), self.messages()
                delivery = interrupted_live.exit_delivery(
                    self.before_rows, self.before_messages, self.post_signal_messages, self.exit_messages,
                    self.proof["session_id"], start, self.ctx.provider_bot_id, None, self.exit_rows)
                if (delivery.get("exit_notice_ids") or delivery.get("restart_notice_ids")
                        or any(delivery.get("published_ids", {}).values()) or time.monotonic() >= end):
                    return
            if time.monotonic() >= end:
                raise self.driver.HarnessEvidenceError("pre-resume settled target and attributed provider exit not established")
            time.sleep(1)

    def wait_body(self, marker, timeout):
        end = time.monotonic() + timeout
        while True:
            detail = self.check()
            rows = self.messages()
            visible = any((assertions.author_relay_body(r, self.ctx.provider_bot_id) or "").strip() == marker
                          for r in rows)
            if visible:
                try:
                    self.idle(detail)
                except assertions.AssertionError:
                    pass
                else:
                    self.rows()
                    self.resumed = self.proof["session_id"]
                    return
            if time.monotonic() >= end:
                raise assertions.AssertionError("same-session settled provider body not observed: " + marker)
            time.sleep(1)

    def finish(self):
        final = self.check()
        self.idle(final)
        report = interrupted_live.evaluate(
            run_id=self.run_id, session_id=self.proof["session_id"], resumed_session_id=self.resumed,
            after=f"[E2E:E8322:{wait_timeout.marker_identity(self.run_id)}:AFTER]", rows=self.rows(),
            messages=self.messages(), writer_rows=final.get("tui_o_writer_readiness"),
            log_text=interrupted_live.log_since(self.log, self.cursor), exit_identity=self.identity(),
            server_before=self.ctx.boot_incarnation, server_after=final.get("boot_incarnation"),
            before_rows=self.before_rows, before_messages=self.before_messages, exit_messages=self.exit_messages,
            post_signal_messages=self.post_signal_messages, bot_id=self.ctx.provider_bot_id, exit_rows=self.exit_rows)
        witness = report["witness"]
        if (witness.get("tool_use_id") != self.proof["tool_use_id"]
                or witness["rows"].get("tool_use") != [self.proof["tool_use_line"]]):
            report["unevaluable"].append("bound_interruption_tool")
            report["verdict"] = "UNEVALUABLE"
        self.record["interrupted_tool_result"] = report
        self.record["assertions"].append({"spec": {"interrupted_tool_result": {}}, "status": report["verdict"]})
        if report["verdict"] == "UNEVALUABLE":
            raise self.driver.HarnessEvidenceError(", ".join(report["unevaluable"]))
        if report["verdict"] != "PASS":
            raise assertions.AssertionError(", ".join(report["failures"]))

    def send(self, prompt):
        self.check()
        entry = self.driver._record_send(self.record, "send_discord_prompt", prompt)
        result = self.client.send(self.ctx.channel_id, prompt)
        self.driver._ack_send(entry, result)
        mid = str(entry.get("message_id") or "")
        if not mid.isdigit() or int(mid) <= int(self.setup_id):
            raise self.driver.HarnessEvidenceError("prompt not acknowledged by the admitted channel")
        self.record.update(real_provider_contacted=True, agent_mode_actual="real_live")
        return mid

    def execute(self):
        phase = "isolated_preflight"
        evidence = self.driver.HarnessEvidenceError
        abort = False
        self.record["coverage_scope"] = "isolated Claude Herdr, native transcript, dcserver and Discord"
        try:
            self.prepare()
            self.check()
            setup = self.client.send_control(self.ctx.channel_id,
                                             f"### E2E SETUP E-8322 cell=claude-herdr run={self.run_id}")
            setup_id = str(setup.get("message_id") or setup.get("id") or "")
            if not setup_id.isdigit() or int(setup_id) <= 0:
                raise evidence("setup message ID not established")
            self.setup_id = setup_id
            for step in self.scenario["steps"]:
                phase = next(iter(set(step) & STEP_OPTIONS.keys()))
                value = step[phase]
                if phase == "send_discord_prompt":
                    mid = self.send(value.replace("{run_id}", self.run_id))
                    if self.start_message_id is None:
                        self.start_message_id = mid
                elif phase == "kill_tui_process":
                    self.driver.deliver_step(self.client, step, cell=self.args.cell, run_id=self.run_id,
                                             channel_id=self.ctx.channel_id, record=self.record, args=self.args,
                                             scenario=self.scenario, interrupt=self)
                elif phase == "observe_provider_exit":
                    self.observe_exit(value.get("timeout_s", 120))
                elif phase == "wait_for_discord_text":
                    self.wait_body(value, step.get("timeout_s", 120))
                else:
                    raise evidence("unsupported E-8322 action")
            phase = "interrupted_tool_result"
            self.finish()
            self.record.update(status="pass", reason=None)
        except self.driver.PhaseDeadlineExpired:
            abort = True
            raise
        except Exception as error:
            known = isinstance(error, (evidence, assertions.AssertionError))
            reason = str(error) if known else type(error).__name__
            self.record.update(status="fail", reason=reason, failure_attribution={"source": phase, "raw_reason": reason})
            if phase != "interrupted_tool_result" or not known or isinstance(error, evidence):
                self.record["failure_attribution"]["classification"] = "unevaluable"
                self.record.setdefault("interrupted_tool_result", {"verdict": "UNEVALUABLE", "stage": phase})
        finally:
            if self.setup_id and not abort:
                try:
                    self.check()
                    self.driver.send_teardown_marker(client=self.client, channel_id=self.ctx.channel_id,
                                                     scenario_id="E-8322", cell=self.args.cell, run_id=self.run_id)
                except Exception as error:
                    self.record.update(status="fail", reason=f"verified teardown unavailable: {type(error).__name__}")
            if self.lock is not None:
                os.close(self.lock)
            self.record["completed_at"] = self.driver.dt.datetime.now().isoformat(timespec="seconds")
            self.driver._refresh_agent_mode_record(self.record, scenario=self.scenario,
                                                  declared_agent_mode=self.record["agent_mode"], dry_run=False)
            self.driver._refresh_coverage_class_record(self.record, scenario=self.scenario,
                                                      declared_coverage_class=self.record["coverage_class"], dry_run=False)
        return self.record
