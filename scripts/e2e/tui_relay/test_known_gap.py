from argparse import Namespace
import json
from pathlib import Path
import sys
import unittest
from unittest.mock import Mock, patch

import yaml

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import run_tui_relay as driver
from tui_relay import assertions, known_gap as gap

RUN = "offline-c5"


class HerdrExpectedFailure(unittest.TestCase):
    def test_gap_and_unexpected_pass_never_become_pass(self):
        from tui_relay import known_gap as gaps
        for passed, status, label in [(False, 'known_gap', 'KNOWN_GAP'), (True, 'unexpected_pass', 'UNEXPECTED_PASS')]:
            result = {'reason': 'original observation'}
            gaps.apply_herdr_result(result, gaps.herdr_profile('E-54-C', 'claude-herdr'), passed=passed)
            self.assertEqual(result['status'], status)
            self.assertEqual(result['known_gaps'][0]['classification'], label)
            self.assertEqual(result['known_gaps'][0]['observed_reason'], 'original observation')

    def execute(self, scenario, *, cell='claude-herdr', cancel_error=None, missing=None, preflight_error=None):
        from unittest.mock import patch, Mock
        from argparse import Namespace
        import run_tui_relay as driver
        from tui_relay import herdr
        rows = []
        client = Mock(base_url='http://unused.test')
        client.send_control.return_value = {'id': '100'}
        client.send.return_value = {'id': '101'}
        def wait(channel, **kwargs):
            marker = 'OK' if not rows else 'NEXT'
            row = {'id': str(102 + len(rows)), 'content': marker, 'author': {'id': '42', 'bot': True}}
            rows.append(row)
            return (row if marker != missing and kwargs['predicate'](row) else None), list(rows)
        client.wait_for_message.side_effect = wait
        client.fetch_messages.side_effect = lambda *a, **kw: list(rows)
        args = Namespace(cell=cell, channel_id='41', base_url='http://unused.test', dry_run=False,
                         reset_before_each=True, allow_destructive=True,
                         phase_deadline_s=None, final_refetches=1, herdr_endpoint='local')
        full = {'id': 'E-18', 'agent_mode': 'real_live', 'coverage_class': 'live', 'steps': [], 'assertions': [], **scenario}
        with patch.object(driver, 'reset_channel_state', side_effect=AssertionError('reset')), \
             patch.object(herdr, 'observe', side_effect=preflight_error, return_value={'herdr': {}}), \
             patch.object(herdr.time, 'sleep'), patch.object(driver, 'cancel_turn', side_effect=cancel_error) as cancel, \
             patch.dict('os.environ', {'AGENTDESK_E2E_ALLOW_DESTRUCTIVE': '1'}):
            result = driver.run_scenario(full, args=args, client=client, run_id='test')
        return result, cancel, client

    def test_stop_and_forced_termination_errors_are_not_skipped_or_hidden(self):
        from tui_relay import assertions
        result, cancel, client = self.execute({'id': 'E-18', 'steps': [
            {'send_prompt': 'OK'}, {'wait_for_discord_text': 'OK'}, {'cancel_turn': {'force': True}}]},
            cancel_error=assertions.AssertionError('unsupported Herdr cancellation'))
        self.assertEqual(result['status'], 'fail')
        cancel.assert_called_once()
        client.send.assert_called_once()

    def test_codex_herdr_followup_pass_is_pass_after_closed_gap(self):
        from unittest.mock import patch
        from tui_relay import herdr
        with patch.object(herdr, 'validate_warm_turn_lineage'):
            result, _, _ = self.execute({'id': 'E-51', 'steps': [{'send_prompt': 'OK'}, {'wait_for_discord_text': 'OK'},
                                                                {'send_prompt': 'NEXT'}, {'wait_for_discord_text': 'NEXT'}]},
                                        cell='codex-herdr')
        self.assertEqual((result['status'], result['reason']), ('pass', None))
        self.assertNotIn('known_gaps', result)

    def test_preflight_failure_is_not_a_known_gap(self):
        from tui_relay import assertions
        result, cancel, client = self.execute({'steps': [{'cancel_turn': {}}]},
                                              preflight_error=assertions.AssertionError('admission stopped'))
        self.assertEqual(result['status'], 'fail')
        self.assertNotIn('known_gaps', result)
        cancel.assert_not_called()
        client.send.assert_not_called()

    def test_followup_runs_before_known_gap(self):
        scenario = {'id': 'E-54-C', 'steps': [{'send_prompt': 'OK'}, {'wait_for_discord_text': 'OK'},
                                         {'send_prompt': 'NEXT'}, {'wait_for_discord_text': 'NEXT'}]}
        result, _, client = self.execute(scenario, cell='codex-herdr', missing='NEXT')
        self.assertEqual(client.send.call_count, 2)
        self.assertEqual(result['status'], 'known_gap')
        self.assertIn('#8128 U', result['reason'])
        result, _, _ = self.execute(scenario, cell='codex-herdr', missing='OK')
        self.assertEqual(result['status'], 'fail')
        self.assertNotIn('known_gaps', result)

    def test_partial_coverage_never_counts_as_pass(self):
        result, _, _ = self.execute({'steps': [{'send_prompt': 'OK'}, {'wait_for_discord_text': 'OK'}],
                                     'durable_delivery_probe': True})
        self.assertEqual(result['status'], 'not_applicable')
        self.assertTrue(result['not_applicable'])

    def test_successful_http_cancel_with_late_output_is_regression(self):
        result, cancel, _ = self.execute({'steps': [{'send_prompt': 'OK'}, {'wait_for_discord_text': 'OK'},
                {'cancel_turn': {}}], 'assertions': [{'marker_absent': {'marker': 'OK', 'surface': 'relay'}}]})
        cancel.assert_called_once_with(base_url='http://unused.test', channel_id='41', force=False)
        self.assertEqual(result['status'], 'fail')
        self.assertNotIn('known_gaps', result)

    def test_http_cancel_error_is_a_regression_not_known_gap(self):
        from tui_relay import assertions
        result, cancel, _ = self.execute({'steps': [{'send_prompt': 'OK'}, {'wait_for_discord_text': 'OK'}, {'cancel_turn': {}}]},
                cancel_error=assertions.AssertionError('cancel_turn HTTP 401'))
        cancel.assert_called_once()
        self.assertEqual(result['status'], 'fail')
        self.assertNotIn('known_gaps', result)

    def test_deadline_in_text_stop_subcase_keeps_send_ids_and_contact(self):
        from unittest.mock import Mock
        from tui_relay import herdr
        from tui_relay.test_driver_health import _idle_mailbox
        scenario = driver.yaml.safe_load((Path(__file__).resolve().parents[3] / 'tests/e2e/tui_relay/scenarios/E-18-stop-mid-turn-cancel.yaml').read_text())
        args = Namespace(cell='claude-herdr', channel_id='41', base_url='http://unused.test', dry_run=False,
                         reset_before_each=False, allow_destructive=True, final_refetches=1)
        rows, ids = [], iter(range(450, 500))
        client = Mock()
        client.send_control.side_effect = [{'id': '100'}, {'id': '200'}, {'id': '300'}, {'id': '400'}]
        def send(channel, text):
            if text == '!stop':
                raise driver.PhaseDeadlineExpired('phase deadline inside the nested text-stop subcase')
            if 'E18S:OK' in text:
                rows.clear()
            marker = '[E2E:E18S:OK]' if 'E18S:OK' in text else '[E2E:E18:OK]'
            rows.append({'id': str(501 + len(rows)), 'content': marker, 'author': {'id': assertions.provider_bot_id('claude'), 'bot': True}})
            return {'id': str(next(ids))}
        client.send.side_effect = send
        client.wait_for_message.side_effect = lambda channel, **k: (next((r for r in rows if k['predicate'](r)), None), list(rows))
        client.fetch_messages.side_effect = lambda *a, **k: list(rows)
        sink = {}
        with patch.object(herdr, 'observe', return_value={'herdr': {}}), patch.object(herdr.time, 'sleep'), \
             patch.object(driver, "_read_api_json", return_value=(200, {"mailboxes": [_idle_mailbox("41", "claude")]})), \
             patch.object(driver, 'cancel_turn'), \
             patch.dict('os.environ', {'AGENTDESK_E2E_ALLOW_DESTRUCTIVE': '1'}):
            with self.assertRaises(driver.PhaseDeadlineExpired):
                driver.run_scenario(scenario, args=args, client=client, run_id='stop', partial_result_sink=sink)
        result = sink['result']
        self.assertTrue(result['real_provider_contacted'], result)
        self.assertEqual(result['agent_mode_actual'], 'real_live')
        self.assertEqual([case['id'] for case in result['subcases']], ['E-18', 'E-18-stop'])
        self.assertEqual(result['prompt_sends'], [
            {'step': 'send_provider_hold_prompt', 'send_state': 'acknowledged', 'message_id': '450'},
            {'step': 'send_provider_hold_prompt', 'send_state': 'acknowledged', 'message_id': '451'},
            {'step': 'send_text_stop', 'send_state': 'attempted'}])


