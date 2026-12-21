"""Unit tests for cell helpers and scenario filtering.

Run with: python3 -m pytest scripts/e2e/tui_relay/test_cell_resolution.py
Or:       python3 scripts/e2e/tui_relay/test_cell_resolution.py
"""

from __future__ import annotations

import sys
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(ROOT / "scripts" / "e2e"))

import run_tui_relay as driver  # noqa: E402


class CellHelpers(unittest.TestCase):
    def test_opt_in_cli_smoke_uses_cell_observations_and_only_owned_session(self):
        import json
        import os
        import re
        import subprocess
        import tempfile
        from types import SimpleNamespace
        from unittest.mock import Mock, patch

        sys.path.insert(0, str(ROOT))
        from scripts.dev_instance.config import provider_home
        from tui_relay import cli_cell_context, cli_cell_smoke

        parent, other, thread, original = "13000", "13001", "14000", "14001"
        notify, provider, announce = "15001", "15002", "15003"
        instance = "58bc3957-0103-4be4-ac69-1602377bcf6e"
        for fault in ("", "wrong-bot", "missing-post", "reordered-long", "foreign-session", "replaced-turn", "not-settled", "tmux-only", "changed-terminal-row"):
            with self.subTest(fault=fault), tempfile.TemporaryDirectory() as temp:
                root = Path(temp).resolve()
                (root / "runtime/sessions").mkdir(parents=True)
                argv = [
                    "relay", "--cli-cell-smoke", "--cell", "claude-herdr", "--channel-id", parent,
                    "--handoff-from-agent", "codex", "--handoff-to-agent", "claude",
                    "--dev-instance-base", str(root.parent), "--dev-instance-id", instance,
                    "--base-url", "http://127.0.0.1:18791", "--allow-destructive", "--output", str(root),
                ]
                with patch.object(sys, "argv", argv):
                    args = driver.parse_args()
                self.assertTrue(args.cli_cell_smoke)
                unverified = Mock()
                with patch.object(args, "base_url", "https://remote.invalid"), self.assertRaises(ValueError):
                    cli_cell_context.admit_cli_cell(args, provider="claude", kind="cc", admission=unverified)
                unverified.assert_not_called()
                ctx = SimpleNamespace(
                    instance_id=instance, root=root, binary=root / "runtime/agentdesk",
                    environment={"AGENTDESK_API_URL":args.base_url}, cell=args.cell, channel_id=parent,
                    from_channel_id=other, from_agent="codex", to_agent="claude", channel_kind="cc",
                    announce_bot_id=announce, provider_bot_id=provider, notify_bot_id=notify, verify=Mock(),
                )
                ctx.owned_threads = cli_cell_context.CellThreads(
                    SimpleNamespace(manifest={"profile":{"bots":{"driver":notify}, "channels":[parent, other]}}), ctx.verify,
                )
                public, private, mailboxes, session_rows, mutations = [], [], {}, [], []
                key = f"claude/testing/cell:AdkTest-{instance}-claude-cell-t{thread}"

                def provider_turn(channel, mid, early, text):
                    session = "native-" + channel
                    path = provider_home(root, "claude") / "projects/fixture" / f"{session}.jsonl"
                    path.parent.mkdir(parents=True, exist_ok=True)
                    rows = [
                        dict(type="user", sessionId=session, message={"content": text}),
                        dict(type="assistant", sessionId=session, message={"content": [
                            {"type": "text", "text": early}, {"type": "tool_use", "id": "tool-" + mid}]}),
                    ]
                    path.write_text("\n".join(map(json.dumps, rows)))
                    mailboxes[channel] = dict(channel_id=int(channel), provider="claude", active_user_message_id=int(mid),
                                              has_cancel_token=True, queue_depth=0, queue_holds_input=False)

                def post(mid, channel, author, content):
                    return dict(id=str(mid), channel_id=channel, content=content, author=dict(id=author, bot=True))

                def thread_api(role, method, route, body=None):
                    self.assertEqual(role, "announce" if method == "GET" else "notify")
                    if (method, route) == ("POST", f"/channels/{parent}/threads"):
                        self.assertEqual(body["type"], 11)
                        return dict(type=11, id=thread, parent_id=parent, owner_id=notify, name=body["name"])
                    if method == "POST" and route == f"/channels/{thread}/messages":
                        early = re.search(r"ADK-CLI-[\w-]+_KILL_STARTED", body["content"]).group()
                        row_key = "claude/testing/other:AgentDesk-live" if fault == "foreign-session" else key
                        provider_turn(thread, original, early, body["content"])
                        session_rows.append(dict(
                            id="42", session_key=row_key, thread_channel_id=thread, resolved_thread_channel_id=thread,
                            provider="claude", agent_id="claude", instance_id=instance,
                            active_dispatch_id=None, status="turn_active",
                        ))
                        private.append(post(original, thread, notify, body["content"]))
                        return private[-1]
                    if method == "GET" and route == f"/channels/{thread}/messages/{original}":
                        return private[0]
                    if method == "GET" and route.startswith(f"/channels/{thread}/messages?after="):
                        if private and fault == "replaced-turn":
                            path = provider_home(root, "claude") / "projects/fixture" / f"native-{thread}.jsonl"
                            path.write_text(path.read_text().replace("tool-" + original, "replaced"))
                        after = int(route.split("after=", 1)[1].split("&")[0])
                        return [row for row in private if int(row["id"]) > after]
                    self.fail("unexpected thread operation")

                ctx.owned_threads._request = thread_api
                def get(path):
                    if path == "/api/health/detail":
                        return {"mailboxes":list(mailboxes.values())}
                    if path == "/api/dispatched-sessions?includeMerged=1":
                        return {"sessions":session_rows}
                    if path == f"/api/agents/{parent}/session-evidence":
                        return dict(agent_id="claude", channel_id=parent, provider="claude", session_key="parent",
                                    raw_provider_session_id="native-" + parent)
                    self.fail("unexpected observation route")
                ctx.get = get
                def fetch(channel, limit=50, after_id=None):
                    self.assertEqual(channel, parent)
                    return [r for r in reversed(public) if int(r["id"]) > int(after_id or 0)][:limit]
                ctx.discord = SimpleNamespace(fetch_messages=fetch)

                def run_cli(cmd, **opts):
                    self.assertEqual(cmd[:2], [str(ctx.binary), "--json"])
                    self.assertEqual((opts["cwd"], opts["env"], opts["stdin"]), (root, ctx.environment, subprocess.DEVNULL))
                    self.assertGreater(opts["timeout"], 0)
                    name, tail = cmd[2], cmd[3:]
                    val = lambda flag: tail[tail.index(flag) + 1]
                    mutations.append((name, list(tail)))
                    if name == "send-to-agent":
                        self.assertEqual((val("--from"), val("--to"), val("--channel-kind")), ("codex", "claude", "cc"))
                        self.assertNotIn("--no-prefix", tail)
                        want = val("--expect-reply")
                        self.assertIn(want, {"true", "false"})
                        if "--start-turn" in tail:
                            self.assertNotIn("--delivery-id", tail)
                            early = re.search(r"ADK-CLI-[\w-]+_STARTED", val("--message")).group()
                            provider_turn(parent, "13002", early, val("--message"))
                            reply = dict(ok=True, to_agent_id="claude", channel_id=parent, channel_kind="cc",
                                         turn_id=f"discord:{parent}:13002", status="started")
                        else:
                            mid = str(16000 + len(public))
                            contract = (
                                "📨 **회신 필수 계약**: 이 핸드오프는 회신을 요구합니다. 작업/검토를 마치면 결과·결론을 요청자 `codex`에게 반드시 회신하세요. "
                                '회신은 `agentdesk send-to-agent --from <self> --to codex --message "..." --expect-reply false` '
                                "로 보냅니다(현재 요청의 callback 정보·채널 규칙 우선)."
                                if want == "true" else
                                "📭 **회신 불필요 계약**: 이 핸드오프는 회신을 요구하지 않습니다. "
                                "별도 보고 없이 처리하세요(중대한 이슈를 발견한 경우에만 자율적으로 회신)."
                            )
                            text = f"[codex → claude 핸드오프]\n\n{val('--message')}\n\n──────────\n{contract}"
                            if fault != "missing-post" or want != "true":
                                public.append(post(mid, parent, notify if fault == "wrong-bot" else announce, text))
                            reply = dict(to_agent_id="claude", channel_id=parent, channel_kind="cc", bot="announce",
                                         prefixed=True, message_id=mid)
                    elif name == "send":
                        self.assertNotIn("--source", tail)
                        self.assertEqual((val("--target"), val("--bot")), (f"channel:{parent}", "notify"))
                        content = val("--content")
                        self.assertGreater(len(content), 2000)
                        lines = content.splitlines()
                        if fault == "reordered-long":
                            lines[:2] = reversed(lines[:2])
                        for idx in range(0, len(lines), 12):
                            public.append(post(16000 + len(public), parent, notify, "\n".join(lines[idx:idx+12])))
                        reply = dict(ok=True, channel_id=parent, target=f"channel:{parent}", bot="notify",
                                     message_id=public[-1]["id"], delivery="chunked")
                    else:
                        self.assertEqual([name, *tail], ["force-kill", "--session-key", key])
                        if fault != "not-settled":
                            session_rows[0]["status"] = "disconnected"
                            del mailboxes[thread]
                        if fault == "changed-terminal-row":
                            session_rows[0]["id"] = "43"
                        if fault == "tmux-only":
                            reply = dict(ok=True, queue_preserved=True, tmux_killed=True)
                        else:
                            reply = dict(ok=True, queue_preserved=True, tmux_killed=False,
                                         lifecycle_path="herdr-terminate", termination={"result": "retired"})
                    return subprocess.CompletedProcess(cmd, 0, json.dumps(reply).encode(), b"")

                admit = Mock(return_value=ctx)
                def simulate(context, **unused):
                    return cli_cell_smoke.run(context, driver=driver, timeout=1, runner=run_cli, quiet_s=0)
                with patch.dict(os.environ, {"AGENTDESK_E2E_ALLOW_DESTRUCTIVE":"1"}):
                    rc = cli_cell_smoke.main(args, driver, admit=admit, run=simulate)
                admit.assert_called_once_with(args, provider="claude", kind="cc")
                report = json.loads((root / "report.claude-herdr.json").read_text())["scenarios"][0]
                self.assertEqual(rc, int(bool(fault)), report)
                steps = report["steps"]
                self.assertEqual(set(steps), {"start-turn", "force-kill", "expect-true", "expect-false", "long-send"})
                self.assertEqual(steps["start-turn"]["status"], "pass", steps)
                self.assertEqual(steps["long-send"]["status"], "fail" if fault == "reordered-long" else "pass", steps)
                self.assertEqual(steps["expect-true"]["status"], "fail" if fault in {"wrong-bot","missing-post"} else "pass", steps)
                self.assertEqual(steps["expect-false"]["status"], "fail" if fault == "wrong-bot" else "pass", steps)
                kills = [args for name, args in mutations if name == "force-kill"]
                self.assertEqual(kills, [] if fault in {"foreign-session", "replaced-turn"} else [["--session-key", key]], steps)
                self.assertEqual(steps["force-kill"]["status"], "fail" if fault in {"foreign-session", "replaced-turn", "not-settled", "tmux-only", "changed-terminal-row"} else "pass", steps)
                if not fault:
                    self.assertEqual(steps["force-kill"]["observed"]["input_message_id"], original)
                    self.assertGreater(len(steps["long-send"]["observed"]["message_ids"]), 1)

    def test_supported_cells_cover_provider_runtime_matrix(self):
        self.assertEqual(
            set(driver.SUPPORTED_CELLS),
            {"claude-pipe", "claude-tui", "codex-pipe", "codex-tui", "claude-herdr", "codex-herdr"},
        )

    def test_cell_provider(self):
        self.assertEqual(driver.cell_provider("claude-pipe"), "claude")
        self.assertEqual(driver.cell_provider("claude-tui"), "claude")
        self.assertEqual(driver.cell_provider("codex-pipe"), "codex")
        self.assertEqual(driver.cell_provider("codex-tui"), "codex")

    def test_cell_runtime(self):
        self.assertEqual(driver.cell_runtime("claude-pipe"), "pipe")
        self.assertEqual(driver.cell_runtime("claude-tui"), "tui")
        self.assertEqual(driver.cell_runtime("codex-pipe"), "pipe")
        self.assertEqual(driver.cell_runtime("codex-tui"), "tui")

    def test_session_name_uses_cell_workspace(self):
        self.assertEqual(
            driver.cell_session_name("claude-pipe"),
            "AgentDesk-claude-adk-claude-pipe-e2e",
        )
        self.assertEqual(
            driver.cell_session_name("codex-tui"),
            "AgentDesk-codex-adk-codex-tui-e2e",
        )

    def test_default_agent_id(self):
        self.assertEqual(driver.cell_default_agent("claude-pipe"), "adk-claude-pipe-e2e")
        self.assertEqual(driver.cell_default_agent("codex-tui"), "adk-codex-tui-e2e")

    def test_channel_kind_matches_provider(self):
        self.assertEqual(driver.cell_channel_kind("claude-pipe"), "cc")
        self.assertEqual(driver.cell_channel_kind("claude-tui"), "cc")
        self.assertEqual(driver.cell_channel_kind("codex-pipe"), "cdx")
        self.assertEqual(driver.cell_channel_kind("codex-tui"), "cdx")

    def test_workspace_substring_safety(self):
        for cell in driver.SUPPORTED_CELLS:
            sub = driver.cell_workspace_substring(cell)
            self.assertTrue(sub.startswith("adk-"))
            self.assertIn("e2e", sub)
            # legacy adk-dash workspaces must never match a new cell substring.
            self.assertNotIn("dash", sub)

    def test_herdr_cells_keep_their_cell_named_workspace_tag(self):
        # claude-tui's agent move must not retarget the Herdr harness's path tag.
        self.assertEqual(driver.cell_workspace_substring("claude-herdr"), "adk-claude-herdr-e2e")
        self.assertEqual(driver.cell_workspace_substring("codex-herdr"), "adk-codex-herdr-e2e")


