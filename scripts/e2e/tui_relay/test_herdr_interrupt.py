import json
import re
import tempfile
from contextlib import nullcontext
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import Mock, patch

from scripts.e2e.tests.herdr_support import HerdrCase, driver, health, herdr


class HerdrInterrupt(HerdrCase):
    def test_interrupted_claude_turn_requires_bound_kill_and_live_witness(self):
        from tui_relay import herdr_interrupt, interrupted_live, interrupted_run

        scenario = {"id": "E-8322", "isolation": "required", "destructive": True,
                    "cells": ["claude-herdr"], "explicit_only": True}
        args = self.args
        args.herdr_isolated_server, args.allow_destructive = True, True
        args.filter, args.reset_before_each = "E-8322", False
        proof = {"channel_id": "41", "session_id": "local-session", "session_key": "session-key",
                 "execution_nonce": "initial", "pid": 1000, "started": "start-time",
                 "transcript_path": "/fixture/transcript.jsonl", "tool_use_id": "first-bash", "tool_use_line": 4,
                 "pane_id": "test-pane", "boot_incarnation": "boot-same", "_start_identity": {"pid": 1000}}
        for label, other, isolated, start_message_id in (
            ("bound", {}, True, "101"),
            ("PID reused after verification", {"started": "other-start"}, True, "101"),
            ("different PID", {"pid": 1001}, True, "101"),
            ("different execution", {"execution_nonce": "other-nonce"}, True, "101"),
            ("shared server", {}, False, "101"),
            ("missing START receipt", {}, True, None),
        ):
            with self.subTest(label=label):
                args.herdr_isolated_server = isolated
                record = {"id": "E-8322"}
                interruption = interrupted_run.Run(driver, args, scenario, self.client, "case", record)
                interruption.ctx = SimpleNamespace(scenario=scenario, channel_id="41",
                                                   root=Path("/fixture"), provider_bot_id="492", verify=Mock())
                interruption.setup_id = "100"
                interruption.start_message_id = start_message_id
                send_signal = Mock()
                with patch.dict(driver.os.environ, {"AGENTDESK_E2E_ALLOW_DESTRUCTIVE": "1"}, clear=True), \
                     patch.object(driver.os, "kill", side_effect=AssertionError("offline only")), \
                     patch.object(interruption, "snapshot", return_value=None), \
                     patch.object(interruption, "messages", return_value=[]), \
                     patch.object(herdr_interrupt, "_collect", side_effect=[proof, {**proof, **other}]), \
                     patch.object(herdr_interrupt, "_bound_signal", return_value=nullcontext(send_signal)):
                    def dispatch():
                        return driver.deliver_step(self.client, {"kill_tui_process": {"timeout_s": 60}},
                                                   cell="claude-herdr", run_id="case", channel_id="41",
                                                   record=record, args=args, scenario=scenario,
                                                   interrupt=interruption)

                    if label == "bound":
                        dispatch()
                        self.assertTrue(send_signal.called)
                        identity = interruption.identity()
                    else:
                        with self.assertRaises(driver.assertions.AssertionError):
                            dispatch()
                        send_signal.assert_not_called()

        pane = SimpleNamespace(root=Path("/fixture"), channel_id="41", server_pid=8030, herdr_pid=8040,
                               provider_image_identity=("expected-native-image",))
        provider, shell = dict(pid=8050, ppid=8060), 8060
        with patch.object(herdr_interrupt, "_herdr_read", side_effect=[
                {"snapshot": {"protocol": 22, "panes": [{"cwd": "/fixture/home/workspaces/claude", "pane_id": "p1"}]}},
                {"process_info": {"shell_pid": shell, "pane_id": "p1", "foreground_processes": [{"pid": 8050}]}}]), \
             patch.object(herdr_interrupt, "_process", return_value=provider), \
             patch.object(herdr_interrupt, "_running_image_identity", return_value=("different-executable",)), \
             patch.object(herdr_interrupt, "_process_args"):
            with self.assertRaisesRegex(herdr_interrupt.Refused, "not the admitted native Claude image"):
                herdr_interrupt._pane_process(pane, "initial")

        bot_id, after = "492", "[E2E:E8322:case:AFTER]"

        def entry(line, kind, content, **identity):
            return line, {"sessionId": "local-session", "type": kind, "message": {"content": content},
                          **identity}

        def message(mid, body):
            return {"id": str(mid), "content": body, "author": {"id": bot_id, "bot": True}}

        start = entry(3, "user", "[E2E:E8322:case:START]", uuid="unique-start")
        command = 'python3 -c "import time; time.sleep(90); print(\'E8322_case_DONE\')"'
        call = entry(4, "assistant", [{"type": "tool_use", "name": "Bash", "id": "first-bash",
                                      "input": {"command": command, "run_in_background": False}}],
                     uuid="unique-call", parentUuid="unique-start")
        placeholder = entry(5, "user", [{"type": "tool_result", "tool_use_id": "first-bash",
                                         "content": "[Tool call interrupted: the session ended before this call's result was recorded]"}])
        actual = entry(7, "user", [{"type": "tool_result", "tool_use_id": "first-bash",
                                    "content": "Exit code 137"}])
        background_call = entry(4, "assistant", [{"type": "tool_use", "name": "Bash", "id": "first-bash",
                                                 "input": {"command": command, "run_in_background": True}}],
                                uuid="unique-call", parentUuid="unique-start")
        with tempfile.TemporaryDirectory() as directory:
            transcript = Path(directory) / "local-session.jsonl"
            for label, entries in (("live tool", [start, call]),
                                   ("finished tool", [start, call, placeholder]),
                                   ("background tool", [start, background_call]),
                                   ("unrelated run", [entry(3, "user", "[E2E:E8322:other:START]",
                                                            uuid="unique-start"), call])):
                with self.subTest(label=label):
                    transcript.write_text("\n".join(json.dumps(source) for _, source in entries) + "\n")
                    if label == "live tool":
                        self.assertEqual(herdr_interrupt._running_bash(transcript, "local-session", "case"),
                                         ("first-bash", 2))
                    else:
                        with self.assertRaises(herdr_interrupt.Refused):
                            herdr_interrupt._running_bash(transcript, "local-session", "case")

        rows = [start, call, placeholder, entry(6, "user", "Resume"), actual]
        before_messages = []
        exit_messages = [message(41, interrupted_live.EXIT_NOTICE)]
        known_exit = ('event="herdr_provider_exit" provider=claude channel_id=41 execution_nonce=initial '
                      'provider_pid=1000 provider_start="start-time" exit_code=137 '
                      'herdr_event="provider_exited"\n')
        source = Path(__file__).resolve().parents[3] / "src/services/discord/turn_finalizer/provider_exit.rs"
        fields = source.read_text().split('event = "herdr_provider_exit"', 1)[1].split(");", 1)[0]
        for key in interrupted_live._fields(known_exit).keys() - {"event"}:
            self.assertRegex(fields, rf"(?m)^\s*{re.escape(key)}\s*[,=]")
        writer_rows = [{"provider": "claude", "channel_id": "41", "accepts": True, "hold_reason": None}]
        observed = dict(run_id="case", session_id="local-session", after=after, rows=rows,
                        messages=exit_messages + [message(42, after)], writer_rows=writer_rows,
                        log_text=known_exit, exit_identity=identity,
                        server_before="boot-same", server_after="boot-same", before_rows=[start, call], exit_rows=[start, call, placeholder],
                        bot_id=bot_id, before_messages=before_messages, exit_messages=exit_messages,
                        resumed_session_id="local-session")
        report = interrupted_live.evaluate(**observed)
        self.assertEqual(report["verdict"], "PASS", report)
        self.assertEqual(report["witness"]["tool_use_id"], "first-bash")
        self.assertEqual(report["witness"]["rows"]["tool_result"], [5, 7])
        self.assertEqual(report["exit_delivery"]["case"], "no_residual")

        residual = entry(5, "assistant", [{"type": "text", "text": "not posted before provider exit"}])
        output = message(43, "not posted before provider exit")
        published = [output, *exit_messages]
        residual_input = {**observed, "before_rows": [start, call, residual],
                          "messages": published + [message(42, after)], "exit_messages": published,
                          "post_signal_messages": [], "exit_rows": [start, call, residual]}
        report = interrupted_live.evaluate(**residual_input)
        self.assertEqual(report["verdict"], "PASS", report)
        self.assertEqual(report["exit_delivery"]["case"], "residual")
        for changed_messages in ([], [output], exit_messages,
                                 published + [message(44, interrupted_live.EXIT_NOTICE)]):
            report = interrupted_live.evaluate(**{**residual_input, "exit_messages": changed_messages})
            self.assertEqual(report["verdict"], "FAIL", report)
        raced = interrupted_live.evaluate(**{**observed, "exit_rows": [start, call, residual]})
        self.assertEqual(raced["verdict"], "UNEVALUABLE", raced)
        late = interrupted_live.evaluate(**{**residual_input,
            "messages": [*residual_input["messages"], message(44, interrupted_live.EXIT_NOTICE)]})
        self.assertEqual(late["verdict"], "FAIL")
        self.assertEqual(late["exit_delivery"]["late_exit_notice_ids"], ["44"])
        for ambiguous_timing in (None, [output]):
            report = interrupted_live.evaluate(**{**residual_input, "post_signal_messages": ambiguous_timing})
            self.assertEqual(report["verdict"], "UNEVALUABLE", report)

        for label, changes, verdict in (
            ("witness absent", {"rows": rows[:-1]}, "UNEVALUABLE"),
            ("different session", {"rows": rows[:-1] + [(7, {**actual[1], "sessionId": "other"})]}, "UNEVALUABLE"),
            ("duplicate AFTER", {"messages": observed["messages"] + [message(43, after)]}, "FAIL"),
            ("unknown exit cause", {"log_text": known_exit.replace("137", "unknown")}, "UNEVALUABLE"),
            ("missing exit status", {"log_text": known_exit.replace('exit_code=137 ', "")}, "UNEVALUABLE"),
            ("different status", {"log_text": known_exit.replace("137", "0")}, "UNEVALUABLE"),
            ("missing kill receipt", {"exit_identity": {**identity, "requested_signal": None}}, "UNEVALUABLE"),
            ("invalid signal name", {"log_text": known_exit.replace("exit_code=137", "signal=SIGNOTOBSERVED")}, "UNEVALUABLE"),
            ("late restart warning", {"messages": observed["messages"] + [message(44, "⚠️ 서버 재시작")]}, "FAIL"),
            ("exit log wrong identity", {"log_text": known_exit.replace("provider_pid=1000", "provider_pid=1001")}, "UNEVALUABLE"),
            ("misleading restart notice", {"exit_messages": exit_messages + [message(43, "⚠️ 서버 재시작")]}, "FAIL"),
            ("dcserver restarted", {"server_after": "boot-different"}, "FAIL"),
            ("wrong resumed session", {"resumed_session_id": "different-session"}, "UNEVALUABLE"),
            ("live writer is held", {"writer_rows": [{**writer_rows[0], "hold_reason": "busy"}]}, "FAIL"),
            ("schema blocked", {"log_text": known_exit + "channel_id=41 SchemaBlocked\n"}, "FAIL"),
            ("writer stopped", {"log_text": known_exit + "channel=41 writer actor stopped\n"}, "FAIL"),
        ):
            with self.subTest(label=label):
                report = interrupted_live.evaluate(**{**observed, **changes})
                self.assertEqual(report["verdict"], verdict, report)

        path = Path(__file__).resolve().parents[3] / "tests/e2e/tui_relay/scenarios/8322-interrupted-tool-result.yaml"
        declared = driver.wait_timeout.expand_markers(driver.yaml.safe_load(path.read_text()), "case")
        prefix = f"[E2E:E8322:{driver.wait_timeout.marker_identity('case')}:"
        args.herdr_isolated_server = True
        mailbox = dict(channel_id=41, provider="claude", agent_turn_status="idle", relay_stall_state="healthy",
                       queue_depth=0, has_cancel_token=False,
                       recovery_started=False, queue_holds_input=False,
                       active_user_message_id=None, relay_health=dict(
                           provider="claude", channel_id=41, active_turn="none", queue_depth=0,
                           delivery_active=False, mailbox_has_cancel_token=False,
                           pending_thread_proof=False, stale_thread_proof=False, desynced=False,
                           mailbox_active_user_msg_id=None, pending_discord_callback_msg_id=None))
        cold_idle = dict(mailboxes=[], providers=[dict(name="claude", connected=True, restart_pending=False,
                         runtime_state_complete=True, active_turns=0, queue_depth=0)], global_active=0,
                         global_finalizing=0, fully_recovered=True, persisted_queues={"claude": {}})
        cold_run = interrupted_run.Run(driver, args, scenario, self.client, "case", {})
        cold_run.ctx = SimpleNamespace(channel_id="41")
        cold_run.idle(cold_idle)
        cold_run.idle({**cold_idle, "global_finalizing": 2, "fully_recovered": False,
                       "mailbox_observation_failures": [{"provider": "claude", "channel_id": 42}]})
        for changes in ({"persisted_queues": {}}, {"persisted_queues": {"claude": {"41": True}}},
                        {"mailbox_observation_failures": [{"provider": "claude", "channel_id": 41}]}):
            with self.assertRaises(driver.assertions.AssertionError):
                cold_run.idle({**cold_idle, **changes})
        for label, verdict in (("mock live end-to-end", "PASS"),
                                              ("undiagnosed exit", "UNEVALUABLE"),
                                              ("preflight writer held", None), ("preflight target held", None)):
            with self.subTest(label=label), tempfile.TemporaryDirectory() as directory:
                root = Path(directory).resolve()
                log = root / "logs/dcserver.stdout.log"
                log.parent.mkdir()
                log.write_text("")
                transcript = root / "local-session.jsonl"
                transcript.touch()
                stat = transcript.stat()
                file_id = stat.st_dev, stat.st_ino
                messages = []
                send = Mock(base_url=args.base_url)
                send.send_control.return_value = {"id": "100"}
                observe = Mock()
                observe.fetch_messages.side_effect = lambda *_a, **_k: list(messages)
                detail = dict(health(), boot_incarnation="boot-same", mailboxes=[mailbox],
                              tui_o_writer_readiness=[{**writer_rows[0], "hold_reason": "busy"}
                                                     if label == "preflight writer held" else writer_rows[0]])
                detail["herdr"]["input_holds"] = 1
                hold = {"channel": "41" if label == "preflight target held" else "99", "provider": "claude",
                        "state": "retired", "input_hold": {"recorded_at": "now"}}
                context = SimpleNamespace(scenario=declared, channel_id="41", root=root,
                                          cell=SimpleNamespace(base_url=args.base_url), discord=observe,
                                          boot_incarnation="boot-same", provider_bot_id=bot_id,
                                          verify=Mock(), get=Mock(return_value=detail))
                resume = prefix + "RESUMED]"
                final_body = prefix + "AFTER]"

                def write_rows(lines):
                    transcript.write_text("\n\n" + "\n".join(json.dumps(source) for _, source in lines) + "\n")

                def prompt(channel, body):
                    self.assertEqual(channel, "41")
                    if prefix + "START]" in body:
                        write_rows([start, call])
                        return {"id": "101"}
                    if prefix + "RESUME]" in body:
                        write_rows(rows)
                        messages.append(message(104, resume))
                        return {"id": "103"}
                    if final_body in body:
                        messages.append(message(106, final_body))
                        return {"id": "105"}
                    self.fail("unexpected fixture input")

                def provider_ends():
                    write_rows([start, call, placeholder])
                    log.write_text(known_exit if verdict == "PASS" else known_exit.replace('exit_code=137 ', ""))
                    messages.append(message(102, interrupted_live.EXIT_NOTICE))

                send.send.side_effect = prompt
                record = dict(id="E-8322", agent_mode="real_live", coverage_class="live", assertions=[])
                with patch.dict(driver.os.environ, {"AGENTDESK_E2E_ALLOW_DESTRUCTIVE": "1"}, clear=True), \
                     patch.object(driver.os, "kill", side_effect=AssertionError("offline only")), \
                     patch.object(driver.time, "sleep", side_effect=AssertionError("offline fixtures must not poll")), \
                     patch.object(herdr_interrupt, "admit", return_value=context), \
                     patch.object(herdr_interrupt, "read_status", return_value={"executions": [hold], "other_input_holds": []}), \
                     patch.object(herdr_interrupt, "_lease", return_value=(1, 2, 3, 4)), \
                     patch.object(herdr_interrupt, "_transcript",
                                  return_value=("local-session", "session-key", transcript, file_id)), \
                     patch.object(herdr_interrupt, "_collect",
                                  return_value={**proof, "transcript_path": str(transcript)}), \
                     patch.object(herdr_interrupt, "_bound_signal", return_value=nullcontext(provider_ends)):
                    result = herdr._run(driver, declared, args, send, "case", record)
                self.assertEqual(result["status"], "pass" if verdict == "PASS" else "fail", result)
                if verdict is None:
                    self.assertEqual(log.read_text(), "")
                    send.send.assert_not_called()
                    send.send_control.assert_not_called()
                else:
                    self.assertEqual(result["interrupted_tool_result"]["verdict"], verdict, result)
                    self.assertIn(message(106, final_body), messages)

    def test_the_interrupt_reads_the_lease_the_driver_takes(self):
        from tui_relay import herdr_interrupt
        args = SimpleNamespace(cell="claude-herdr")
        with tempfile.TemporaryDirectory() as leases, \
                patch.object(driver.lease, "DEFAULT_LEASE_DIR", Path(leases)), \
                driver.lease.acquire("claude-herdr-case", cell=args.cell):
            self.assertEqual(herdr_interrupt._lease(args, "case"), herdr_interrupt._lease(args, "case"))
            with self.assertRaisesRegex(herdr_interrupt.Refused, "does not hold the cell lease"):
                herdr_interrupt._lease(args, "other")

    def test_kill_target_discovery_survives_macos_python_and_transient_rows(self):
        from tui_relay import herdr_interrupt

        script = herdr_interrupt._tool_script("case").encode()
        framework = b"/opt/homebrew/Cellar/python@3.14/3.14.0/Frameworks/Python.framework/Versions/3.14" \
                    b"/Resources/Python.app/Contents/MacOS/Python"

        def tree(children, argv, gone=()):
            def run(command, **_kwargs):
                return SimpleNamespace(returncode=0 if children.get(int(command[-1])) else 1,
                                       stdout=" ".join(map(str, children.get(int(command[-1]), []))))

            def process(pid):
                if pid in gone:
                    raise herdr_interrupt.Refused("Darwin BSD/unique process identity unreadable")
                return {"pid": pid, "ppid": next(p for p, kids in children.items() if pid in kids)}

            return (patch.object(herdr_interrupt.subprocess, "run", side_effect=run),
                    patch.object(herdr_interrupt, "_process", side_effect=process),
                    patch.object(herdr_interrupt, "_process_args", return_value=([argv, b"-c", script], [])))

        for label, platform, argv, children, gone, found in (
            ("macOS framework python", "darwin", framework, {500: [600]}, (), True),
            ("framework path off macOS", "linux", framework, {500: [600]}, (), False),
            ("sibling exits mid-scan", "linux", b"/usr/bin/python3", {500: [601, 600]}, (601,), False),
        ):
            with self.subTest(label=label):
                run, process, process_args = tree(children, argv, gone)
                with run, process, process_args, patch.object(herdr_interrupt.sys, "platform", platform):
                    if found:
                        self.assertEqual(herdr_interrupt._running_child(500, "case")["pid"], 600)
                    else:
                        with self.assertRaises(herdr_interrupt.NotRunningYet):
                            herdr_interrupt._running_child(500, "case")

        row = {"channel": "41", "provider": "claude", "input_hold": None}
        status = {"other_input_holds": [], "executions": [dict(row, state="retired", nonce="old"),
                                                          dict(row, state="pending"),
                                                          dict(row, channel="99", state="retired", input_hold={})]}
        context = SimpleNamespace(verify=Mock(), channel_id="41", root=Path("/fixture"),
                                  cell=SimpleNamespace(binary=Path("/fixture/agentdesk"), environment={}))
        with patch.object(herdr_interrupt, "_lease", return_value=(1, 2, 3, 4)), \
             patch.object(herdr_interrupt.subprocess, "run",
                          return_value=SimpleNamespace(returncode=0, stdout=json.dumps(status))):
            with self.assertRaises(herdr_interrupt.NotRunningYet):
                herdr_interrupt._collect(driver, self.args, context, "case", "101")