class HerdrScopedGapRepairs(unittest.TestCase):
    execute = HerdrExpectedFailure.execute
    def test_after_clear_timeout_does_not_inherit_successful_followup_gap(self):
        scenario = {'id': 'E-51', 'steps': [{'send_prompt': 'OK'}, {'wait_for_discord_text': 'OK'},
                    {'send_prompt': 'NEXT'}, {'wait_for_discord_text': 'NEXT'}, {'send_prompt': '!clear [run-marker]'},
                    {'send_prompt': 'AFTER_CLEAR'}, {'wait_for_discord_text': 'AFTER_CLEAR'}]}
        result, _, client = self.execute(scenario, cell='codex-herdr')
        # The helper only produces OK/NEXT: AFTER_CLEAR is absent, even though T2 succeeded.
        self.assertEqual(result['status'], 'fail', result)
        self.assertEqual(client.send.call_count, 4)

    def test_unexpected_pass_dominates_other_subcase_known_gap(self):
        from tui_relay import herdr
        from argparse import Namespace
        from unittest.mock import patch
        cases = [{'id': 'E-18', 'status': 'unexpected_pass', 'real_provider_contacted': True},
                 {'id': 'E-18-stop', 'status': 'known_gap', 'real_provider_contacted': True}]
        result = {'agent_mode': 'real_live', 'coverage_class': 'live'}
        with patch.object(herdr, '_run', side_effect=cases):
            actual = herdr.run(driver, {'herdr_text_stop': True}, Namespace(dry_run=False), None, 'run', result)
        self.assertEqual(actual['status'], 'unexpected_pass')

    def test_actual_e51_clear_ack_then_after_clear_timeout_is_regression(self):
        from argparse import Namespace
        from unittest.mock import Mock, patch
        from tui_relay import herdr
        scenario = yaml.safe_load((Path(__file__).resolve().parents[3] / 'tests/e2e/tui_relay/scenarios/E-51-codex-clear-and-turns.yaml').read_text())
        args = Namespace(cell='codex-herdr', channel_id='41', base_url='http://unused.test', dry_run=False,
                         reset_before_each=False, allow_destructive=False, final_refetches=1)
        client = Mock(); client.send_control.return_value = {'id': '100'}
        rows = []
        def send(channel, text):
            if text.startswith('!clear'):
                rows.append({'id': '104', 'content': '세션을 초기화했어요.', 'author': {'bot': True}})
                return {'ok': True, 'message_id': '102'}
        def wait(channel, **kwargs):
            for marker in (f'[E2E:E51:{driver.wait_timeout.marker_identity("run")}:T1]', f'[E2E:E51:{driver.wait_timeout.marker_identity("run")}:T2]'):
                row = {'id': '101' if marker.endswith('T1]') else '103', 'content': marker,
                       'author': {'id': assertions.provider_bot_id('codex'), 'bot': True}}
                if kwargs['predicate'](row):
                    rows.append(row); return row, rows
            return None, rows
        client.send.side_effect = send; client.wait_for_message.side_effect = wait
        stalls = [TimeoutError('timed out')]
        def fetch(*_a, **_k):  # The clear-ack lookup times out once and is retried.
            if stalls and any(r['id'] == '104' for r in rows):
                raise stalls.pop()
            return rows
        client.fetch_messages.side_effect = fetch
        evidence = {'channel_id': '41', 'provider': 'codex',
                    'raw_provider_session_id': '00000000-0000-4000-8000-000000000001'}
        with patch.object(herdr, 'observe', return_value={'herdr': {}}), patch.object(herdr.time, 'sleep'), \
             patch.object(driver, '_read_api_json', return_value=(200, evidence)):
            result = driver.run_scenario(scenario, args=args, client=client, run_id='run')
        self.assertEqual(result['status'], 'fail', result)
        self.assertIn('AFTER_CLEAR', result['reason'])
        self.assertNotIn('known_gaps', result)