class ScenarioFilter(unittest.TestCase):
    def setUp(self):
        self.scenarios_dir = ROOT / "tests" / "e2e" / "tui_relay" / "scenarios"

    def test_claude_pipe_scenarios(self):
        scenarios = driver.load_scenarios(self.scenarios_dir, cell="claude-pipe")
        ids = {str(s.get("id")) for s in scenarios}
        # claude-pipe gets the basic + compact + restart scenarios but NOT
        # TUI-keystroke ones (E-4, E-10, E-12).
        self.assertNotIn("E-1", ids)
        self.assertIn("E-6", ids)
        self.assertIn("E-13", ids)
        self.assertNotIn("E-8", ids)
        self.assertIn("E-18", ids)
        self.assertNotIn("E-20", ids)
        self.assertIn("E-22", ids)
        self.assertNotIn("E-23", ids)
        self.assertIn("E-24", ids)
        self.assertNotIn("E-4", ids)
        self.assertNotIn("E-10", ids)
        self.assertNotIn("E-12", ids)
        # codex-only scenario excluded
        self.assertNotIn("E-7", ids)

    def test_claude_tui_scenarios(self):
        scenarios = driver.load_scenarios(self.scenarios_dir, cell="claude-tui")
        ids = {str(s.get("id")) for s in scenarios}
        self.assertNotIn("E-1", ids)
        self.assertIn("E-18", ids)
        self.assertNotIn("E-19", ids)
        self.assertNotIn("E-20", ids)
        self.assertIn("E-22", ids)
        self.assertNotIn("E-23", ids)
        self.assertNotIn("E-13", ids)
        self.assertNotIn("E-7", ids)

    def test_interrupted_tool_result_live_selection_preserves_synthetic_observation(self):
        draft = (self.scenarios_dir / "drafts" / "8322-interrupted-tool-result.md").read_text(encoding="utf-8")
        observed = next(line for line in draft.splitlines() if "SealOutcome::Conflict" in line)
        self.assertTrue("900000000000008322" in observed, "draft observation does not cite the synthetic channel")
        self.assertIn("09:54 KST", draft)
        self.assertIn("WriterAlarm::SchemaBlocked", observed)
        ids = {str(s.get("id")) for s in driver.load_scenarios(self.scenarios_dir, cell="claude-tui")}
        self.assertNotIn("E-8322", ids)
        scenarios = [s for s in driver.load_scenarios(self.scenarios_dir, cell="claude-herdr")
                     if s["id"] == "E-8322"]
        self.assertEqual(len(scenarios), 1)
        scenario, = scenarios
        self.assertEqual(driver.validate_scenario_filter("E-8322", self.scenarios_dir), {"E-8322"})
        self.assertEqual(driver.scenario_agent_mode(scenario), "real_live")
        self.assertEqual(driver.scenario_coverage_class(scenario), "live")
        self.assertEqual(scenario["cells"], ["claude-herdr"])
        self.assertIs(scenario["explicit_only"], True)
        self.assertIs(scenario["destructive"], True)
        self.assertEqual(scenario["isolation"], "required")
        self.assertEqual(sum("kill_tui_process" in step for step in scenario["steps"]), 1)

    def test_retired_tmux_scenarios_are_archived_but_cannot_be_selected(self):
        retired = {"E-4", "E-10", "E-12", "E-14", "E-16", "E-21", "E-25", "E-30", "E-64", "E-68"}
        archived = {driver.yaml.safe_load(path.read_text())["id"]
                    for path in (self.scenarios_dir / "retired").glob("*.yaml")}
        self.assertLessEqual(retired, archived)
        for cell in driver.SUPPORTED_CELLS:
            ids = {s["id"] for s in driver.load_scenarios(self.scenarios_dir, cell=cell)}
            self.assertTrue(retired.isdisjoint(ids))
        with self.assertRaisesRegex(ValueError, "unknown scenario"):
            driver.validate_scenario_filter(",".join(sorted(retired)), self.scenarios_dir)

    def test_common_delivery_scenarios_are_selected_only_on_herdr(self):
        expected = {"E-1", "E-2", "E-3", "E-5", "E-8", "E-15"}
        for cell in driver.SUPPORTED_CELLS:
            ids = {s["id"] for s in driver.load_scenarios(self.scenarios_dir, cell=cell)}
            self.assertEqual(ids & expected, expected if cell.endswith("-herdr") else set())

    def test_all_scenario_cells_are_supported(self):
        paths = sorted(self.scenarios_dir.glob("*.yaml"))
        self.assertTrue(paths)
        for path in paths:
            with self.subTest(path=path.name):
                scenario = driver.yaml.safe_load(path.read_text(encoding="utf-8"))
                self.assertLessEqual(set(scenario["cells"]), set(driver.SUPPORTED_CELLS))

    def test_codex_pipe_scenarios(self):
        scenarios = driver.load_scenarios(self.scenarios_dir, cell="codex-pipe")
        ids = {str(s.get("id")) for s in scenarios}
        self.assertIn("E-7", ids)
        self.assertIn("E-18", ids)
        self.assertNotIn("E-20", ids)
        self.assertNotIn("E-22", ids)
        self.assertNotIn("E-23", ids)
        self.assertNotIn("E-13", ids)
        self.assertNotIn("E-6", ids)
        self.assertNotIn("E-4", ids)

    def test_codex_tui_scenarios(self):
        scenarios = driver.load_scenarios(self.scenarios_dir, cell="codex-tui")
        ids = {str(s.get("id")) for s in scenarios}
        self.assertIn("E-7", ids)
        # #3797: E-17 is now an orchestrator-owned restart-guard scenario
        # (cells: []), so the single-cell codex-tui driver no longer loads it
        # — same convention as the E-11 cross-channel scenario.
        self.assertNotIn("E-17", ids)
        self.assertNotIn("E-11", ids)
        self.assertIn("E-18", ids)
        self.assertNotIn("E-19", ids)
        self.assertNotIn("E-20", ids)
        self.assertNotIn("E-22", ids)
        self.assertNotIn("E-23", ids)
        e18 = next(s for s in scenarios if s.get("id") == "E-18")
        self.assertNotIn("skip_reason", e18)
        self.assertIn("acceptance_criteria", e18)

    def test_e18_is_unskipped_and_uses_provider_hold_fixture(self):
        for cell in {"claude-pipe", "claude-tui", "codex-pipe", "codex-tui"}:
            scenarios = driver.load_scenarios(self.scenarios_dir, cell=cell)
            e18 = next(s for s in scenarios if s.get("id") == "E-18")
            self.assertNotIn("skip_reason", e18)
            hold_steps = [
                step["send_provider_hold_prompt"]
                for step in e18["steps"]
                if "send_provider_hold_prompt" in step
            ]
            self.assertEqual(len(hold_steps), 1)
            self.assertEqual(hold_steps[0]["ok_marker"], "[E2E:E18:OK]")
            self.assertEqual(hold_steps[0]["late_marker"], "[E2E:E18:LATE]")
            wait_steps = [
                step["wait_for_provider_hold_state"]
                for step in e18["steps"]
                if "wait_for_provider_hold_state" in step
            ]
            self.assertEqual(len(wait_steps), 1)
            self.assertEqual(wait_steps[0]["ok_marker"], "[E2E:E18:OK]")
            self.assertEqual(wait_steps[0]["late_marker"], "[E2E:E18:LATE]")
            health_steps = [
                step["assert_health"] for step in e18["steps"] if "assert_health" in step
            ]
            self.assertEqual(health_steps[0]["global_active_max"], 0)
            self.assertEqual(health_steps[0]["global_finalizing_max"], 0)
            assertion_kinds = {
                next(iter(assertion.keys())) for assertion in e18["assertions"]
            }
            self.assertNotIn("relay_latency_within", assertion_kinds)
            self.assertIn(
                {"raw_message_count_between_markers": {"min": 0, "max": 36}},
                e18["assertions"],
            )
            self.assertIn(
                {"provider_hold_marker_seen": "[E2E:E18:OK]"},
                e18["assertions"],
            )
            self.assertIn(
                {
                    "marker_absent": {
                        "marker": "[E2E:E18:LATE]",
                        "surface": "relay",
                    }
                },
                e18["assertions"],
            )

    def test_e8_health_assertion_waits_for_restart_finalizing_drain(self):
        expected_e8_cells = {"claude-herdr", "codex-herdr"}
        for cell in driver.SUPPORTED_CELLS:
            scenarios = driver.load_scenarios(self.scenarios_dir, cell=cell)
            ids = {str(s.get("id")) for s in scenarios}
            if cell not in expected_e8_cells:
                self.assertNotIn("E-8", ids)
                continue
            self.assertIn("E-8", ids)
            e8 = next(s for s in scenarios if s.get("id") == "E-8")
            health_steps = [
                step["assert_health"] for step in e8["steps"] if "assert_health" in step
            ]
            self.assertEqual(len(health_steps), 1)
            self.assertGreaterEqual(health_steps[0]["timeout_s"], 30)
            self.assertLessEqual(health_steps[0]["poll_interval_s"], 2)
            self.assertEqual(health_steps[0]["global_active_max"], 0)
            self.assertEqual(health_steps[0]["global_finalizing_max"], 0)

    def test_e19_session_continuity_scope_is_herdr(self):
        for cell in driver.SUPPORTED_CELLS:
            scenarios = driver.load_scenarios(self.scenarios_dir, cell=cell)
            ids = {str(s.get("id")) for s in scenarios}
            if cell in {"claude-herdr", "codex-herdr"}:
                self.assertIn("E-19", ids)
                e19 = next(s for s in scenarios if s.get("id") == "E-19")
                prompt_text = "\n".join(
                    str(step.get("send_prompt", ""))
                    for step in e19["steps"]
                    if "send_prompt" in step
                )
                self.assertIn("E19_SECRET_ALPHA_5AF3C2", prompt_text)
                self.assertIn(
                    {"text_present": "[E2E:E19:POST] E19_SECRET_ALPHA_5AF3C2"},
                    e19["assertions"],
                )
                health_steps = [
                    step["assert_health"]
                    for step in e19["steps"]
                    if "assert_health" in step
                ]
                self.assertEqual(len(health_steps), 1)
                self.assertGreaterEqual(health_steps[0]["timeout_s"], 60)
                self.assertLessEqual(health_steps[0]["poll_interval_s"], 2)
                self.assertEqual(health_steps[0]["global_active_max"], 0)
                self.assertEqual(health_steps[0]["global_finalizing_max"], 0)
            else:
                self.assertNotIn("E-19", ids)

    def test_e22_tool_use_text_completeness_scope_is_claude_relay_backed(self):
        for cell in driver.SUPPORTED_CELLS:
            scenarios = driver.load_scenarios(self.scenarios_dir, cell=cell)
            ids = {str(s.get("id")) for s in scenarios}
            if cell not in {"claude-pipe", "claude-tui", "claude-herdr"}:
                self.assertNotIn("E-22", ids)
                continue
            e22 = next(s for s in scenarios if s.get("id") == "E-22")
            self.assertIn("acceptance_criteria", e22)
            self.assertNotIn("skip_reason", e22)
            wait_steps = [
                step["wait_for_provider_hold_state"]
                for step in e22["steps"]
                if "wait_for_provider_hold_state" in step
            ]
            self.assertEqual(len(wait_steps), 1)
            self.assertEqual(wait_steps[0]["ok_marker"], "[E2E:E22:PRE]")
            self.assertEqual(wait_steps[0]["late_marker"], "[E2E:E22:HEAD]")
            self.assertIn({"provider_hold_marker_seen": "[E2E:E22:PRE]"}, e22["assertions"])
            self.assertIn(
                {
                    "completion_per_turn": {
                        "marker": "[E2E:E22:TAIL]",
                        "exact": 1,
                    }
                },
                e22["assertions"],
            )

    def test_e23_premature_completion_guard_covers_claude_tool_capable_cells(self):
        for cell in driver.SUPPORTED_CELLS:
            scenarios = driver.load_scenarios(self.scenarios_dir, cell=cell)
            ids = {str(s.get("id")) for s in scenarios}
            if cell != "claude-herdr":
                self.assertNotIn("E-23", ids)
                continue
            e23 = next(s for s in scenarios if s.get("id") == "E-23")
            self.assertIn("acceptance_criteria", e23)
            self.assertNotIn("skip_reason", e23)
            self.assertIn(
                {
                    "completion_per_turn": {
                        "marker": "[E2E:E23:BODY-END]",
                        "exact": 1,
                    }
                },
                e23["assertions"],
            )

    def test_e52_bulk_turns_require_the_three_provider_replies_on_herdr(self):
        for cell in driver.SUPPORTED_CELLS:
            rows = [s for s in driver.load_scenarios(self.scenarios_dir, cell=cell) if s["id"] == "E-52"]
            if cell not in {"claude-herdr", "codex-herdr"}:
                self.assertEqual(rows, [])
                continue
            scenario, = rows
            self.assertEqual(sum("send_discord_prompt" in step for step in scenario["steps"]), 3)
            self.assertEqual([step["relay_author"] for step in scenario["steps"]
                              if "wait_for_discord_text" in step], ["provider"] * 3)
            self.assertEqual(sum("completion_per_turn" in spec for spec in scenario["assertions"]), 3)

    def test_e24_croncreate_fixture_scope_and_contract(self):
        for cell in driver.SUPPORTED_CELLS:
            scenarios = driver.load_scenarios(self.scenarios_dir, cell=cell)
            ids = {str(s.get("id")) for s in scenarios}
            if cell == "claude-pipe":
                self.assertIn("E-24", ids)
                e24 = next(s for s in scenarios if s.get("id") == "E-24")
                self.assertEqual(e24.get("execution"), "fixture")
                self.assertEqual(e24.get("coverage_class"), "fixture")
                self.assertIn(
                    {
                        "fixture_task_notification": {
                            "kind": "Background",
                            "source": "CronCreate",
                            "status": "completed",
                        }
                    },
                    e24["assertions"],
                )
                self.assertTrue(driver.is_local_fixture_scenario(e24))
            else:
                self.assertNotIn("E-24", ids)

    def test_known_gap_rows_are_machine_readable_and_non_live(self):
        expected = {
            "E-26": {"claude-pipe"},
            "E-27": {"codex-herdr"},
            "E-28": {"codex-herdr"},
        }
        for cell in driver.SUPPORTED_CELLS:
            scenarios = driver.load_scenarios(self.scenarios_dir, cell=cell)
            by_id = {str(s.get("id")): s for s in scenarios}
            for scenario_id, cells in expected.items():
                if cell in cells:
                    scenario = by_id[scenario_id]
                    self.assertEqual(
                        scenario.get("coverage_class"),
                        "unsupported-known-gap",
                    )
                    self.assertIn("skip_reason", scenario)
                    self.assertIn("acceptance_criteria", scenario)
                else:
                    self.assertNotIn(scenario_id, by_id)

    def test_codex_herdr_documented_gaps_never_touch_live_boundaries(self):
        from argparse import Namespace
        from unittest.mock import Mock, patch
        args = Namespace(cell="codex-herdr", channel_id="41", dry_run=False)
        for scenario in driver.load_scenarios(self.scenarios_dir, cell=args.cell):
            if scenario["id"] not in {"E-27", "E-28"}:
                continue
            client = Mock()
            with patch.object(driver.herdr, "observe", side_effect=AssertionError("live preflight")):
                result = driver.run_scenario(scenario, args=args, client=client, run_id="gap")
            self.assertEqual(result["status"], "skipped")
            self.assertTrue(result["acceptance_criteria"])
            self.assertFalse(result["real_provider_contacted"])
            self.assertEqual(client.mock_calls, [])

    def test_e11_excluded_everywhere(self):
        for cell in driver.SUPPORTED_CELLS:
            scenarios = driver.load_scenarios(self.scenarios_dir, cell=cell)
            ids = {str(s.get("id")) for s in scenarios}
            self.assertNotIn(
                "E-11",
                ids,
                f"E-11 (cross-cell concurrency) should be excluded from cell {cell}",
            )

    def test_e9_restart_waits_for_deterministic_end_marker(self):
        scenarios = driver.load_scenarios(self.scenarios_dir, cell="codex-herdr")
        e9 = next(s for s in scenarios if s.get("id") == "E-9")
        prompt = e9["steps"][0]["send_prompt"]
        waits = [
            step["wait_for_discord_text"]
            for step in e9["steps"]
            if "wait_for_discord_text" in step
        ]

        self.assertIn("[E2E:E9:STREAM_OK]", prompt)
        self.assertIn("[E2E:E9:END]", prompt)
        self.assertEqual(waits, ["[E2E:E9:STREAM_OK]", "[E2E:E9:END]"])
        self.assertNotIn("E-9", waits)
        self.assertIn({"text_present": "[E2E:E9:END]"}, e9["assertions"])

    def test_no_legacy_adk_dash_residue_in_scenarios(self):
        """Scenarios must not embed the legacy `adk-dash` reverify substring.

        New session names are AgentDesk-{provider}-{worker agent}, so any
        kill_pane / destructive guard that reverifies against `adk-dash`
        would fail closed under the cell driver.
        """
        for path in sorted(self.scenarios_dir.glob("*.yaml")):
            text = path.read_text(encoding="utf-8")
            self.assertNotIn(
                "adk-dash",
                text,
                f"{path.name} still references legacy adk-dash workspace",
            )