class HerdrStopCases(unittest.TestCase):
    def run_e54(self, *, late=False, follow=True, notice=None, destructive=True, early_done=False, **gates):
        from unittest.mock import Mock
        from tui_relay import herdr, herdr_stop as stop
        scenario = driver.yaml.safe_load((Path(__file__).resolve().parents[3] / 'tests/e2e/tui_relay/scenarios/E-54-discord-stop-active-and-idle.yaml').read_text())
        args = Namespace(cell='claude-herdr', channel_id='41', base_url='http://unused.test', dry_run=False,
                         reset_before_each=False, allow_destructive=destructive, final_refetches=1, **gates)
        rows, sends, setups = [], [], iter(range(100, 2000, 200))
        setup, client = [], Mock()
        client.send_control.side_effect = lambda *a: {'id': str(setup.append(next(setups)) or setup[-1])}
        def add(text):
            rows.append({'id': str(setup[-1] + 1 + len(rows)), 'content': text,
                         'author': {'id': assertions.provider_bot_id('claude'), 'bot': True}})
        def send(channel, text):
            sends.append(text)
            if 'probe.' in text:
                rows.clear()
                add(text.split('First output ')[1].split(']')[0].replace('{run_id}', 'run') + ']')
                if early_done in (True, 'footer') and 'S15C' in text:  # The relay posted the whole hold turn at once.
                    add('[E2E:S15C:run:HOLD_DONE]' + ('\n\n-# ⠸ 진행 중' if early_done == 'footer' else ''))
            elif text == '!stop':
                add(stop.STOPPING + ' 턴은 provider가 유지해요.')
            elif text.startswith('!stop'):
                add(stop.NO_ACTIVE)
                if late:
                    add(stop.LATE)
            elif notice:
                add(notice)
            if 'FOLLOW' in text and early_done == 'in_flight':  # The hold ended while the follow-up was sent.
                add('[E2E:S15C:run:HOLD_DONE]')
            if 'FOLLOW' in text and follow:
                add(text.split('exactly ')[1].replace('{run_id}', 'run'))
            return {'id': '450'}
        client.send.side_effect = send
        client.wait_for_message.side_effect = lambda channel, **k: (next((r for r in rows if k['predicate'](r)), None), list(rows))
        client.fetch_messages.side_effect = lambda *a, **k: list(rows)
        with patch.object(herdr, 'observe', return_value={'herdr': {}}), patch.object(herdr.time, 'sleep'), \
             patch.dict('os.environ', {'AGENTDESK_E2E_ALLOW_DESTRUCTIVE': '1'}):
            result = driver.run_scenario(scenario, args=args, client=client, run_id='run')
        self.assertEqual(sends.count('!stop'), int(destructive))
        return result, [case['status'] for case in result['subcases']], result['subcases'][-1].get('raw_text_counts')

    def test_stop_cases_judge_late_output_and_busy_input_on_herdr(self):
        result, statuses, _ = self.run_e54()
        self.assertEqual((statuses, result['status']), (['pass', 'unexpected_pass'], 'unexpected_pass'), result)
        self.assertEqual(self.run_e54(late=True)[1][0], 'fail')
        dropped = '⚠️ 이 입력은 ... 전달하지 않고 종료했습니다. 원문은 보관하지 않으며 자동으로 다시 보내지 않습니다.'
        _, statuses, counts = self.run_e54(follow=False, notice=dropped)
        self.assertEqual((statuses[1], counts['전달하지 않'], counts['원문은 보관하지 않']), ('known_gap', 1, 1))
        self.assertEqual(self.run_e54(notice=dropped)[1][1], 'fail')
        self.assertEqual(self.run_e54(destructive=False)[0]['status'], 'skipped')
        self.assertEqual(self.run_e54(destructive=False, required_coverage_class='live')[0]['status'], 'fail')
        both = self.run_e54(destructive=False, required_agent_mode='real_live', required_coverage_class='live')[0]
        self.assertEqual(len(driver.coverage_class_violations([both])), 1, both)
        for early_done in (True, 'footer', 'in_flight'):
            result, statuses, _ = self.run_e54(early_done=early_done)
            self.assertEqual((statuses[1], result['subcases'][1].get('known_gaps')), ('fail', None), result)
            self.assertIn('inconclusive', result['subcases'][1]['reason'])