class E64LocalControl(unittest.TestCase):
    def scenario(self):
        path = next((ROOT / "tests/e2e/tui_relay/scenarios/retired").glob("E-64-*.yaml"))
        return driver.yaml.safe_load(path.read_text())

    def test_local_command_is_readonly_and_registered(self):
        import re
        scenario = self.scenario()
        sequences = [step["send_keys_sequence"] for step in scenario["steps"] if "send_keys_sequence" in step]
        self.assertEqual(len(sequences), 1)
        commands = [key for key in sequences[0]["keys"] if key.startswith("/")]
        self.assertEqual(len(commands), 1)
        command = commands[0].split()[0]
        self.assertNotIn(command, {"/model", "/effort", "/fast", "/config", "/settings",
                                   "/permissions", "/compact", "/clear", "/reset", "/new"})
        self.assertEqual(commands, ["/context"])
        registry = (ROOT / "src/services/tui_prompt_control.rs").read_text()
        local = re.search(r"const LOCAL_ONLY_SLASH_COMMANDS:[^=]+=(.*?);", registry, re.S)
        self.assertIsNotNone(local)
        self.assertIn(f'"{command}"', local.group(1))
        self.assertFalse(sequences[0]["mark_prompt_sent"])

    def test_followup_keeps_deadline_and_exactly_once_checks(self):
        scenario = self.scenario()
        steps = scenario["steps"]
        control = next(i for i, step in enumerate(steps) if "send_keys_sequence" in step)
        probe = next(i for i, step in enumerate(steps) if "PROBE]" in step.get("send_discord_prompt", ""))
        self.assertLess(control, probe)
        self.assertEqual(steps[probe]["post_send_sleep_s"], 0)
        wait = steps[probe + 1]
        self.assertEqual((wait["relay_author"], wait["timeout_s"]), ("provider", 55))
        marker = wait["wait_for_discord_text"]
        self.assertIn({"provider_text_present": marker}, scenario["assertions"])
        self.assertIn({"no_duplicate_marker": marker}, scenario["assertions"])
        self.assertTrue(any(spec.get("chrome_count", {}).get("exact") == 0 for spec in scenario["assertions"]))
        self.assertEqual(steps[-1]["assert_health"]["global_active_max"], 0)
        self.assertEqual(steps[-1]["assert_health"]["global_finalizing_max"], 0)


class HerdrDialogKeys(unittest.TestCase):
    def test_space_and_escape_are_keys_and_existing_names_keep_meaning(self):
        for key, expected in (("Space", "space"), ("Esc", "esc"), ("Escape", "esc"), ("C-m", "enter")):
            with self.subTest(key=key):
                self.assertEqual(driver.herdr.key_argv("pane", key, herdr_bin="herdr"),
                                 ["herdr", "pane", "send-keys", "pane", expected])
        self.assertEqual(driver.herdr.key_argv("pane", " ", herdr_bin="herdr"),
                         ["herdr", "pane", "send-text", "pane", " "])

    def test_unsupported_key_refuses_before_any_input(self):
        import json
        from argparse import Namespace
        from unittest.mock import Mock
        run = Mock(return_value=Namespace(stdout=json.dumps({"result": {"panes": [
            {"pane_id": "pane", "agent": "claude", "cwd": "/workspaces/cell"}]}})))
        with self.assertRaisesRegex(driver.assertions.AssertionError, "has no Herdr mapping"):
            driver.herdr.send_key_sequence(["/context", "Down"], agent_workspace="cell", agent="claude",
                                           herdr_bin="herdr", run=run)
        self.assertEqual([call.args[0] for call in run.call_args_list], [["herdr", "pane", "list"]])