class ScenarioKnownFailingContract(unittest.TestCase):
    YAML = (Path(__file__).resolve().parents[3]
            / "tests/e2e/tui_relay/scenarios/retired/E-68-claude-tui-discord-during-terminal-turn.yaml")

    @staticmethod
    def e68_marker(template):
        return driver.wait_timeout.expand_markers(template, RUN).replace("{run_id}", RUN)

    def run_e68(self, needle):
        scenario = yaml.safe_load(self.YAML.read_text())
        args = Namespace(cell="claude-herdr", channel_id="42", dry_run=False, allow_destructive=False,
                         base_url="http://offline.invalid", reset_before_each=False, final_refetches=1)
        waits = [step for step in scenario["steps"] if step.get("relay_author") == "provider"]
        client = Mock()
        client.send_control.return_value = {"id": "100"}
        client.send.return_value = {"id": "101"}
        author = {"id": assertions.provider_bot_id("claude"), "bot": True}
        rows = [{"id": str(i), "author": author, "content": self.e68_marker(marker)}
                for i, marker in enumerate((step["wait_for_discord_text"] for step in waits), 102) if marker != needle]
        client.fetch_messages.return_value = rows
        client.wait_for_message.side_effect = lambda channel, predicate, **kw: (
            next((row for row in rows if predicate(row)), None), rows)
        prompt = next(step for step in scenario["steps"] if "{run_id}" in step.get("send_discord_prompt", ""))
        checks = [spec for spec in scenario["assertions"] if "provider_text_present" in spec or "no_duplicate_marker" in spec]
        scenario.update(cells=[args.cell], steps=[prompt, *waits], assertions=checks)
        with patch.object(driver.herdr, "observe", return_value={"herdr": {}}):
            result = driver.run_scenario(scenario, args=args, client=client, run_id=RUN)
        if needle:
            self.assertIn(self.e68_marker(needle), result["reason"])
        return result

    def test_a_missing_marker_fails_without_a_known_gap(self):
        mark, direct = "[E2E:E68:MARK:{run_id}]", "[E2E:E68:DIRECT]"
        for needle, status in ((mark, "fail"), (direct, "fail"), (None, "pass")):
            with self.subTest(needle=needle):
                result = self.run_e68(needle)
                self.assertEqual(result["status"], status, result.get("reason"))
                self.assertEqual(driver.feature_accounting.totals([result])["fail"], int(status == "fail"))

    def judge_e68(self, *, inputs=1, marks=1, readable=True):
        """Run the YAML assertions over one run's thread rows and native transcript."""
        import tempfile
        scenario = yaml.safe_load(self.YAML.read_text())
        bot, ours = assertions.provider_bot_id("claude"), assertions.OUR_BOT_ID
        mark, prompt = f"[E2E:E68:MARK:{RUN}]", f"[E2E:E68:{RUN}:INPUT] 응답에 정확히 한 줄로 '[E2E:E68:MA' 와 'RK:{RUN}]'"
        rows = [(101, bot, "-# ⌨️ tui direct input\n```\nE-68 direct terminal turn.\n```"), (102, ours, prompt)]
        rows += [(103 + n, bot, mark) for n in range(marks)] + [(110, bot, "[E2E:E68:DIRECT]")]
        window = assertions.Window(setup_marker_id="100")
        for mid, author, text in rows:  # MARK is posted before DIRECT in the same run.
            window.add({"id": str(mid), "content": text, "author": {"id": author, "bot": True}})
        with tempfile.TemporaryDirectory() as root:
            (Path(root) / "project").mkdir()
            user = {"type": "user", "message": {"role": "user", "content": f"[User: e2e (ID: {ours})] {prompt}"}}
            (Path(root) / "project/native.jsonl").write_text("".join(json.dumps(user) + "\n" for _ in range(inputs)))
            identity = {"agent_id": "adk-claude-tui-e2e", "channel_id": "42", "provider": "claude",
                        "session_key": "claude:42", "raw_provider_session_id": "native" if readable else "absent"}
            context, record = driver.ObservationContext("http://offline.invalid", "42", "claude", Path(root)), {}
            result = {"status": "pass"}
            with patch.object(driver.source_compare, "get_json", return_value=identity):
                try:
                    for spec in scenario["assertions"]:
                        driver.run_assertion(spec, window=window, record=record, run_id=RUN,
                                             observation_context=context, provider="claude")
                except assertions.AssertionError as error:
                    result = {"status": "fail", "reason": str(error), "failure_attribution": {"source": "assertion"}}
        gap.apply_known_failing(scenario, result, RUN)
        return result["status"]

    def test_same_run_input_and_mark_each_count_once_in_any_order(self):
        self.assertEqual(self.judge_e68(), "pass")
        for case in ({"inputs": 0}, {"inputs": 2}, {"marks": 0}, {"marks": 2}, {"readable": False}):
            with self.subTest(**case):
                self.assertEqual(self.judge_e68(**case), "fail")


if __name__ == "__main__":
    unittest.main()