if __name__ == "__main__":
    unittest.main()


class HerdrCells(unittest.TestCase):
    def test_resolution_and_no_tmux_session(self):
        for provider in ('claude', 'codex'):
            cell = provider + '-herdr'
            self.assertEqual(driver.cell_provider(cell), provider)
            self.assertEqual(driver.cell_runtime(cell), 'herdr')
            self.assertEqual(driver.cell_default_agent(cell), f'adk-{provider}-tui-e2e')
            with self.assertRaisesRegex(ValueError, 'no tmux'):
                driver.cell_session_name(cell)

    def test_required_scenarios(self):
        for cell in ('claude-herdr', 'codex-herdr'):
            ids = {s['id'] for s in driver.load_scenarios(ROOT / 'tests/e2e/tui_relay/scenarios', cell=cell)}
            self.assertTrue({'E-1', 'E-2', 'E-3', 'E-15', 'E-18', 'E-19', 'E-35', 'E-36'} <= ids)
            self.assertIn('E-50' if cell == 'claude-herdr' else 'E-51', ids)
            self.assertTrue({'E-4', 'E-10', 'E-14', 'E-21', 'E-31'}.isdisjoint(ids))

    def test_all_herdr_dry_runs_never_touch_tmux_network_or_runtime(self):
        from unittest.mock import patch
        import io
        from contextlib import redirect_stdout
        class Forbidden:
            def __getattr__(self, name):
                raise AssertionError('forbidden side effect: ' + name)
        for cell in ('claude-herdr', 'codex-herdr'):
            with patch.object(driver.sys, 'argv', ['driver', '--cell', cell, '--channel-id', '41', '--base-url', 'http://unused.test', '--dry-run']):
                args = driver.parse_args()
            args.reset_before_each = True
            args.hard_reset_session_each = True
            for scenario in driver.load_scenarios(ROOT / 'tests/e2e/tui_relay/scenarios', cell=cell):
                with self.subTest(cell=cell, scenario=scenario['id']), \
                     patch.object(driver, 'tmux', Forbidden()), \
                     patch.object(driver.urllib.request, 'urlopen', side_effect=AssertionError('network')), \
                     patch.object(driver.subprocess, 'run', side_effect=AssertionError('process')), \
                     patch.object(driver, 'reset_channel_state', side_effect=AssertionError('reset')), \
                     patch.object(driver, 'hard_reset_provider_session', side_effect=AssertionError('kill')), \
                     redirect_stdout(io.StringIO()) as output:
                    result = driver.run_scenario(scenario, args=args, client=Forbidden(), run_id='dry')
                self.assertFalse(result['real_provider_contacted'])
                if scenario.get("skip_reason"):
                    self.assertEqual(result['status'], 'skipped')
                    self.assertEqual(result['reason'], str(scenario['skip_reason']))
                else:
                    self.assertEqual(result['status'], 'dry_run')
                    self.assertIn('planned', output.getvalue())
                self.assertFalse(any(a.get('passed') for a in result['assertions']))

    def test_filter_id_the_cell_does_not_run_is_refused(self):
        import io, tempfile
        from contextlib import redirect_stderr, redirect_stdout
        from unittest.mock import patch
        for extra in ([], ['--dry-run']):
            with tempfile.TemporaryDirectory() as out, self.subTest(extra=extra), \
                 patch.object(driver.sys, 'argv', ['driver', '--cell', 'codex-herdr', '--channel-id', '41', '--base-url',
                              'http://unused.test', '--scenarios', str(ROOT / 'tests/e2e/tui_relay/scenarios'), '--filter', 'E-1,E-54',
                              '--required-coverage-class', 'live', '--output', out, *extra]), \
                 patch.object(driver.discord, 'DiscordClient', side_effect=AssertionError('client')), \
                 redirect_stdout(io.StringIO()), redirect_stderr(io.StringIO()) as err:
                self.assertEqual(driver.main(), 2)
                self.assertIn('not applicable to codex-herdr: E-54', err.getvalue())

    def run_herdr_restart(self, after_incarnation):
        from unittest.mock import Mock, patch
        from argparse import Namespace
        import json
        scenario = next(s for s in driver.load_scenarios(ROOT / 'tests/e2e/tui_relay/scenarios', cell='claude-herdr') if s['id'] == 'E-19')
        before = {'channel': '41', 'provider': 'claude', 'state': 'bound', 'nonce': 'same',
                  'pane': 'provider_running', 'pane_id': 'pane-before', 'launch_evidence': 'recorded', 'input_hold': None}
        health = {'status': 'healthy', 'fully_recovered': True, 'degraded_reasons': [], 'mailboxes': [{'provider': 'claude', 'channel_id': '41', 'agent_turn_status': 'idle',
                  'has_cancel_token': False, 'queue_depth': 0, 'queue_holds_input': False}],
                  'herdr': {'admission': 'open', 'restart_required': False,
                  'configured_channels': ['41'], 'endpoints': {'test': {'local': True}}, 'input_holds': 0,
                  'reconnect': dict(channels=1, published=1, withheld=0, unknown=0, pending=0)}}
        args = Namespace(cell='claude-herdr', channel_id='41', base_url='http://127.0.0.1:8797', dry_run=False,
                         hard_reset_session_each=False, reset_before_each=False, allow_destructive=True,
                         restart_script=None, restart_target_override='dev', herdr_isolated_server=True,
                         herdr_endpoint='test', herdr_status_bin='/test/agentdesk', final_refetches=1)
        rows, kicked = [], []
        client = Mock()
        client.send_control.return_value = {'id': '100'}
        def wait(channel, **kwargs):
            marker = '[E2E:E19:PRE]' if not rows else '[E2E:E19:POST] E19_SECRET_ALPHA_5AF3C2'
            row = {'id': str(102 + len(rows)), 'content': marker, 'author': {'id': '42', 'bot': True}}
            rows.append(row)
            return row, list(rows)
        def process(command, **kwargs):
            kicked.extend(command[:1] if command[0] == 'launchctl' else [])
            return Namespace(returncode=0, stdout=json.dumps({'executions': [before], 'other_input_holds': []}))
        def read(base, path, **kwargs):
            return 200, {**health, 'boot_incarnation': after_incarnation if kicked else 'boot-before'}
        client.wait_for_message.side_effect = wait
        client.fetch_messages.side_effect = lambda *a, **k: list(rows)
        clock = iter(range(0, 10_000, 30))
        with patch.object(driver, 'tmux', None), patch.object(driver, '_read_api_json', side_effect=read) as get, \
             patch.object(driver.herdr.subprocess, 'run', side_effect=process) as run, \
             patch.object(driver.herdr.time, 'monotonic', side_effect=lambda: next(clock)), \
             patch.object(driver.herdr.time, 'sleep'), patch.dict('os.environ', {'AGENTDESK_E2E_ALLOW_DESTRUCTIVE': '1'}):
            result = driver.run_scenario(scenario, args=args, client=client, run_id='restart')
        return result, run, get

    def test_restart_uses_readonly_row_nonce_without_tmux(self):
        result, run, get = self.run_herdr_restart('boot-after')
        self.assertEqual(result['status'], 'pass', result)
        calls = [c.args[0][:2] for c in run.call_args_list]
        self.assertEqual(calls.count(["launchctl", "kickstart"]), 1)
        boundary = calls.index(["launchctl", "kickstart"])
        self.assertTrue(calls[:boundary] and calls[boundary + 1:])
        self.assertEqual({tuple(call) for call in calls[:boundary] + calls[boundary + 1:]},
                         {("/test/agentdesk", "herdr")})
        self.assertTrue(all(c.args[1] in {"/api/health", "/api/health/detail"} for c in get.call_args_list))
        self.assertEqual(result['herdr_restart_continuity']['before']['row']['pane_id'], 'pane-before')
        self.assertEqual(result['herdr_restart_continuity']['after']['row']['nonce'], 'same')
        self.assertEqual(result['post_scenario_idle']['status'], 'idle')
        self.assertEqual(result['restart_incarnations'],
                         [{'target': 'dev', 'before': 'boot-before', 'after': 'boot-after'}])
        self.assertNotIn('server_incarnation_changed', {item['check'] for item in result['not_applicable']})

    def test_herdr_restart_fails_when_boot_incarnation_does_not_change(self):
        for after in ('boot-before', None):
            with self.subTest(after=after):
                result, run, _ = self.run_herdr_restart(after)
                self.assertEqual(result['status'], 'fail', result)
                self.assertRegex(result['reason'], 'restart not observed|no boot.incarnation')
                self.assertNotIn('restart_incarnations', result)
                self.assertEqual(sum(c.args[0][0] == 'launchctl' for c in run.call_args_list), 1)

    def test_e20_concurrent_http_requests_markers_and_idle(self):
        from argparse import Namespace
        from threading import Barrier
        from unittest.mock import Mock, patch
        cell = "codex-herdr"
        scenario = next(s for s in driver.load_scenarios(ROOT / 'tests/e2e/tui_relay/scenarios', cell=cell)
                        if s["id"] == "E-20")
        args = Namespace(cell=cell, channel_id="41", base_url="http://unused.test", dry_run=False,
                         hard_reset_session_each=False, reset_before_each=False, allow_destructive=False,
                         final_refetches=1)
        actor = driver.assertions.provider_bot_id("codex")
        replies = [{"id": str(index), "content": f"[E2E:E20:{label}]",
                    "author": {"id": actor, "bot": True}}
                   for index, label in ((102, "A"), (103, "B"))]
        for idle in ({"status": "idle"}, None):
            client = Mock(handoff_from_agent="from", handoff_to_agent="to")
            client.send_control.return_value = {"id": "100"}
            client.fetch_messages.return_value = replies
            client.wait_for_message.side_effect = lambda channel, **kw: (
                next(r for r in replies if kw["predicate"](r)), replies)
            rendezvous = Barrier(2)
            def send(channel, body, channel_kind):
                self.assertEqual((channel, channel_kind), ("41", "cdx"))
                rendezvous.wait(timeout=2)
                return {"id": "input-a" if ":A]" in body else "input-b"}
            client.send_prompt.side_effect = send
            with patch.object(driver.herdr, "observe", return_value={"herdr": {}}), \
                 patch.object(driver.herdr.time, "sleep"), \
                 patch.object(driver, "_target_mailbox_idle_snapshot", return_value=idle):
                result = driver.run_scenario(scenario, args=args, client=client, run_id="e20")
            client.send.assert_not_called()
            self.assertEqual(client.send_prompt.call_count, 2)
            self.assertEqual(result["status"], "pass" if idle else "fail", result)
            self.assertEqual([row["message_id"] for row in result["concurrent_prompt_batches"][0]],
                             ["input-a", "input-b"])

    def run_herdr_e36(self, author):
        from unittest.mock import Mock, patch
        from argparse import Namespace
        scenario = next(s for s in driver.load_scenarios(ROOT / 'tests/e2e/tui_relay/scenarios', cell='claude-herdr') if s['id'] == 'E-36')
        args = Namespace(cell='claude-herdr', channel_id='41', base_url='http://unused.test', dry_run=False,
                         hard_reset_session_each=False, reset_before_each=False, allow_destructive=False,
                         phase_deadline_s=3540, final_refetches=1)
        rows, sent = [], []
        client = Mock()
        client.send_control.return_value = {'id': '100'}
        def add(marker):
            row = {'id': str(102 + len(rows)), 'content': driver.wait_timeout.expand_markers(marker, 'phase'),
                   'author': {'id': author, 'bot': True}}
            rows.append(row)
        def send(channel, prompt):
            step = scenario['steps'][len(sent)]
            sent.append(prompt)
            if step['request_key'] == 'QB':
                add(scenario['steps'][-2]['body_marker'])
            add(step.get('hold_marker', step['body_marker']))
            return {'id': '101'}
        client.send.side_effect = send
        client.wait_for_message.side_effect = lambda channel, **k: (next((r for r in rows if k['predicate'](r)), None), list(rows))
        client.fetch_messages.side_effect = lambda *a, **k: list(rows)
        with patch.object(driver, 'tmux', None), patch.object(driver.herdr, 'observe', return_value={'herdr': {}}), \
             patch.object(driver.normal_intake_evidence, 'validate', side_effect=AssertionError('legacy intake')):
            result = driver.run_scenario(scenario, args=args, client=client, run_id='phase')
        return result, client

    def test_e36_notify_bot_body_never_completes_a_herdr_request(self):
        result, client = self.run_herdr_e36('1481946848290000000')
        self.assertEqual(result['status'], 'fail', result)
        self.assertIn(f'Herdr Discord marker timeout: [E2E:E36:{driver.wait_timeout.marker_identity("phase")}:S01]', result['reason'])
        self.assertEqual(client.send.call_count, 1)

    def test_e36_executes_twelve_normal_discord_prompts_without_legacy_evidence(self):
        result, client = self.run_herdr_e36(driver.assertions.provider_bot_id('claude'))
        self.assertEqual(result['status'], 'not_applicable', result)
        self.assertEqual(client.send.call_count, 12)
        client.send_prompt.assert_not_called()
        self.assertEqual(result['e36_acceptance']['native_intake_queue_join'], 'not_applicable')
