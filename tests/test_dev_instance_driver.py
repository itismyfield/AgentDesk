"""Instance-only Discord adapter; credentials and remote effects are synthetic."""
import contextlib
import copy
import importlib
import io
import itertools
import json
from pathlib import Path
import re
from threading import Event
import time
import unittest
import urllib.error
import uuid
from unittest import mock

from scripts.dev_instance import identity
from scripts.dev_instance.config import provider_home
from tests import test_dev_instance as declarations


def fixture_json(root,relative,value):
    path=Path(root)/relative
    path.write_text(json.dumps(value));path.chmod(0o600)


def keeper_fixture(test, root, record):
    from scripts.dev_instance import keeper
    owner = {'state': 'RUNNING', 'nonce': record['nonce'], 'root': str(root), 'purpose': 'gateway', 'sockets': {}}
    fixture_json(root, keeper.OWNER_FILE, owner)
    stub = mock.patch.object(keeper, 'request', autospec=True, return_value=owner)
    test.addCleanup(stub.stop)
    return stub.start()


NO_TOOL_REPLY = r'\ADo not use any tools\. Reply directly in this chat with only this exact text: ADK_\w+\Z'


def lifecycle_fixture(channel, mid, provider, ids, prompt):
    sent = dict(id=mid, channel_id=channel, author={'id': ids['notify_bot_token']}, content=prompt,
                reactions=[{'count': 1, 'emoji': {'name': '✅', 'id': None}}])
    reply = dict(id=str(int(mid) + 1), channel_id=channel, author={'id': ids[f'{provider}_bot_token'], 'bot': True}, type=0)
    if prompt.startswith('!'):
        reply.update(type=19, content={'!stop': '중지할 활성 턴이 없어요.', '!clear': '세션을 초기화했어요.'}[prompt],
                     message_reference={'message_id': mid, 'channel_id': channel})
        return sent, reply, None
    marker = prompt.split()[-1]
    reply['content'] = marker
    record = dict(turn_id=f'discord:{channel}:{mid}', provider=provider, channel_id=channel,
                  session_key=f'{provider}/fixture/node:' + ('fresh' if mid == '900017' else 'thread'),
                  user_message=marker, assistant_message=marker)
    return sent, reply, record


class SwitchTests(unittest.TestCase):
    def test_screen_tracks_only_the_original_terminal_in_both_directions(self):
        from tests import dev_instance_switch as switch
        for source, target in ((switch.C, switch.X), (switch.X, switch.C)):
            self.assertEqual(switch.SCENARIOS[f"screen-{source}-{target}"], (source, target))
            labels = dict(adk_channel="22", adk_provider=source, adk_op="a"*32)
            probe = mock.Mock(channel="22")
            record = {}
            with mock.patch.object(switch.driver, "live_terminals", side_effect=[[{"labels": labels}], [], []]) as live:
                self.assertFalse(switch.Switch.observe_terminal(probe, source, record))
                self.assertTrue(switch.Switch.observe_terminal(probe, source, record))
                self.assertEqual(live.call_args.args[1], labels)
                self.assertLessEqual(record["last_present"], record["first_absent"])
                with self.assertRaisesRegex(switch.Failure, "missing-source-terminal"):
                    switch.Switch.observe_terminal(probe, source, {})

    def test_structured_switch_only_changes_screen_mode_and_checks_the_result(self):
        from tests import dev_instance_switch as switch
        stream = "지금 모드: 공식 통신 방식 (부모 채널을 따름)."
        screen = "지금 모드: 화면 모드 (기본값)."
        changed = "다음 글부터 공식 통신 방식으로 답해요."
        for first, last in [(stream, None), (screen, stream), (screen, screen)]:
            probe = mock.Mock(rows={})
            replies = iter([first, changed, last])
            def respond(provider, text, valid):
                body = next(replies)
                self.assertEqual(provider, switch.C)
                switch.require(valid(body), "command-refused")
                probe.rows["reply"] = {"content": body}
                return "reply"
            probe.connection.side_effect = lambda provider: switch.Switch.connection(probe, provider)
            probe.command.side_effect = respond
            if last == screen:
                with self.assertRaises(switch.Failure):
                    switch.Switch.structured(probe, switch.C)
            else:
                switch.Switch.structured(probe, switch.C)
            expected = ["!tuimode"] + (["!tuimode off", "!tuimode"] if last else [])
            self.assertEqual([c.args[1] for c in probe.command.call_args_list], expected)

    def test_move_recall_keeps_the_lookup_outside_the_three_graded_pairs(self):
        import tempfile
        from tests import dev_instance_switch as switch
        with mock.patch.object(switch.Switch, 'connect'), mock.patch.object(switch.driver, 'safe_absolute'):
            probe = switch.Switch('fixture')
        probe.client = mock.Mock()
        probe.client.select_parent.side_effect = {switch.C: '22', switch.X: '11'}.__getitem__
        probe.get = mock.Mock()
        probe.selected = mock.Mock(return_value=switch.C)
        probe.idle = mock.Mock(return_value=True)
        probe.mailbox = mock.Mock(return_value={})
        probe.structured = mock.Mock()
        probe.select = mock.Mock()
        probe.session = mock.Mock(return_value=('original', 'key'))
        probe.sent = {'outside': '9'}
        probe.ask = mock.Mock()
        with tempfile.TemporaryDirectory() as directory:
            report = Path(directory)
            current = {'id': switch.C, 'discord_channel_id': '22'}
            others = [{'id': switch.X, 'discord_channel_id': '11'}]
            probe.get.return_value = {'agents': [current, *others]}
            probe.move_recall(switch.MOVE_SEED, report)
            with self.assertRaises(switch.Unobserved):
                probe.move_recall(switch.MOVE_WRITE, report)
            current['discord_channel_id'] = '11'
            probe.get.return_value = {'agents': [current]}
            self.quiz_replies(probe, report, ["complete"])
            probe.move_recall(switch.MOVE_WRITE, report)
            state = json.loads((report / 'move.json').read_text())
            self.assertEqual(state['outside'], 'discord:11:9')
            self.assertIn(state['number'], probe.ask.call_args_list[-3].args[2])
            self.assertEqual([c.args[0] for c in probe.ask.call_args_list], ['seed', 'outside', 'brief', 'pause'])
            self.assertEqual(probe.question.call_count, 1)
            answers = json.loads((report / 'key.json').read_text())
            self.assertEqual(len(answers), 10)
            self.assertTrue(answers[4].startswith("rules/"))
            del probe.question
            current['discord_channel_id'] = '22'
            probe.get.return_value = {'agents': [current, *others]}
            with self.assertRaises(switch.Unobserved):
                probe.move_recall(switch.MOVE_READ, report)
            probe.get.return_value = {'agents': [current]}
            probe.send = mock.Mock(return_value='12')
            probe.proof = mock.Mock()
            probe.wait_answer = mock.Mock(return_value='13')
            probe.connection = mock.Mock(return_value='stream')
            probe.rows = {'13': {}}
            probe.answer_body = lambda row: next(iter(probe.expected)) + ' answers'
            probe.move_recall(switch.MOVE_READ, report)
            mode = json.loads((report / 'connection.json').read_text())
            self.assertEqual((mode['channel'], mode['mode']), ('22', 'stream'))
            graded = (report / 'blind.json').read_text()
            self.assertEqual(len(json.loads(graded)['questions'].splitlines()), 10)
            self.assertNotIn(state['number'], graded)
            probe.get.side_effect = [probe.get.return_value, {
                'events': [{'kind': 'tool_use', 'content': state['outside']}]}]
            probe.answer_body = lambda row: state['number']
            probe.move_recall(switch.MOVE_LOOKUP, report)
            self.assertEqual((report / 'blind.json').read_text(), graded)
            lookup = json.loads((report / 'lookup-only.json').read_text())
            self.assertTrue(lookup['observed_lookup'] and lookup['correct'])

    def quiz_replies(self, probe, report, replies):
        import subprocess
        import sys
        def edit(name, source, instruction, *args, **kwargs):
            bundle = re.search(r"station_[a-f0-9]+", instruction)[0]
            folder = report / "home/workspaces/claude" / bundle
            module = next((folder / "rules").iterdir())
            function = module.read_text().split("(")[0].split()[1]
            module.write_text(module.read_text().replace(" < ", " <= "))
            result = subprocess.run([sys.executable, str(folder / "check.py")], capture_output=True)
            self.assertEqual(result.returncode, 31)
            missing = replies.pop(0)
            probe.rows[name] = ("" if missing == "path" else "rules/" + module.name) + (
                "" if missing == "function" else " " + function)
        (report / "home/workspaces/claude").mkdir(parents=True)
        probe.client.admission.manifest = {"root": str(report)}
        probe.question = mock.Mock(side_effect=edit)
        probe.proof = mock.Mock()
        probe.wait_answer = lambda name: name
        probe.answer_body = lambda row: row
        probe.record_tools = lambda ev, name, *_: ev["turns"].update({name: {}})

    def test_quiz_replays_edit_once_and_blocks_incomplete_recall(self):
        import tempfile
        from tests import dev_instance_switch as switch
        for missing, second in (("path", "complete"), ("function", "path")):
            with tempfile.TemporaryDirectory() as directory, mock.patch.object(switch.Switch, "connect"):
                report = Path(directory)
                probe = switch.Switch("fixture")
                probe.client = mock.Mock()
                probe.select = probe.ask = probe.choose = probe.require_fresh = mock.Mock()
                probe.recall_quiz, probe.session = mock.Mock(), mock.Mock()
                self.quiz_replies(probe, report, [missing, second])
                if second == "complete":
                    probe.recall(switch.X, switch.C, report, switch.FRESH)
                    probe.recall_quiz.assert_called_once()
                else:
                    with self.assertRaisesRegex(switch.Unobserved, "preparation"):
                        probe.recall(switch.X, switch.C, report, switch.FRESH)
                    probe.recall_quiz.assert_not_called()
                self.assertEqual(probe.question.call_count, 2)

    def test_recall_waits_for_the_final_answer_after_progress(self):
        for provider, prefix, gap in [('claude', '', '\n\n'), ('codex', 'S123 ', '')]:
            with self.subTest(provider=provider):
                self.assertEqual(self.recall_delivery(provider, prefix, gap), '23')

    def test_recall_rejects_foreign_progress_and_duplicate_answers(self):
        from tests import dev_instance_switch as switch
        for fault, reason in [('reference', 'extra-reply'), ('other-turn', 'extra-reply'),
                              ('unrecorded', 'turn-body-revision'), ('duplicate', 'duplicate-revision'),
                              ('late', 'duplicate-revision')]:
            with self.subTest(fault=fault), self.assertRaisesRegex(switch.Failure, reason):
                self.recall_delivery('codex', '' if fault == 'other-turn' else 'S123 ', '', fault)

    def test_recall_rejects_numbered_answers_without_a_prefix_before_the_final(self):
        from tests import dev_instance_switch as switch
        for progress in ('1. CSV\n2. south', '**1.** CSV\n**2.** south', '1) CSV 2) south'):
            with self.subTest(progress=progress), self.assertRaisesRegex(switch.Failure, 'duplicate-recall'):
                self.recall_delivery('codex', '', '\n', recall_progress=progress)
        self.assertEqual(self.recall_delivery('codex', '', '\n', recall_progress='1. checking'), '23')

    def recall_delivery(self, provider, prefix, gap, fault=None, recall_progress=None):
        from tests import dev_instance_switch as switch
        with mock.patch.object(switch.Switch, 'connect'), mock.patch.object(switch.driver, 'safe_absolute'):
            probe = switch.Switch('fixture')
        probe.channel, probe.bots = '10', {'driver': '11', 'claude': '12', 'codex': '13'}
        final = 'S123 decision next'
        progress = final if fault == 'duplicate' else prefix + 'checking'
        name, tokens = 'revision', ('decision', 'next')
        if recall_progress is not None:
            name, tokens = 'recall', ()
            progress, final = recall_progress, 'S123 1. CSV\n2. south\n3. same ID'

        def reply(mid, text, ref=None):
            return dict(channel_id='10', id=mid, author=dict(id=probe.bots[provider], bot=True),
                        message_reference=dict(message_id=ref), content=text, timestamp='2026-01-01T00:00:00Z')

        first = reply('21', progress, '19' if fault == 'reference' else '20')
        rows = [reply('23', final), first]
        recorded = final if fault == 'unrecorded' else progress + gap + final
        turns = [dict(turn_id='discord:10:20', channel_id='10', provider=provider, assistant_message=recorded)]
        if fault == 'other-turn':
            turns.append(dict(turn_id='discord:10:19', channel_id='10', provider=provider, assistant_message=progress))
        probe.client = mock.Mock()
        probe.client.send_prompt.return_value = '20'
        probe.client.messages.side_effect = itertools.chain([[first]], itertools.repeat(rows))
        probe.transcripts = lambda: turns
        probe.mailbox = lambda owner: dict(channel_id='10', provider=owner)
        with mock.patch.object(switch, 'last_message', None), mock.patch.object(switch.time, 'sleep'), \
                switch.driver.load_assertions(probe.bots) as probe.relay:
            probe.question(name, provider, 'decision next', None, marker='S123', final_tokens=tokens)
            mid = probe.wait_answer(name)
            probe.proof(name, provider)
            if fault == 'late':
                rows.append(reply('24', final))
            probe.audit()
            return mid

    def test_switch_prepare_seeds_claude_only_if_needed_for_standalone_stages(self):
        from tests import dev_instance_switch as switch
        for stage, warm, seed in [('idle', False, False), ('busy', False, True), ('busy', True, False),
                                  ('restart', False, True), ('clear', True, True)]:
            with self.subTest(stage=stage, warm=warm):
                probe = mock.Mock()
                probe.bound_session.return_value = ('previous', 'key') if warm else None
                probe.session.return_value = ('session', 'key')
                switch.Switch.prepare(probe, stage)
                prompts = [call.args[0] for call in probe.ask.call_args_list]
                expected = ['prepare-c'] if seed else []
                self.assertEqual(prompts, expected + ([] if stage == 'idle' else ['prepare-x']))
                if stage != 'idle':
                    self.assertEqual(probe.session.call_args_list, [mock.call('codex'), mock.call('claude')])

    def test_clear_switches_before_the_first_new_answer(self):
        from tests import dev_instance_switch as switch
        probe = mock.Mock(old_x='old-x', sent={'armed': '1'}, expected={})
        probe.session.side_effect = [(sid, 'key') for sid in ('old-c', 'fresh-c', 'fresh-x', 'new-x')]
        probe.command.side_effect = ['2', '4']
        probe.wait_answer.side_effect = ['1', '3']
        switch.Switch.clear(probe)
        before, clear, choose, after, session = probe.method_calls[-5:]
        self.assertEqual(before.args[:2], ('before-clear', 'claude'))
        walnut = before.args[3].split()[-1]
        self.assertIn(walnut, before.args[2])
        self.assertEqual(clear, mock.call.command('claude', '!clear', switch.driver.is_clear_success))
        self.assertEqual(choose, mock.call.choose('claude', 'codex'))
        self.assertEqual(after, mock.call.ask('first-after-clear', 'codex', mock.ANY, ' EMPTY'))
        self.assertNotIn(walnut, after.args[2])
        self.assertEqual(session, mock.call.session('codex', 'fresh-x'))

    def test_switch_retries_only_unobserved_stages_and_reports_failures(self):
        from tests import dev_instance_switch as switch
        cases = [(0, 'idle'), (2, 'setup'), (2, 'stage=busy reason=not-busy'),
                 (1, 'stage=restart reason=duplicate-reboot-b'), (0, 'clear')]
        with mock.patch.object(switch, 'one', side_effect=cases) as one, \
                mock.patch.object(switch.sys, 'argv', ['switch', 'fixture']), \
                mock.patch.object(switch.signal, 'signal'), contextlib.redirect_stderr(io.StringIO()), \
                contextlib.redirect_stdout(io.StringIO()) as out:
            self.assertEqual(switch.main(), 1)
        self.assertEqual([call.args[1] for call in one.call_args_list],
                         ['idle', 'busy', 'busy', 'restart', 'clear'])
        self.assertEqual(out.getvalue().splitlines(), [
            'FAIL switch stage=busy reason=not-busy | stage=restart reason=duplicate-reboot-b passed=2/4'])

    def test_busy_switch_transfers_a_post_visible_before_its_receipt(self):
        self.busy_switch(False)

    def test_busy_switch_keeps_native_consumption_in_previous_answer(self):
        self.busy_switch(True)

    def test_busy_switch_rejects_missing_and_repeated_joined_content(self):
        from tests import dev_instance_switch as switch
        for copies, reason in [(0, 'missing-batch-a'), (2, 'duplicate-batch-a')]:
            with self.subTest(copies=copies), self.assertRaisesRegex(switch.Failure, reason):
                self.busy_switch(True, copies)

    def test_busy_switch_distinguishes_repeated_output_from_a_separate_turn(self):
        from tests import dev_instance_switch as switch
        for copies, separate, source in [(2, False, 'scan'), (1, True, 'proof')]:
            with self.subTest(source=source), contextlib.redirect_stdout(io.StringIO()) as output:
                with self.assertRaisesRegex(switch.Failure, '^duplicate-batch-a$'):
                    self.busy_switch(True, copies, separate=separate)
                detail = output.getvalue()
                self.assertIn(f'batch-a source={source} ', detail)
                self.assertIn('reply=21 bot=claude ref=20 edited=0 H=1 D=0 S=0', detail)
                self.assertIn(f'reply=40 bot=claude ref=20 edited=0 H=0 D=1 S={copies}', detail)
                self.assertIn(f'turn=batch-a input=25 rows={int(separate)} H=0 D=0 S=0', detail)
                self.assertNotRegex(detail, r'[HDS][a-f0-9]{16}|private text')

    def test_busy_switch_rejects_repetition_in_a_task_completion_and_short_holds(self):
        from tests import dev_instance_switch as switch
        for repeated, reason, d in [('S', 'duplicate-batch-a', 0), ('DS', 'duplicate-batch-end', 1)]:
            with self.subTest(repeated=repeated), contextlib.redirect_stdout(io.StringIO()) as output:
                with self.assertRaisesRegex(switch.Failure, f'^{reason}$'):
                    self.busy_switch(True, completion=repeated)
                detail = output.getvalue()
                self.assertIn('source=scan first=40', detail)
                self.assertIn('reply=40 bot=claude ref=20 edited=0 H=0 D=1 S=1', detail)
                self.assertIn(f'reply=41 bot=claude ref=0 edited=0 H=0 D={d} S=1', detail)
                self.assertIn(f'turn=claude-run H=0 D={d} S=1', detail)
        with self.assertRaisesRegex(switch.Failure, '^short-foreground-task$'):
            self.busy_switch(True, short=True)

    def busy_switch(self, joined, copies=1, *, separate=False, completion=None, short=False):
        from tests import dev_instance_switch as switch

        with mock.patch.object(switch.Switch, 'connect'), mock.patch.object(switch.driver, 'safe_absolute'):
            probe = switch.Switch('fixture')
        probe.channel, probe.bots = '10', {'driver': '11', 'claude': '12', 'codex': '13'}
        transferred = Event()
        waiting = {'claude': [], 'codex': []}
        messages = []
        turns = []
        done = None

        def reply(owner, mid, ref, text):
            messages.append(dict(channel_id='10', id=mid, author=dict(id=probe.bots[owner], bot=True),
                                 content=text, message_reference=dict(message_id=ref),
                                 timestamp=f'2026-01-01T00:00:{mid}Z'))
            if text.startswith(('D', 'S')):
                turns.append(dict(turn_id=f'discord:10:{ref}', channel_id='10', provider=owner,
                                  assistant_message=text))

        def post(channel, text):
            nonlocal done
            self.assertEqual(channel, '10')
            if not messages:
                self.assertEqual(re.findall(r"'sleep (\d+)'", text), ['6', '6', '7'])
                hold, done = re.findall(r"'([a-f0-9]{16})'", text)
                reply('claude', '21', '20', 'H' + hold)
                return '20'
            if text == '!model codex':
                if joined:
                    token = re.search(r"'([a-f0-9]{16})'", waiting['claude'][0]['text'])[1]
                    done += (' S' + token) * copies
                else:
                    waiting['codex'].extend(waiting['claude'])
                waiting['claude'].clear()
                reply('claude', '31', '30', '다음 답변 AI로 codex를 선택했어요.')
                transferred.set()
                return '30'
            if text == '!model claude':
                reply('codex', '51', '50', '다음 답변 AI로 claude를 선택했어요.')
                return '50'
            owner, mid = ('codex', '35') if transferred.is_set() else ('claude', '25')
            waiting[owner].append(dict(message_id=mid, author_id='11', text=text))
            if owner == 'claude' and not transferred.wait(1):
                waiting['claude'].clear()
            return mid

        def get(route):
            nonlocal done
            if route == 'health/detail':
                active = done is not None
                if len(waiting['codex']) == (1 if joined else 2):
                    reply('claude', '39' if short else '40', '20', 'D' + done)
                    if completion:
                        reply('claude', '41', None, 'D' + done if completion == 'DS' else done.split()[-1])
                        turns[-1]['turn_id'] = 'claude-run:10:completion'
                    if separate:
                        turns.append(dict(turn_id='discord:10:25', channel_id='10', provider='claude',
                                          assistant_message='private text'))
                    done = None
                    for i, row in enumerate(waiting['codex'], 42):
                        token = re.search(r"'([a-f0-9]{16})'", row['text'])[1]
                        reply('codex', str(i), row['message_id'], 'S' + token)
                    waiting['codex'].clear()
                return dict(mailboxes=[dict(channel_id='10', provider='codex'),
                                       dict(channel_id='10', provider='claude', has_cancel_token=active,
                                            active_user_message_id='20' if active else None)])
            if '/transcripts?' in route:
                return dict(transcripts=turns)
            if route.endswith('/session-evidence'):
                return dict(channel_id='10', agent_id='claude', provider='codex',
                            raw_provider_session_id='session', session_key='key')
            owner = route.split('=')[-1]
            items = waiting[owner].copy()
            return dict(channel_id='10', provider=owner, inputs=items, count=len(items))

        probe.client = mock.Mock(send_prompt=post, messages=lambda *_: messages.copy())
        probe.get = get
        probe.joined_before_transfer = lambda mid: joined and mid == "25"
        with mock.patch.object(switch, 'last_message', None), switch.driver.load_assertions(probe.bots) as probe.relay:
            if not copies:
                wait = probe.wait_answer

                def immediate(name):
                    if name != 'batch-a':
                        return wait(name)
                    probe.scan()
                    switch.require(name in probe.answers, 'missing-' + name)
                probe.wait_answer = immediate
            probe.busy(False)
            probe.audit()
        self.assertEqual([r['turn_id'] for r in turns if r['provider'] == 'codex'],
                         ['discord:10:35'] if joined else ['discord:10:25', 'discord:10:35'])


class DriverTests(unittest.TestCase):
    def setUp(self):
        self.fixture = declarations.InstanceDeclarationTests(methodName='runTest')
        self.fixture.setUp()
        self.addCleanup(self.fixture.doCleanups)
        self.manifest = self.fixture.prepare()
        self.root = Path(self.manifest['root'])
        self.ids = {'claude_bot_token':'900001', 'codex_bot_token':'900002',
                    'notify_bot_token':'900003', 'command_bot_token':'900006'}
        self.tokens = {name: ('FAKE_SENTINEL_'+name).encode() for name in self.ids}
        for name, token in self.tokens.items():
            self.credential(name, token.decode())
        self.observed = [{'name':name,'application_id':self.ids[name],
                          **identity._credential(self.root,name)[0]} for name in sorted(self.ids)]
        self.record = {'schema':1,'instance_id':self.root.name,'nonce':str(uuid.uuid4()),
                       'pid':43210,'supervisor_pid':43211,'head':self.manifest['head'],
                       'port':self.manifest['api']['port'],'binary_sha256':'a'*64,
                       'live_ready':True,'verified':True,'identities':self.observed}
        self.write_record()
        self.keeper = keeper_fixture(self, self.root, self.record)
        self.reads = []
        self.claude_transcripts = []
        def terminals(manifest, labels, deadline):
            return [dict(address='t1', labels={**labels, 'adk_op': 'a' * 32})]
        self.terminals = mock.patch('scripts.dev_instance.driver.live_terminals', side_effect=terminals)
        self.terminals.start()
        self.addCleanup(self.terminals.stop)
        def transcripts(url, deadline, **options):
            if url == self.manifest['api']['self_url'] + '/api/agents/claude/transcripts?limit=10':
                return {'agent_id':'claude', 'transcripts':self.claude_transcripts}
            return identity.request_json(url, deadline, **options)
        fixture = mock.patch('scripts.dev_instance.driver.request_json', side_effect=transcripts)
        fixture.start(); self.addCleanup(fixture.stop)

    def credential(self,name,value):
        path=self.root/'credential'/name
        path.write_text(value);path.chmod(0o600)

    def write_record(self):
        fixture_json(self.root, 'runtime/instance-run.json', self.record)

    def request(self,url,deadline,token=None):
        self.reads.append(url)
        if url.endswith('/users/@me'):
            return {'id':next(self.ids[name] for name in self.ids if self.tokens[name]==token)}
        return {'test_instance':{k:v for k,v in self.record.items()
                                if k not in ('verified','supervisor_pid')}}

    def modules(self):
        return (importlib.import_module('scripts.dev_instance.driver'),
                importlib.import_module('scripts.dev_instance.driver_admission'),
                importlib.import_module('scripts.dev_instance.discord_rest'))

    def execute(self, **kwargs):
        driver, _, _ = self.modules()
        return driver.run(self.fixture.base,self.root.name,'claude',10,
                          identity_request=self.request, **kwargs)

    def test_move_redeclares_both_catalogs_and_rejects_stale_bindings(self):
        from scripts.dev_instance import manifest
        current = self.manifest
        destination, source = current["profile"]["channels"]
        for phase, parent in (("write", source), ("return", destination)):
            manifest.declare_move(current, phase)
            current = manifest.validate(self.root.parent, self.root.name, {}, check_ports=False)
            config = manifest.read_json(self.root / "config/agentdesk.yaml")
            org = manifest.read_json(self.root / "config/org.yaml")
            self.assertEqual({a["id"]: a["channel"]["id"] for a in config["agents"] if "channel" in a},
                             {"claude": parent})
            self.assertEqual(list(org["channels"]["by_id"]), [parent])
            self.assertEqual(org["channels"]["by_id"][parent]["agent"], "claude")
        config["agents"][0]["channel"]["id"] = source
        fixture_json(self.root, "config/agentdesk.yaml", config)
        with self.assertRaisesRegex(manifest.InstanceError, "explicit config"):
            manifest.validate(self.root.parent, self.root.name, {}, check_ports=False)

    def test_channel_and_thread_inputs_forbid_tools_after_the_dispatch_line(self):
        parent = self.manifest['profile']['channels'][0]
        for target, turns in (('channel', 1), ('thread', 3)):
            with self.subTest(target=target):
                client, posted = self.client(None, None), []
                send = client.send_prompt
                client.select_parent = lambda provider: parent
                client.send_prompt = lambda channel, text: posted.append(text) or send(channel, text)
                result = self.execute(rest_factory=lambda *_: client, input_target=target)
                self.assertEqual(result['status'], 'OBSERVED', result)
                prompts = [text.split('\n', 1) for text in posted if not text.startswith('!')]
                self.assertEqual(len(prompts), turns)
                for dispatch, instruction in prompts:
                    self.assertEqual(dispatch, f'DISPATCH:{self.root.name}')
                    self.assertRegex(instruction, NO_TOOL_REPLY)

    def test_official_turn_requires_both_prepared_adapters(self):
        from scripts.dev_instance.files import InstanceError
        driver, _, _ = self.modules()

        def admit():
            return driver.admit(self.fixture.base, self.root.name, time.monotonic() + 10,
                                request=self.request, acp_agents=True)

        for name in ('claude-agent-acp', 'codex-acp'):
            with self.assertRaisesRegex(InstanceError, name):
                admit()
            entry = self.root / 'acp-agents/node_modules/.bin' / name
            entry.parent.mkdir(parents=True, exist_ok=True, mode=0o700)
            entry.touch(mode=0o600)
            with self.assertRaisesRegex(InstanceError, name):
                admit()
            entry.chmod(0o700)
        self.assertEqual(self.reads, [])
        self.assertEqual(admit().observed, self.observed)

    def test_second_admission_requires_fresh_keeper_witness_for_new_pane_socket(self):
        import os
        import socket
        _, gate, _ = self.modules()
        def admit():
            return gate.admit(self.fixture.base, self.root.name, time.monotonic() + 10, request=self.request)

        self.assertEqual(admit().observed, self.observed)
        pane = self.root / 'tmp/cc-socks/987654.sock'
        pane.parent.mkdir(mode=0o700)
        with socket.socket(socket.AF_UNIX) as endpoint:
            cwd = Path.cwd()
            try:
                os.chdir(pane.parent)
                endpoint.bind(pane.name)
            finally:
                os.chdir(cwd)
            current = pane.lstat()
            witness = {**self.keeper.return_value, 'sockets': {str(pane): [current.st_dev, current.st_ino]}}
            self.keeper.return_value = witness
            self.assertEqual(admit().observed, self.observed)
            self.assertEqual(self.keeper.call_count, 2)
            for call in self.keeper.call_args_list:
                self.assertEqual(call.args, (self.root, self.record['nonce'], 'witness'))
                self.assertTrue(0 < call.kwargs['timeout'] <= 10)
            self.reads.clear()
            for fields in ({'sockets': {}}, {'sockets': {str(pane): [current.st_dev, current.st_ino + 1]}},
                           {'root': str(pane.parent)}, {'nonce': str(uuid.uuid4())}, {'state': 'HOLD'}):
                with self.subTest(fields=fields), self.assertRaises(gate.IdentityRefused):
                    self.keeper.return_value = {**witness, **fields}
                    admit()
            self.keeper.side_effect = EOFError()
            with self.assertRaises(gate.IdentityRefused):
                admit()
            self.assertFalse(self.reads)

    def test_codex_identity_refusal_reports_safe_reason(self):
        driver, _, _ = self.modules()

        def unavailable(url, deadline, token=None):
            if url.endswith('/api/health'):
                raise ConnectionRefusedError(self.tokens['codex_bot_token'])
            return self.request(url, deadline, token)

        with contextlib.redirect_stderr(io.StringIO()) as errors:
            result = driver.run(self.fixture.base, self.root.name, 'codex', 10, identity_request=unavailable)
        self.assertEqual(result, {'status': 'UNEVALUABLE(identity)', 'transmissions': 0, 'input_target': 'thread'})
        self.assertEqual(len(errors.getvalue().splitlines()), 1)
        self.assertIn('health', errors.getvalue())
        self.assertIn('ConnectionRefusedError', errors.getvalue())
        self.assertNotIn('FAKE_SENTINEL', errors.getvalue())

    def _codex_observed_requires_exact_turn_input_completion_and_transcript(self):
        from types import SimpleNamespace
        driver, _, rest = self.modules()
        for missing in (None, "direct", "admission", "provider", "reaction", "empty_reaction", "custom_emoji",
                        "foreign_input", "foreign_author", "old_turn", "foreign_channel", "assistant",
                        "unavailable", "over_bound", "no_opt_in"):
            with self.subTest(missing=missing):
                manifest = copy.deepcopy(self.manifest)
                if missing != "no_opt_in":
                    manifest["codex_login"] = {}
                admitted = SimpleNamespace(manifest=manifest, run=self.record, observed=self.observed)
                root, ids, marker = self.root, self.ids, []
                thread, message = "900008", "900009"
                parent = manifest["profile"]["channels"][1]
                if missing == "direct":
                    thread = parent
                lifecycle_inputs, lifecycle_replies, lifecycle_records = {}, {}, []

                def discord(role, method, path, body=None):
                    if (role, method, path) == ("notify", "PATCH", f"/channels/{thread}"):
                        return {"id":thread, "thread_metadata":body}
                    if path.endswith("/threads"):
                        self.assertNotEqual(missing, "direct")
                        return {"type":11, "id":thread, "parent_id":parent, "owner_id":ids["notify_bot_token"]}
                    if method == "POST":
                        if marker and missing is None:
                            mid = str(900011 + 2 * len(lifecycle_inputs))
                            original, reply, record = lifecycle_fixture(thread, mid, 'codex', ids, body['content'])
                            lifecycle_inputs[mid], lifecycle_replies[mid] = original, reply
                            if record:
                                lifecycle_records.append(record)
                            return original
                        marker.append(body["content"].split()[-1])
                        if missing not in ("admission", "direct"):
                            rollout = provider_home(root, 'codex') / 'sessions/2026/12/19/rollout-test-owned.jsonl'
                            rollout.parent.mkdir(parents=True, exist_ok=True)
                            rollout.write_text(json.dumps(dict(type="session_meta", payload=dict(id="owned"))) + "\n" +
                                json.dumps(dict(type="response_item", payload=dict(type="message", role="user",
                                    content=[dict(type="input_text", text=body["content"])]))))
                        with (root/"logs/dcserver.stdout.log").open("a") as log:
                            log.write("" if missing == "admission" else
                                      "owner front handoff channel_id=900008 message_id=900009 delivered=true held=false at_ms=1\n")
                        return {"id":message, "channel_id":thread, "author":{"id":ids["notify_bot_token"]}}
                    self.assertEqual(role, "command")
                    method_target = path.rsplit('/', 1)[1]
                    if method_target in lifecycle_inputs:
                        return lifecycle_inputs[method_target]
                    after = path.partition('?after=')[2].split('&')[0]
                    if after in lifecycle_replies:
                        return [lifecycle_replies[after]]
                    if path.endswith("/messages/"+message):
                        reactions = [] if missing == "reaction" else [{"count":0 if missing == "empty_reaction" else 1,
                            "emoji":{"id":"900007" if missing == "custom_emoji" else None, "name":"✅"}}]
                        return {"id":"900007" if missing == "foreign_input" else message,
                                "channel_id":thread, "reactions":reactions, "content":marker[0],
                                "author":{"id":ids["codex_bot_token" if missing == "foreign_author" else "notify_bot_token"]}}
                    return [{"id":"900010", "channel_id":thread, "type":0, "content":marker[0],
                             "author":{"id":ids["claude_bot_token" if missing == "provider" else "codex_bot_token"],
                                       "bot":True}}]
                def open_transcript(request, timeout):
                    self.assertEqual(request.full_url,
                        manifest["api"]["self_url"]+"/api/agents/codex/transcripts?limit=10")
                    self.assertIsNone(request.get_header("Authorization"))
                    if missing == "unavailable":
                        raise ConnectionRefusedError()
                    turn_id = f"discord:{thread}:{'900007' if missing == 'old_turn' else message}"
                    record = {"turn_id":turn_id, "provider":"codex", "session_key":"codex/fixture/node:test",
                        "channel_id":"900007" if missing == "foreign_channel" else thread,
                        "user_message":marker[0], "assistant_message":"" if missing == "assistant" else marker[0],
                        "events":"x"*(2*1024*1024 if missing == "over_bound" else 18000)}
                    response = io.BytesIO(json.dumps({"agent_id":"codex","transcripts":[record, *lifecycle_records]}).encode())
                    response.status = 200
                    return response
                @contextlib.contextmanager
                def transport(deadline):
                    yield SimpleNamespace(open=open_transcript)
                now = [1000.0]
                with mock.patch.object(driver, "admit", return_value=admitted), \
                     mock.patch.object(identity, "_transport", side_effect=transport), \
                     mock.patch.object(driver.time, "monotonic", side_effect=lambda: now[0]), \
                     mock.patch.object(driver.time, "sleep", side_effect=lambda delay: now.__setitem__(0, now[0]+delay)), \
                     mock.patch.object(driver, "preserve_instance_log", return_value={"status":"SAVED"}):
                    result = driver.run(self.fixture.base, root.name, "codex", 2,
                        input_target="channel" if missing == "direct" else "thread", rest_factory=lambda admitted, deadline: rest.Client(admitted, deadline, request=discord))
                if missing in (None, "direct"):
                    self.assertEqual(result["input_target"], "channel" if missing == "direct" else "thread")
                    self.assertEqual(result["status"], "OBSERVED")
                    self.assertEqual(result.get("provider"), "codex")
                    self.assertEqual(result["message_id"], message)
                    self.assertEqual(result["response_ids"], ["900010"])
                    self.assertEqual(result["completion_mark"], "✅")
                    self.assertIs(result["transcript_persisted"], True)
                else:
                    self.assertNotEqual(result["status"], "OBSERVED")
                    if missing == "no_opt_in":
                        self.assertEqual(result["transmissions"], 0)

    def test_id_gate_precedes_assertion_import_and_first_post(self):
        driver, admission, _ = self.modules()
        cases = [('missing',None),('duplicate','900002'),('zero','0'),
                 ('overflow',str(2**64)),('production',min(admission.OPERATING_BOT_IDS, key=int))]
        original = copy.deepcopy(self.manifest)
        for name,value in cases:
            with self.subTest(case=name):
                declaration = copy.deepcopy(original)
                if value is None:declaration['profile']['bots'].pop('driver')
                else:declaration['profile']['bots']['driver']=value
                fixture_json(self.root,'manifest.json',declaration)
                factory=mock.Mock()
                with mock.patch.object(driver,'load_assertions') as imported:
                    result=self.execute(rest_factory=factory)
                self.assertEqual(result,{'status':'UNEVALUABLE(identity)','transmissions':0,'input_target':'thread'})
                factory.assert_not_called();imported.assert_not_called()
        fixture_json(self.root,'manifest.json',original)

    def test_receipt_mismatch_cannot_import_or_send(self):
        driver,_,_=self.modules()
        fixture_json(self.root,'receipt.json',{'instance_id':'foreign'})
        factory=mock.Mock()
        with mock.patch.object(driver,'load_assertions') as imported:
            self.assertEqual(self.execute(rest_factory=factory)['status'],'UNEVALUABLE(identity)')
        factory.assert_not_called();imported.assert_not_called();self.assertEqual(self.reads,[])

    def drive_after_ready(self, *responses):
        driver, _, _ = self.modules()
        pending = [200, *responses]
        witness = {key: self.record[key] for key in ('instance_id', 'nonce', 'pid')}
        now = 0.0

        def advance(delay):
            nonlocal now
            now += delay

        def serve(request, **kwargs):
            reply = pending.pop(0) if len(pending) > 1 else pending[0]
            if reply == 200:
                body = io.BytesIO(json.dumps({'test_instance': witness}).encode())
                body.status = 200
                return body
            data = {'test_instance': {**witness, **reply},
                    'degraded_reasons': ['provider:claude:reconcile_in_progress', 'db_slow']}
            raise urllib.error.HTTPError(request.full_url, 503, 'busy', {}, io.BytesIO(json.dumps(data).encode()))

        def request(url, end, token=None):
            return self.request(url, end, token) if token else identity.request_json(url, end)

        opener = mock.Mock()
        opener.open.side_effect = serve
        with mock.patch.object(identity, '_transport', return_value=contextlib.nullcontext(opener)), \
                mock.patch.object(time, 'monotonic', lambda: now), mock.patch.object(time, 'sleep', advance), \
                contextlib.redirect_stderr(io.StringIO()) as errors:
            identity.wait_health(self.manifest, witness['nonce'], witness['pid'], self.record['binary_sha256'],
                                 self.observed, 10)
            result = driver.run(self.fixture.base, self.root.name, 'claude', 10,
                                identity_request=request, rest_factory=self.client)
        return result, errors.getvalue(), now

    def test_driver_enters_when_ready_health_recovers(self):
        result, errors, _ = self.drive_after_ready({}, 200)
        self.assertEqual(result['status'], 'OBSERVED', errors)

    def test_driver_reports_persistent_503_at_deadline(self):
        result, errors, elapsed = self.drive_after_ready({})
        self.assertEqual((result['status'], result['transmissions'], elapsed), ('UNEVALUABLE(identity)', 0, 10))
        self.assertRegex(errors, '503.*provider:claude:reconcile_in_progress.*db_slow')

    def test_driver_rejects_foreign_witness_even_on_503(self):
        for field, value in [('nonce', str(uuid.uuid4())), ('instance_id', 'foreign'), ('pid', 43211)]:
            with self.subTest(field=field):
                result, errors, elapsed = self.drive_after_ready({field: value}, 200)
                self.assertEqual((result['status'], result['transmissions'], elapsed), ('UNEVALUABLE(identity)', 0, 0))
                self.assertRegex(errors, 'identity mismatch.*503.*db_slow')

    def test_current_health_nonce_mismatch_cannot_send(self):
        driver,_,_=self.modules();factory=mock.Mock();request=self.request
        def changed(url,end,token=None):
            result=request(url,end,token)
            if '/api/health' in url:result['test_instance']['nonce']=str(uuid.uuid4())
            return result
        with mock.patch.object(driver,'load_assertions') as imported:
            result=driver.run(self.fixture.base,self.root.name,'claude',10,
                              identity_request=changed,rest_factory=factory)
        self.assertEqual(result['status'],'UNEVALUABLE(identity)')
        factory.assert_not_called();imported.assert_not_called()

    def test_four_credentials_and_notify_driver_role_are_bound(self):
        driver,admission,_=self.modules()
        with self.assertRaises(admission.IdentityRefused):
            admission.admit(self.fixture.base,self.root.name,time.monotonic()+10,
                            request=lambda *args:{'id':'900099'})
        self.record['identities'][2]['application_id']='900007';self.write_record()
        factory=mock.Mock();self.assertEqual(self.execute(rest_factory=factory)['status'],'UNEVALUABLE(identity)')
        factory.assert_not_called()

    def test_replaced_credential_and_operating_command_identity_are_refused(self):
        _, admission, _ = self.modules()
        name = 'command_bot_token'
        self.credential(name, 'REPLACED_SENTINEL')
        with self.assertRaises(admission.IdentityRefused):
            admission.admit(self.fixture.base, self.root.name, time.monotonic() + 10, request=self.request)

        self.credential(name, self.tokens[name].decode())
        command_id = '900047'
        self.ids[name] = command_id
        metadata, _ = identity._credential(self.root, name)
        next(row for row in self.observed if row['name'] == name).update(application_id=command_id, **metadata)
        self.write_record()
        admission.admit(self.fixture.base, self.root.name, time.monotonic() + 10, request=self.request)

        with mock.patch.object(admission, 'OPERATING_BOT_IDS', admission.OPERATING_BOT_IDS | {command_id}):
            with self.assertRaises(admission.IdentityRefused):
                admission.admit(self.fixture.base, self.root.name, time.monotonic() + 10, request=self.request)

    def client(self,admitted,deadline):
        root=self.root;ids=self.ids;records=self.claude_transcripts
        class Fake:
            sent=0
            def __init__(self):
                self.inputs, self.replies = {}, {}
            def create_thread(self,channel):
                (root/'logs/dcserver.stdout.log').write_text('')
                self.parent=channel;return '900008'
            def archive_thread(self, thread):
                pass
            def send_prompt(self,channel,text):
                self.sent += 1
                if self.sent > 1:
                    mid = str(900009 + 2 * (self.sent - 1))
                    original, reply, record = lifecycle_fixture(channel, mid, 'claude', ids, text)
                    self.inputs[mid], self.replies[mid] = original, reply
                    if record:
                        records.append(record)
                    return mid
                self.marker=text.split('ADK_INSTANCE_',1)[1].split()[0];self.marker='ADK_INSTANCE_'+self.marker
                transcript = provider_home(root, 'claude') / 'projects/fixture/native-session.jsonl'
                transcript.parent.mkdir(parents=True, exist_ok=True)
                fixture_json(root, transcript, dict(type='user', sessionId='native-session', message={'content':text}))
                records[:] = [{'provider':'claude','channel_id':channel,'turn_id':f'discord:{channel}:900009',
                               'session_key':'claude/fixture/node:thread','user_message':self.marker,'assistant_message':self.marker}]
                if 'before any tool call' not in text:
                    with transcript.open('a') as output:
                        output.write('\n' + json.dumps(dict(type='assistant', sessionId='native-session',
                            message=dict(stop_reason='end_turn', content=self.marker))))
                with (root/'logs/dcserver.stdout.log').open('a') as log:
                    log.write('owner front handoff channel_id=900008 message_id=900009 delivered=true held=false at_ms=1\n'
                              'producer exit kind=tui_turn_delivered\n')
                self.original = {'channel_id':channel, 'id':'900009', 'author':{'id':ids['notify_bot_token']},
                                 'content':text, 'reactions':[{'emoji':{'id':None,'name':'✅'}, 'count':1}]}
                return '900009'
            def message(self, channel, message):
                return self.inputs.get(message, self.original)
            def messages(self,channel,after):
                if after in self.replies:
                    return [self.replies[after]]
                return [{'id':str(int(after)+1),'channel_id':channel,'type':0,
                         'author':{'id':ids['claude_bot_token'],'bot':True},'content':self.marker}]
        return Fake()

    def observe_lifecycle(self, fault=None, *, provider='claude', stop_text='중지할 활성 턴이 없어요.',
                          clear_text='세션을 초기화했어요.', request_seconds=0,
                          timeout=10, evidence_delays=None, followup_key='node:original', post_clear_key='fresh', failed_reads=None,
                          boot_log=b'', archived=None):
        from types import SimpleNamespace

        driver, _, rest = self.modules()
        manifest = copy.deepcopy(self.manifest)
        if provider == 'codex':
            manifest['codex_login'] = {}
        admitted = SimpleNamespace(manifest=manifest, run=self.record, observed=self.observed)
        thread = '900008'
        parent = manifest['profile']['channels'][('claude', 'codex').index(provider)]
        steps = ('first_turn', 'followup_turn', 'stop', 'clear', 'post_clear_turn')
        sent, inputs, posts, records = [], {}, {}, []
        clock, visible_at = [1000.0], {}
        if failed_reads is None:
            failed_reads = []
        if archived is None:
            archived = []
        (self.root/'logs/dcserver.stdout.log').write_bytes(boot_log)

        def read_fault(source):
            phase = steps[len(sent) - 1]
            if fault == (phase, source + '_outage') or (not failed_reads and fault == (phase, source + '_once')):
                failed_reads.append(clock[0])
                raise ConnectionResetError(f'synthetic {source} read loss')

        def transcript(url, deadline, *, max_body_bytes):
            self.assertEqual(url, manifest['api']['self_url'] + f'/api/agents/{provider}/transcripts?limit=10')
            read_fault('transcript')
            return {'agent_id': provider, 'transcripts': records}

        def discord(role, method, path, body=None):
            if method == 'PATCH':
                self.assertEqual((role, path, body), ('notify', f'/channels/{thread}', {'archived': True}))
                archived.append(len(sent))
                return dict(id=thread, thread_metadata={'archived': True})
            if method == 'POST':
                self.assertEqual(role, 'notify')
                if path == f'/channels/{parent}/threads':
                    return dict(id=thread, owner_id=self.ids['notify_bot_token'], parent_id=parent, type=11)
                self.assertEqual(path, f'/channels/{thread}/messages')
                text = body['content']
                self.assertEqual(body['allowed_mentions'], {'parse': []})
                step = steps[len(sent)]
                sent.append(text)
                mid = str(900009 + 2 * (len(sent) - 1))
                original, post, record = lifecycle_fixture(thread, mid, provider, self.ids, text)
                inputs[mid] = original
                if step in ('stop', 'clear'):
                    self.assertEqual(text, '!' + step)
                    post['content'] = stop_text if step == 'stop' else clear_text
                else:
                    marker = text.split()[-1]
                    self.assertTrue(marker.startswith('ADK_INSTANCE_'))
                    if fault != (step, 'witness'):
                        session = {'followup_turn': followup_key, 'post_clear_turn': post_clear_key}.get(step, 'node:original')
                        records.append({**record, 'session_key': session})
                        if fault == (step, 'wrong_turn_id'):
                            records[-1]['turn_id'] = f'discord:{thread}:900001'
                        if fault == (step, 'wrong_transcript_marker'):
                            records[-1]['assistant_message'] = 'different turn body'
                    if step == 'first_turn':
                        if provider == 'claude':
                            native = provider_home(self.root, provider) / 'projects/fixture/native-session.jsonl'
                            rows = [dict(type='user', sessionId='native-session', message={'content': text})]
                        else:
                            native = provider_home(self.root, provider) / 'sessions/rollout-probe-native.jsonl'
                            rows = [dict(type='session_meta', payload={'id': 'native'}),
                                    dict(type='response_item', payload=dict(type='message', role='user',
                                         content=[{'type': 'input_text', 'text': text}]))]
                        native.parent.mkdir(parents=True, exist_ok=True)
                        native.write_text(''.join(json.dumps(row) + '\n' for row in rows))
                        native.chmod(0o600)
                        with (self.root/'logs/dcserver.stdout.log').open('a') as log:
                            log.write(f'owner front handoff channel_id={thread} message_id={mid} delivered=true held=false at_ms=1\n')
                if fault == (step, 'reference'):
                    post['message_reference']['message_id'] = '900001'
                if fault == (step, 'unreferenced'):
                    del post['message_reference']
                if fault == (step, 'author'):
                    post['author']['id'] = self.ids['command_bot_token']
                if fault == (step, 'reaction') or (provider == 'claude' and step in ('followup_turn', 'post_clear_turn')):
                    inputs[mid]['reactions'] = []
                posts[mid] = [] if fault == (step, 'absent') else [post]
                visible_at[mid] = clock[0] + (evidence_delays or {}).get(step, 0)
                return inputs[mid]
            self.assertEqual(role, 'command')
            if '?after=' in path:
                read_fault('messages')
                mid = path.partition('?after=')[2].split('&')[0]
                return posts[mid] if clock[0] >= visible_at[mid] else []
            read_fault('original')
            return inputs[path.rsplit('/', 1)[1]]

        def open_request(request, timeout):
            clock[0] += request_seconds
            role = request.get_header('Authorization').removeprefix('Bot FAKE_SENTINEL_').removesuffix('_bot_token')
            path = request.full_url.removeprefix('https://discord.com/api/v10')
            data = discord(role, request.get_method(), path, json.loads(request.data or 'null'))
            response = io.BytesIO(json.dumps(data).encode())
            response.status = 200
            return response

        opener = contextlib.nullcontext(SimpleNamespace(open=open_request))
        with mock.patch.object(driver, 'admit', return_value=admitted), \
             mock.patch.object(rest, '_transport', return_value=opener), \
             mock.patch.object(driver, 'request_json', side_effect=transcript), \
             mock.patch.object(driver, 'preserve_instance_log', return_value={'status': 'SAVED'}), \
             mock.patch.object(driver.time, 'monotonic', side_effect=lambda: clock[0]), \
             mock.patch.object(driver.time, 'sleep', side_effect=lambda d: clock.__setitem__(0, clock[0] + d)):
            result = driver.run(self.fixture.base, self.root.name, provider, timeout,
                                rest_factory=lambda a, d: rest.Client(a, d, request=None if request_seconds else discord))
        if fault and fault[1].endswith('_once'):
            self.assertEqual(len(failed_reads), 1)
        return result, sent

    def test_thread_turn_is_observed_after_a_boot_log_larger_than_the_snapshot_bound(self):
        result, _ = self.observe_lifecycle(boot_log=b'boot line\n' * (1024*1024))
        self.assertEqual(result['status'], 'OBSERVED', result)

    def test_driver_archives_its_thread_after_the_last_step(self):
        for fault, steps in ((None, 5), (('stop', 'author'), 3)):
            archived = []
            with self.subTest(fault=fault):
                result, sent = self.observe_lifecycle(fault, archived=archived)
                self.assertEqual(len(sent), steps, result)
                self.assertEqual(archived, [steps])

    def test_thread_lifecycle_fail_closed(self):
        cases = (
            ('claude', 'followup_turn', 'absent', {}),
            ('claude', 'followup_turn', 'witness', {}),
            ('codex', 'followup_turn', 'wrong_turn_id', {}),
            ('codex', 'followup_turn', 'reaction', {}),
            ('claude', 'stop', 'absent', {}),
            ('claude', 'stop', 'reference', {}),
            ('claude', 'stop', 'unreferenced', {}),
            ('claude', 'stop', 'author', {}),
            ('claude', 'stop', 'text', {'stop_text': '지금 멈출 턴을 찾지 못했어요. 방금 끝났거나 곧 시작할 수 있으니, 계속 돌면 다시 눌러 주세요.'}),
            ('claude', 'stop', 'text', {'stop_text': '중단 미확인: 중지하고 있어요...'}),
            ('claude', 'stop', 'text', {'stop_text': '중지하고 있어요...'}),
            ('codex', 'stop', 'text', {'stop_text': 'holder 노드가 중지 키를 보냈어요.'}),
            ('codex', 'stop', 'text', {'stop_text': 'holder 노드가 중지 키를 보냈어요. 작업 종료 기록을 기다려요.'}),
            ('claude', 'clear', 'absent', {}),
            ('claude', 'clear', 'reference', {}),
            ('claude', 'clear', 'text', {
                'clear_text': '대기 메시지 수를 확인하지 못했어요.\n세션 정리를 아직 확인하지 못했어요.'}),
            ('claude', 'clear', 'text', {'clear_text': '세션을 초기화했어요.\n이전 세션의 종료를 확인하지 못했어요.'}),
            ('codex', 'clear', 'text', {'clear_text': '대화는 초기화했어요.\n세션 정리 실패'}),
            ('claude', 'clear', 'text', {
                'clear_text': '대화는 초기화했어요.\n이전 실행은 끝났지만 정리가 남아 있어요. 잠시 후 /clear를 다시 실행해 주세요.'}),
            ('claude', 'post_clear_turn', 'absent', {}),
            ('claude', 'post_clear_turn', 'witness', {}),
            ('codex', 'post_clear_turn', 'wrong_transcript_marker', {}),
            ('codex', 'post_clear_turn', 'reaction', {}),
        )
        phases = ('first_turn', 'followup_turn', 'stop', 'clear', 'post_clear_turn')
        for provider, stage, reason, texts in cases:
            with self.subTest(provider=provider, stage=stage, reason=reason, **texts):
                result, sent = self.observe_lifecycle((stage, reason), provider=provider, **texts)
                self.assertEqual(result['status'], f'FAIL({stage})')
                steps = result['lifecycle_steps']
                count = phases.index(stage) + 1
                self.assertEqual(tuple(steps), phases[:count])
                self.assertTrue(all(steps[phase]['ok'] for phase in phases[:count-1]))
                self.assertFalse(steps[stage]['ok'])
                self.assertEqual(len(sent), count)
                self.assertEqual(result['transmissions'], count + 1)

    def test_thread_lifecycle_records_all_success_steps(self):
        cases = (
            ('claude', '이미 중지 요청을 받았어요. 다시 보내지 않아요.', '대화는 초기화했어요.'),
            ('codex', '중지할 활성 턴이 없어요.', '대화 세션을 초기화했어요.'),
            ('codex', '작업을 멈춰 달라고 요청했어요. 멈추면 알려 드릴게요.', '대화는 초기화했어요.'),
        )
        for provider, stop, clear in cases:
            with self.subTest(provider=provider, stop=stop, clear=clear):
                result, sent = self.observe_lifecycle(provider=provider, stop_text=stop, clear_text=clear)
                self.assertEqual(result['status'], 'OBSERVED')
                steps = result.get('lifecycle_steps', {})
                self.assertEqual(tuple(steps), ('first_turn', 'followup_turn', 'stop', 'clear', 'post_clear_turn'))
                self.assertEqual(len(sent), 5)
                self.assertEqual(sent[2:4], ['!stop', '!clear'])
                self.assertEqual(len({sent[i].split()[-1] for i in (0, 1, 4)}), 3)
                self.assertEqual(result['transmissions'], 6)
                for index, step in enumerate(steps.values()):
                    self.assertTrue(step['ok'])
                    self.assertEqual(step['in'], str(900009 + 2 * index))
                    self.assertEqual(step['out'], [str(900010 + 2 * index)])
                self.assertIs(steps['followup_turn']['same_session'], True)
                self.assertEqual(steps['post_clear_turn']['api_session_key'], 'fresh')
                self.assertEqual((steps['stop']['text'], steps['clear']['text']), (stop, clear))

    def test_thread_lifecycle_reports_logical_session_key_without_requiring_rotation(self):
        result, _ = self.observe_lifecycle(provider='codex', followup_key='different', post_clear_key='different')
        self.assertEqual(result['status'], 'OBSERVED')
        self.assertIn('lifecycle_steps', result)
        self.assertIs(result['lifecycle_steps']['followup_turn']['same_session'], False)
        self.assertEqual(result['lifecycle_steps']['post_clear_turn']['api_session_key'], 'different')

    def test_thread_lifecycle_recovers_evidence_read_without_resending(self):
        for phase in ('followup_turn', 'post_clear_turn'):
            with self.subTest(phase=phase):
                result, sent = self.observe_lifecycle((phase, 'transcript_once'), provider='codex')
                self.assertEqual(result['status'], 'OBSERVED')
                self.assertEqual(result['transmission_attempts'], 6)
                self.assertEqual(len(sent), 5)
                self.assertIs(result['lifecycle_steps'][phase]['ok'], True)

    def test_thread_lifecycle_retries_discord_read_and_observes_reply(self):
        for phase in ('first_turn', 'followup_turn', 'stop', 'clear', 'post_clear_turn'):
            sources = ('messages',) if phase in ('stop', 'clear') else ('messages', 'original')
            for source in sources:
                with self.subTest(phase=phase, source=source):
                    result, sent = self.observe_lifecycle((phase, source + '_once'), provider='codex')
                    self.assertEqual(result['status'], 'OBSERVED')
                    step = result['lifecycle_steps'][phase]
                    self.assertTrue(step['ok'])
                    self.assertEqual((result if phase == 'first_turn' else step)['read_errors'], 1)
                    self.assertEqual((len(sent), result['transmission_attempts'], result['transmissions']), (5, 6, 6))

    def test_thread_lifecycle_read_outage_is_unevaluable_at_deadline(self):
        for phase, source, sent_count in (
                ('followup_turn', 'messages', 2), ('followup_turn', 'transcript', 2), ('stop', 'messages', 3),
                ('clear', 'messages', 4), ('post_clear_turn', 'original', 5)):
            with self.subTest(phase=phase, source=source):
                failures = []
                delay = 0 if source == 'messages' else 1
                result, sent = self.observe_lifecycle((phase, source + '_outage'), provider='codex', timeout=3,
                                                      failed_reads=failures, evidence_delays={phase: delay})
                self.assertTrue(result['status'].startswith('UNEVALUABLE('), result['status'])
                step = result['lifecycle_steps'][phase]
                self.assertFalse(step['ok'])
                self.assertIn(f'{source} read loss', step['observation_error'])
                self.assertEqual(failures, [1000.0 + index for index in range(delay, 3)])
                self.assertEqual(step['read_errors'], len(failures))
                self.assertEqual((len(sent), result['transmissions']), (sent_count, sent_count + 1))

    def test_thread_lifecycle_deadline_cutoff_after_clean_poll_stays_fail(self):
        for reason, delay, timeout, status, errors in (
                ('absent', 0, 4.5, 'FAIL(followup_turn)', None),
                ('absent', 0, 3, 'UNEVALUABLE(followup_turn)', 1),
                ('transcript_outage', 1, 6, 'UNEVALUABLE(followup_turn)', 2)):
            with self.subTest(reason=reason, timeout=timeout):
                result, _ = self.observe_lifecycle(('followup_turn', reason), timeout=timeout, request_seconds=.5,
                                                   evidence_delays={'followup_turn': delay})
                step = result['lifecycle_steps']['followup_turn']
                self.assertEqual((result['status'], step.get('read_errors')), (status, errors))
                self.assertEqual('observation_error' in step, errors is not None)

    def test_thread_lifecycle_recovers_read_without_masking_rejected_reply(self):
        result, sent = self.observe_lifecycle(('stop', 'messages_once'), stop_text='중지 실패')
        self.assertEqual(result['status'], 'FAIL(stop)')
        self.assertEqual(result['lifecycle_steps']['stop']['text'], '중지 실패')
        self.assertEqual(len(sent), 3)

    def test_thread_lifecycle_gets_remaining_time_after_first_turn(self):
        delays = {'first_turn': 250, 'followup_turn': 100, 'stop': 10, 'clear': 10, 'post_clear_turn': 120}
        for timeout, expected in ((600, 'OBSERVED'), (420, 'FAIL(post_clear_turn)')):
            with self.subTest(timeout=timeout):
                result, sent = self.observe_lifecycle(provider='codex', timeout=timeout, evidence_delays=delays)
                self.assertEqual(result['status'], expected)
                self.assertEqual(len(sent), 5)
                self.assertIs(result['lifecycle_steps']['post_clear_turn']['ok'], timeout == 600)

    def test_partial_transcript_completes_on_next_poll(self):
        driver, _, _ = self.modules()
        path = provider_home(self.root, 'claude') / 'projects/fixture/native-session.jsonl'
        def factory(admitted, deadline):
            child = self.client(admitted, deadline)
            messages = child.messages
            def observe(channel, after):
                rows = messages(channel, after)
                if after == '900009':
                    with path.open('a') as output:
                        output.write('\n{"type":"assistant"' if now[0] == 0 else '}\n\n')
                    if now[0] == 0:
                        rows[0]['id'] = '900011'
                return rows
            child.messages = observe
            return child
        now = [0]
        with mock.patch.object(driver.time, 'monotonic', side_effect=lambda: now[0]), \
             mock.patch.object(driver.time, 'sleep', side_effect=lambda delay: now.__setitem__(0, now[0]+delay)):
            result = self.execute(rest_factory=factory)
        self.assertEqual(result['status'], 'OBSERVED', result)
        self.assertEqual(result['transmissions'], 6)
        self.assertIn('900010', result['response_ids'])

    def test_normal_turn_accepts_delivery_after_hold(self):
        driver, _, _ = self.modules()
        log = (b'owner front handoff channel_id=900008 message_id=900009 delivered=false held=true at_ms=1\n'
               b'owner front handoff channel_id=900008 message_id=900009 delivered=true held=false at_ms=2\n')
        with mock.patch.object(driver, 'instance_log', return_value=log):
            result = self.execute(rest_factory=self.client)
        self.assertEqual(result['status'], 'OBSERVED', result)
        self.assertEqual(result['response_ids'], ['900010'])

    def test_waiting_followup_reserves_the_next_turn_for_the_selected_channel(self):
        driver, admission, rest = self.modules()
        deadline = time.monotonic() + 10
        admitted = admission.admit(self.fixture.base, self.root.name, deadline, request=self.request)
        direct = dict(id='900009', channel_id='900005', author={'id': '900003'})
        client = rest.Client(admitted, deadline, request=mock.Mock(return_value=direct))
        target = client.select_parent('codex')
        with mock.patch.object(driver.http.client, 'HTTPConnection') as http:
            conn = http.return_value
            response = conn.getresponse.return_value
            response.status = 200
            response.read.return_value = b'{"ok":true,"channel_id":"900005","status":"accepted","turn_id":"discord:900005:9223372036854775809"}'
            message = driver.queue_followup(client, 'codex', target, 'NEXT')
            self.assertEqual(message, '9223372036854775809')
            method, path, body, _ = conn.request.call_args.args
            self.assertEqual((method, path), ('POST', '/api/agents/codex/turn/start'))
            payload = json.loads(body)
            self.assertEqual((payload['provider'], payload['channel_id']), ('codex', target))
            self.assertEqual(payload['metadata']['interrupt_policy'], 'next_turn')
            self.assertIn('NEXT', payload['prompt'])
            with self.assertRaises(driver.InstanceError):
                driver.queue_followup(client, 'codex', '900004', 'NEXT')

    def test_busy_wake_requires_direct_handoffs_before_terminal(self):
        driver, _, _ = self.modules()
        def factory(admitted, deadline):
            client = self.client(admitted, deadline)
            messages = client.messages
            def observe(channel, after):
                rows = messages(channel, after)
                if posted:
                    rows.append(dict(rows[0], id='900012', content=posted[0]['origin_id']))
                return rows
            client.messages = observe
            return client
        for held in ('false','true'):
            posted = []
            def request(method, path, body, headers):
                self.assertEqual((method, path), ('POST','/api/agents/claude/turn/start'))
                posted.append(json.loads(body))
            log = ('owner front handoff channel_id=900008 message_id=900009 delivered=false held=true at_ms=0\n'
                   'owner front handoff channel_id=900008 message_id=900009 delivered=true held=false at_ms=1\n'
                   f'owner front handoff channel_id=900008 message_id=900011 delivered=true held={held} at_ms=3')
            with mock.patch.object(driver.http.client, 'HTTPConnection') as http, \
                 mock.patch.object(driver, 'instance_log', return_value=log.encode()), \
                 mock.patch.object(driver.time, 'time_ns', return_value=2000000):
                http.return_value.request.side_effect = request
                response = http.return_value.getresponse.return_value
                response.status = 200
                response.read.return_value = b'{"ok":true,"channel_id":"900008","turn_id":"discord:900008:900011"}'
                result = self.execute(rest_factory=factory, busy_wake=True)
            self.assertEqual([item['source'] for item in posted], ['wake-watch'])
            self.assertEqual(result['status']=='OBSERVED', held=='false', result)
            self.assertNotIn('lifecycle_steps', result)
            self.assertEqual(result.get('first_wait_ms'), 1 if held=='false' else None)

    def test_one_allowed_bot_turn_uses_current_instance_and_author_adapter(self):
        driver,_,_=self.modules()
        result=self.execute(rest_factory=self.client)
        self.assertEqual(result['status'],'OBSERVED')
        self.assertEqual(result['input_source'],'allowed_bot')
        self.assertEqual(result['admission']['user_msg_id'],900009)
        self.assertEqual(result['transmissions'],6)
        encoded=json.dumps(result)
        for token in self.tokens.values():self.assertNotIn(token.decode(),encoded)
        self._codex_observed_requires_exact_turn_input_completion_and_transcript()

    def test_channel_input_requires_its_hc_session_even_when_reused(self):
        self._channel_launch_cases("claude", (
            "reused", "both", "both_missing", "both_timeout", "no_response", "wrong_bot", "other_turn",
            "no_assistant", "missing", "wrong_channel", "wrong_session", "ambiguous", "no_operation",
        ))

    def test_codex_channel_requires_its_own_hc_session(self):
        self._channel_launch_cases("codex", ("reused", "missing", "claude_session"))

    def test_codex_writer_not_ready_waits_for_observed_turn(self):
        self._channel_launch_cases("codex", ("writer_not_ready",))

    def _channel_launch_cases(self, provider, cases):
        from types import SimpleNamespace
        driver, _, rest = self.modules()
        client_type = rest.Client
        parent, foreign = self.manifest["profile"]["channels"]
        if provider == "codex":
            parent, foreign = foreign, parent
        message, response = "900011", "900012"
        nonce, session = "a" * 32, f"private-{provider}-trial"
        key = f"{provider}/fixture/node:" + session
        output = self.root / "logs/dcserver.stdout.log"
        for case in cases:
            with self.subTest(case=case):
                manifest = copy.deepcopy(self.manifest)
                if provider == "codex":
                    manifest["codex_login"] = {}
                admitted = SimpleNamespace(manifest=manifest, run=self.record, observed=self.observed)
                output.write_text("")
                live = dict(adk_provider="claude" if case == "claude_session" else provider,
                            adk_channel=foreign if case == "wrong_channel" else parent,
                            adk_logical="other" if case == "wrong_session" else session,
                            adk_op="" if case == "no_operation" else nonce)

                def terminals(manifest, labels, deadline):
                    if labels["adk_channel"] == "900008":
                        self.assertEqual(labels["adk_parent"], parent)
                        return [dict(address="t2", labels={**labels, "adk_op": "b" * 32})]
                    if case in ("missing", "both_missing"):
                        return []
                    return [dict(address=address, labels=live)
                            for address in (["t1", "t3"] if case == "ambiguous" else ["t1"])]

                sent, clients, now = [], [], [1000.0]
                both = case.startswith("both")
                thread = self.client(admitted, None)

                def discord(role, method, path, body=None):
                    if both and (role, method, path) == ("notify", "PATCH", "/channels/900008"):
                        return {"id": "900008", "thread_metadata": body}
                    if both and path == f"/channels/{parent}/threads":
                        return {"id":"900008", "type":11, "parent_id":parent, "owner_id":self.ids["notify_bot_token"]}
                    if both and path == "/channels/900008/messages":
                        return {"id":thread.send_prompt("900008", body["content"]), "channel_id":"900008",
                                "author":{"id":self.ids["notify_bot_token"]}}
                    if both and path.startswith("/channels/900008/messages?after="):
                        return thread.messages("900008", path.partition("?after=")[2].split("&")[0])
                    if both and path.startswith("/channels/900008/messages/"):
                        return thread.message("900008", path.rsplit("/", 1)[1])
                    if method == "POST":
                        self.assertEqual((role, path), ("notify", f"/channels/{parent}/messages"))
                        sent.append(body["content"].split()[-1])
                        if case == "writer_not_ready":
                            with output.open("a") as stream:
                                print("WARN adk_chat::input::start::intake_turn::host_refusal: "
                                      f"session turn refused: o_writer_not_ready channel_id={parent}", file=stream)
                        return {"id": message, "channel_id": parent, "author": {"id": self.ids["notify_bot_token"]}}
                    if provider == "codex" and path == f"/channels/{parent}/messages/{message}":
                        return {"id": message, "channel_id": parent, "content": sent[0],
                                "author": {"id": self.ids["notify_bot_token"]},
                                "reactions": [{"count": 1, "emoji": {"id": None, "name": "✅"}}]}
                    self.assertEqual((role, path), ("command", f"/channels/{parent}/messages?after={message}&limit=100"))
                    if case == "writer_not_ready" and now[0] == 1000:
                        return []
                    return [] if case in ("no_response", "both_timeout") else [{"id": response, "type": 0, "channel_id": parent,
                        "author": {"id": self.ids["codex_bot_token" if case == "wrong_bot" else f"{provider}_bot_token"],
                                   "bot": True}, "content": sent[0]}]

                def factory(identity, deadline):
                    clients.append(client_type(identity, deadline, request=discord))
                    return clients[-1]

                def transcript(url, deadline, *, max_body_bytes):
                    self.assertEqual(url, manifest["api"]["self_url"] + f"/api/agents/{provider}/transcripts?limit=10")
                    if case == "writer_not_ready" and now[0] == 1000:
                        return {"agent_id": provider, "transcripts": []}
                    return {"agent_id": provider, "transcripts": [{"provider": provider, "channel_id": parent,
                        "turn_id": f"discord:{parent}:{'900007' if case == 'other_turn' else message}",
                        "session_key": key, "user_message": sent[0],
                        "assistant_message": "" if case == "no_assistant" else sent[0]}, *self.claude_transcripts]}

                with mock.patch.object(driver, "live_terminals", side_effect=terminals), \
                     mock.patch.object(driver, "admit", side_effect=[admitted, driver.IdentityRefused("already admitted")]), \
                     mock.patch.object(driver, "request_json", side_effect=transcript), \
                     mock.patch.object(driver.discord_rest, "Client", side_effect=factory), \
                     mock.patch.object(driver.time, "monotonic", side_effect=lambda: now[0]), \
                     mock.patch.object(driver.time, "sleep", side_effect=lambda seconds: now.__setitem__(0, now[0]+seconds)), \
                     contextlib.redirect_stdout(io.StringIO()) as captured:
                    rc = driver.main(["--instance", self.root.name, "--provider", provider,
                                      "--timeout", "130" if case == "both_missing" else "2",
                                      "--input-target", "both" if both else "channel"])
                result = json.loads(captured.getvalue())
                if both:
                    self.assertEqual(rc == 0, case == "both")
                    channel, reply = result["observations"]["channel"], result["observations"]["thread"]
                    if case == "both_missing":
                        self.assertEqual(result["status"], "UNEVALUABLE(hc_session)")
                    elif case == "both":
                        self.assertTrue(channel["hc_session"])
                    if case == "both_timeout":
                        self.assertEqual(channel["status"], "UNEVALUABLE(response)")
                        self.assertEqual((reply["status"], reply["transmissions"]), ("UNEVALUABLE(timeout)", 0))
                    else:
                        self.assertEqual(reply["status"], "OBSERVED")
                        self.assertEqual(reply["admission"]["thread_id"], 900008)
                        self.assertEqual(set(reply["lifecycle_steps"]),
                                         {"first_turn", "followup_turn", "stop", "clear", "post_clear_turn"})
                    self.assertNotIn("lifecycle_steps", channel)
                    continue
                self.assertEqual((result.get("input_target"), result.get("channel_id"), result.get("message_id")),
                                 ("channel", parent, message))
                self.assertNotIn("thread_id", result)
                self.assertNotIn("lifecycle_steps", result)
                self.assertEqual((result["transmissions"], len(sent)), (1, 1))
                self.assertEqual(rc == 0, case in ("reused", "writer_not_ready"))
                self.assertEqual(result["status"] == "OBSERVED", rc == 0)
                if rc == 0:
                    self.assertEqual(result["response_ids"], [response])
                    self.assertEqual(result["admission"]["turn_id"], f"discord:{parent}:{message}")
                    self.assertTrue(result["hc_session"])
                    self.assertNotIn(nonce, captured.getvalue())
                elif case in ("missing", "claude_session", "ambiguous", "no_operation", "wrong_channel", "wrong_session"):
                    self.assertEqual(result["status"], "UNEVALUABLE(hc_session)")
                elif case == "no_response":
                    self.assertEqual(result["status"], "UNEVALUABLE(response)")
                    self.assertNotIn("response_ids", result)
                for refused in (foreign, "987654"):
                    with self.assertRaises(driver.InstanceError):
                        clients[0].send_prompt(refused, "forbidden")

    def test_both_inputs_observe_distinct_turns_under_one_instance_identity(self):
        parent = self.manifest["profile"]["channels"][0]

        def factory(admitted, deadline):
            client = self.client(admitted, deadline)
            client.select_parent = lambda provider: parent
            thread_prompt = client.send_prompt

            def send(channel, text):
                if channel != parent:
                    return thread_prompt(channel, text)
                client.marker = text.split()[-1]
                self.claude_transcripts[:] = [dict(provider="claude", channel_id=parent,
                    turn_id=f"discord:{parent}:900011", session_key="claude/fixture/node:parent",
                    user_message=client.marker, assistant_message=client.marker)]
                return "900011"

            client.send_prompt = send
            return client

        result = self.execute(input_target="both", rest_factory=factory)
        self.assertEqual(result["status"], "OBSERVED")
        self.assertEqual(result["transmissions"], 7)
        channel, thread = result["observations"]["channel"], result["observations"]["thread"]
        self.assertEqual(channel["admission"]["turn_id"], f"discord:{parent}:900011")
        self.assertEqual(channel["response_ids"], ["900012"])
        self.assertEqual(thread["admission"]["thread_id"], 900008)
        self.assertEqual(thread["response_ids"], ["900010"])

    def test_run_uses_manifest_observation_window_and_shorter_caller_limit(self):
        from types import SimpleNamespace
        driver, _, _ = self.modules()
        for provider, opt_in, timeout, expected in [
                ('claude', False, 600, 120), ('claude', True, 600, 300), ('claude', True, 7, 7),
                ('codex', True, 600, 300), ('codex', True, 7, 7)]:
            with self.subTest(provider=provider, opt_in=opt_in, timeout=timeout):
                now, deadlines = [1000.0], []
                manifest = copy.deepcopy(self.manifest)
                if opt_in:manifest[f'{provider}_login'] = {}
                def factory(admitted, deadline):
                    deadlines.append(deadline)
                    child = self.client(admitted, deadline)
                    child.messages = lambda *args: []
                    return child
                with mock.patch.object(driver, 'admit', return_value=SimpleNamespace(manifest=manifest, run=self.record)), \
                     mock.patch.object(driver.time, 'monotonic', side_effect=lambda: now[0]), \
                     mock.patch.object(driver.time, 'sleep', side_effect=lambda seconds: now.__setitem__(0, now[0]+seconds)), \
                     mock.patch.object(driver, 'preserve_instance_log', return_value={'status': 'SAVED'}):
                    result = driver.run(self.fixture.base, self.root.name, provider, timeout,
                                        rest_factory=factory)
                self.assertEqual(deadlines, [1000+timeout])
                self.assertEqual(now[0], 1000+expected)
                self.assertEqual(result['status'], 'UNEVALUABLE(observation)')
                self.assertEqual(result['transmissions'], 2)

    def test_default_cli_accepts_opt_in_response_after_180_seconds(self):
        import contextlib, io
        from types import SimpleNamespace
        driver, _, _ = self.modules()
        now, deadlines = [1000.0], []
        manifest = {**self.manifest, 'claude_login': {}}
        def factory(admitted, deadline):
            deadlines.append(deadline)
            child = self.client(admitted, deadline)
            messages = child.messages
            child.messages = lambda *args: messages(*args) if now[0] >= 1210 else []
            return child
        output = io.StringIO()
        with mock.patch.object(driver, 'admit', return_value=SimpleNamespace(manifest=manifest, run=self.record)), \
             mock.patch.object(driver.time, 'monotonic', side_effect=lambda: now[0]), \
             mock.patch.object(driver.time, 'sleep', side_effect=lambda seconds: now.__setitem__(0, now[0]+seconds)), \
             mock.patch.object(driver.discord_rest, 'Client', side_effect=factory), \
             mock.patch.object(driver, 'preserve_instance_log', return_value={'status': 'SAVED'}), \
             contextlib.redirect_stdout(output):
            code = driver.main(['--instance', self.root.name, '--provider', 'claude'])
        self.assertEqual(code, 0)
        self.assertEqual(deadlines, [1600])
        self.assertEqual(now[0], 1210)
        self.assertEqual(json.loads(output.getvalue())['response_ids'], ['900010'])

    def test_non_opt_in_observed_output(self):
        result = self.execute(rest_factory=self.client)
        lifecycle = result.pop('lifecycle_steps')
        self.assertEqual(tuple(lifecycle), ('first_turn', 'followup_turn', 'stop', 'clear', 'post_clear_turn'))
        self.assertTrue(all(step['ok'] for step in lifecycle.values()))
        self.assertEqual({k:v for k,v in result.items() if k not in ('attempt_file', 'attempt_log')}, {
            'status':'OBSERVED', 'input_source':'allowed_bot', 'human_input_coverage':False,
            'instance_id':self.root.name, 'nonce':self.record['nonce'], 'head':self.manifest['head'],
            'authors':self.manifest['profile']['bots'], 'transmissions':6, 'transmission_attempts':6,
            'input_target':'thread', 'transcript_persisted':True, 'completion_mark':'✅', 'hc_session':True,
            'thread_id':'900008', 'message_id':'900009', 'response_ids':['900010'],
            'admission':{
                'provider':'claude', 'channel_id':900008, 'thread_id':900008,
                'logical_channel_id':int(self.manifest['profile']['channels'][0]),
                'request_owner_user_id':900003, 'user_msg_id':900009,
                'turn_id':'discord:900008:900009', 'session_id':'native-session',
                'output_path':str(provider_home(self.root, 'claude') / 'projects/fixture/native-session.jsonl'),
            },
        })

    def test_codex_host_refusal_ends_observation_without_waiting(self):
        from types import SimpleNamespace
        driver, _, _ = self.modules()
        manifest = {**self.manifest, "codex_login": {}}
        admitted = SimpleNamespace(manifest=manifest, run=self.record)
        other, target = manifest["profile"]["channels"]
        log = self.root / "logs/dcserver.stdout.log"
        prefix = "WARN adk_chat::input::start::intake_turn::host_refusal: session turn refused: "
        client = mock.Mock()
        client.select_parent.return_value = target
        client.messages.return_value = []

        def send(channel, prompt):
            if rotate:
                log.rename(log.with_suffix(".old"))
            with log.open("a") as output:
                output.write(f"{prefix}provider_unsupported(codex) channel_id={other}\n")
                output.write(f"{prefix}host_unconfigured channel_id={channel}\n")
            return "900009"

        client.send_prompt.side_effect = send
        for rotate in (False, True):
            with self.subTest(rotate=rotate), mock.patch.object(driver, "admit", return_value=admitted), \
                 mock.patch.object(driver, "request_json", return_value={"transcripts": []}), \
                 mock.patch.object(driver.time, "sleep", side_effect=AssertionError("waited after refusal")):
                log.write_text(f"{prefix}executor_not_wired channel_id={target}\n" * 3)
                result = driver.run(self.fixture.base, self.root.name, "codex", 420, input_target="both",
                                    rest_factory=lambda *_: client)
                self.assertEqual(result["status"], "UNEVALUABLE(host_unconfigured)")
                self.assertEqual(result["observation_error"], "host_unconfigured")
                self.assertEqual(result["transmissions"], 1)

    def test_permanent_notice_ends_only_its_own_input_and_preserves_each_attempt(self):
        driver, _, _ = self.modules()
        saved = []
        cases = [(None, mid) for mid in ("900009", "900011", "900017")]
        cases.extend((wrong, "900009") for wrong in
                     ("input", "author", "class", "other_log", "notice", "provider", "channel", "both", "large", "startup"))
        for wrong, mid in cases:
            with self.subTest(wrong=wrong, mid=mid):
                def factory(admitted, deadline):
                    child = self.client(admitted, deadline)
                    real_rows = child.messages
                    if wrong == "both":
                        child.select_parent = lambda provider: self.manifest['profile']['channels'][0]
                        child.create_thread = lambda *args: self.fail("second target started after permanent refusal")
                    def rows(target, message):
                        if wrong is None and message != mid:
                            return real_rows(target, message)
                        notice = str(int(message) + 7)
                        recorded = str(int(notice)-1) if wrong == "notice" else notice
                        channel = str(int(target)-1) if wrong == "channel" else target
                        provider = "codex" if wrong == "provider" else "claude"
                        prefix = 'WARN untrusted::sink: observed INFO ' if wrong == "other_log" else '2026-12-21T04:00:00Z INFO '
                        blocked = wrong in (None, "both", "large", "startup")
                        stage = "result=transient channel_id={} reason=WriterStarting" if wrong == "startup" else "result=writer_blocked channel_id={} reason=gateway_lost"
                        refusal = "startup_failed" if wrong == "startup" else "gateway_lost"
                        input_id = str(int(message) - 1) if wrong == "input" else message
                        kind = "transient" if wrong == "class" else "permanent"
                        with (self.root / "logs/dcserver.stdout.log").open("a") as log:
                            if wrong == "large":
                                log.write("x" * (8 * 1024 * 1024 + 1) + "\n")
                            log.write(f'INFO adk_base::logging::intake_stage: intake_stage msg_id={message} stage=route {stage.format(target)}\n')
                            log.write(f'{prefix}adk_chat::input::dispatch::notice: intake_notice_posted provider="{provider}" channel_id={channel} input_id={input_id} notice_id={recorded} reason="{refusal}" reason_class="{kind}" notice_kind="blocked"\n')
                        posted = {"id":notice, "channel_id":target,
                                  "author":{"bot":True, "id":admitted.manifest["profile"]["bots"]["codex" if wrong == "author" else "claude"]},
                                  "content":"⛔ 실행 조건을 확인할 수 없습니다: 권한 상실. 잘못된 노드에 새 세션을 만들지 않도록 turn을 시작하지 않았습니다."}
                        return [posted] + ([] if blocked else real_rows(target, message))
                    child.messages = rows
                    return child

                elapsed = 0.0

                def advance(seconds):
                    nonlocal elapsed
                    elapsed += seconds

                with mock.patch.object(driver.time, "monotonic", side_effect=lambda: elapsed), \
                     mock.patch.object(driver.time, "sleep", side_effect=advance):
                    result = self.execute(rest_factory=factory, input_target="both" if wrong == "both" else "thread")
                blocked = wrong in (None, "both", "large", "startup")
                self.assertEqual(result["status"], "UNEVALUABLE(intake_blocked)" if blocked else "OBSERVED")
                obs = result
                if wrong == "both":
                    obs = result["observations"]["channel"]
                    self.assertEqual(result["observations"]["thread"]["transmissions"], 0)
                if blocked:
                    self.assertEqual(elapsed, 0)
                    self.assertEqual(obs["blocked_reason"], "startup_failed" if wrong == "startup" else "gateway_lost")
                    self.assertEqual(obs["notice_id"], str(int(mid) + 7))
                paths = [self.root / result["attempt_file"], self.root / result["attempt_log"]]
                for path in paths:
                    self.assertNotIn(path, saved)
                    self.assertEqual(path.stat().st_mode & 0o777, 0o600)
                    saved.append(path)
                evidence = json.loads(paths[0].read_text())
                self.assertEqual(evidence["status"], result["status"])
                facts = [json.loads(line) for line in paths[1].read_text().splitlines()]
                self.assertIn((mid, "WriterStarting" if wrong == "startup" else "gateway_lost"), [(r.get("msg_id"), r.get("reason")) for r in facts])
                if blocked:
                    self.assertIn((mid, obs["notice_id"]), [(r.get("input_id"), r.get("notice_id")) for r in facts])
        self.assertTrue(all(p.exists() for p in saved))

    def test_login_attempt_keeps_input_evidence_past_the_log_bound(self):
        from dataclasses import replace
        driver, admission, _ = self.modules()
        admitted = admission.admit(self.fixture.base, self.root.name, time.monotonic()+10, request=self.request)
        manifest = copy.deepcopy(admitted.manifest)
        manifest['claude_login'] = {'mode': 'default_active', 'account_slot': 3,
            'login_home': str(self.fixture.home), 'config_dir': str(self.root/'home/.adk/profiles/claude/test-claude'),
            'cli': str(self.fixture.home/'.local/share/claude/fixture')}
        def factory(admitted, deadline):
            child = self.client(admitted, deadline)
            send = child.send_prompt
            def large(target, text):
                message = send(target, text)
                with (self.root/'logs/dcserver.stdout.log').open('a') as log:
                    log.write('x' * (8 * 1024 * 1024 + 1) + '\n')
                    log.write(f'INFO adk_base::logging::intake_stage: intake_stage msg_id={message} stage=route result=local channel_id={target}\n')
                return message
            child.send_prompt = large
            return child
        with mock.patch.object(driver, 'admit', return_value=replace(admitted, manifest=manifest)):
            result = self.execute(rest_factory=factory)
        self.assertEqual(result['log_capture']['status'], 'REFUSED')
        path = self.root/result['attempt_log']
        self.assertEqual(path.stat().st_mode & 0o777, 0o600)
        facts = [json.loads(line) for line in path.read_text().splitlines()]
        self.assertIn((result['message_id'], 'route'), [(r.get('msg_id'), r.get('stage')) for r in facts])

    def test_driver_preserves_log_only_after_an_explicit_login_turn(self):
        from dataclasses import replace
        driver, admission, _ = self.modules()
        with mock.patch.object(driver, 'preserve_instance_log') as capture:
            result = self.execute(rest_factory=self.client)
        self.assertEqual(result['status'], 'OBSERVED')
        self.assertNotIn('log_capture', result)
        capture.assert_not_called()
        admitted = admission.admit(self.fixture.base, self.root.name, time.monotonic()+10, request=self.request)
        manifest = copy.deepcopy(admitted.manifest)
        manifest['claude_login'] = {'mode': 'default_active', 'account_slot': 3,
            'login_home': str(self.fixture.home), 'config_dir': str(self.root/'home/.adk/profiles/claude/test-claude'),
            'cli': str(self.fixture.home/'.local/share/claude/fixture')}
        log = (self.root/'logs/dcserver.stdout.log').read_text()
        with mock.patch.object(driver, 'admit', return_value=replace(admitted, manifest=manifest)):
            result = self.execute(rest_factory=self.client)
        self.assertEqual(result['status'], 'OBSERVED')
        self.assertEqual(result['log_capture']['status'], 'SAVED')
        self.assertEqual((self.root/result['log_capture']['path']).read_text(), log)

        manifest["codex_login"] = {}
        with mock.patch.object(driver, "child_environment"):
            first = driver.preserve_instance_log(manifest, "codex")
            second = driver.preserve_instance_log(manifest, "codex")
        paths = {first["path"], second["path"], result["log_capture"]["path"]}
        self.assertEqual(len(paths), 3)
        self.assertTrue(first["path"].startswith("outputs/codex-"))
        for path in paths:
            self.assertEqual((self.root/path).read_text(), log)

    def test_completed_turn_before_first_poll(self):
        driver, _, _ = self.modules()
        with mock.patch.object(driver, 'MAX_OBSERVE_SECONDS', .05):
            result = self.execute(rest_factory=self.client)
        self.assertEqual(result['status'], 'OBSERVED')
        self.assertEqual(result['response_ids'], ['900010'])
        self.assertEqual(result['admission']['session_id'], 'native-session')

    def test_response_without_matching_admission_is_unevaluable(self):
        def factory(admitted,deadline):
            child=self.client(admitted,deadline);original=child.send_prompt
            def send(channel,text):
                result=original(channel,text)
                (self.root/'logs/dcserver.stdout.log').write_text(
                    'owner front handoff channel_id=900008 message_id=7 delivered=true held=false at_ms=1\n')
                return result
            child.send_prompt=send;return child
        driver,_,_=self.modules()
        with mock.patch.object(driver,'MAX_OBSERVE_SECONDS',.03):
            result=self.execute(rest_factory=factory)
        self.assertEqual(result['status'],'UNEVALUABLE(observation)')
        with mock.patch.object(driver, 'MAX_OBSERVE_SECONDS', .03), \
             mock.patch.object(driver, 'request_json', return_value={'agent_id':'claude', 'transcripts':[]}):
            result = self.execute(rest_factory=self.client)
        self.assertEqual(result['status'],'UNEVALUABLE(observation)')

    def test_uncertain_thread_mutation_is_not_reported_as_zero_transmissions(self):
        _,_,rest=self.modules()
        child=mock.Mock();child.create_thread.side_effect=TimeoutError('synthetic response loss')
        result=self.execute(rest_factory=lambda *args:child)
        self.assertEqual(result['status'],'UNEVALUABLE(observation)')
        self.assertIn('synthetic response loss', result['observation_error'])
        self.assertIsNone(result['transmissions'])
        self.assertEqual(result['transmission_attempts'],1)
        child.create_thread.side_effect = TimeoutError()
        result = self.execute(rest_factory=lambda *args: child)
        self.assertIn('TimeoutError', result['observation_error'])

    def test_ambiguous_session_cannot_prove_admission(self):
        driver, _, _ = self.modules()
        other = provider_home(self.root, 'claude') / 'projects/other/native-session.jsonl'
        other.parent.mkdir(parents=True)
        def factory(admitted, deadline):
            child = self.client(admitted, deadline)
            send = child.send_prompt
            def duplicate(channel, text):
                fixture_json(self.root, other, dict(type='user', sessionId='native-session', message={'content':text}))
                return send(channel, text)
            child.send_prompt = duplicate
            return child
        with mock.patch.object(driver, 'MAX_OBSERVE_SECONDS', .05):
            self.assertEqual(self.execute(rest_factory=factory)['status'], 'UNEVALUABLE(observation)')

    def test_foreign_delivery_or_transcript_cannot_stand_in_for_admission(self):
        driver, _, _ = self.modules()
        for fault in ('thread', 'session', 'assistant', 'marker'):
            with self.subTest(axis=fault):
                def factory(admitted, deadline):
                    child = self.client(admitted, deadline)
                    send = child.send_prompt
                    def foreign(channel, text):
                        result = send(channel, text)
                        if fault == 'thread':
                            log = self.root/'logs/dcserver.stdout.log'
                            log.write_text(log.read_text().replace(channel, '77'))
                        else:
                            path = provider_home(self.root, 'claude')/'projects/fixture/native-session.jsonl'
                            fixture_json(self.root, path, dict(type='assistant' if fault == 'assistant' else 'user',
                                sessionId='foreign' if fault == 'session' else 'native-session',
                                message={'content':'foreign' if fault == 'marker' else text}))
                        return result
                    child.send_prompt = foreign
                    return child
                with mock.patch.object(driver, 'MAX_OBSERVE_SECONDS', .02):
                    self.assertEqual(self.execute(rest_factory=factory)['status'], 'UNEVALUABLE(observation)')

    def test_foreign_or_unsettled_original_cannot_prove_admission(self):
        driver, _, _ = self.modules()
        for change in [{'id':'77'}, {'channel_id':'77'}, {'author':{'id':'77'}}, {'content':'unrelated'},
                       {'reactions':[]}, {'reactions':[{'emoji':{'id':None, 'name':'✅'}, 'count':2}]}]:
            with self.subTest(change=change):
                def factory(admitted, deadline):
                    child = self.client(admitted, deadline)
                    child.message = lambda *_: {**child.original, **change}
                    return child
                with mock.patch.object(driver, 'MAX_OBSERVE_SECONDS', .02):
                    self.assertEqual(self.execute(rest_factory=factory)['status'], 'UNEVALUABLE(observation)')

    def test_coherent_operating_id_and_notify_role_mismatch_are_refused(self):
        driver,admission,_=self.modules()
        from scripts.dev_instance.manifest import declared_manifest,receipt_for
        from scripts.dev_instance.config import build_config,build_org
        def declare(profile):
            self.manifest=declared_manifest(self.fixture.base,self.root.name,self.fixture.worktree,
                self.manifest['head'],profile,self.manifest['api']['port'],self.manifest['postgres']['port'])
            fixture_json(self.root,'manifest.json',self.manifest)
            fixture_json(self.root,'receipt.json',receipt_for(self.manifest))
            fixture_json(self.root,'config/agentdesk.yaml',build_config(self.root,profile,
                self.manifest['api']['port'],self.manifest['postgres']['port'],self.root.name))
            fixture_json(self.root,'config/org.yaml',build_org(self.root,profile))
        original=copy.deepcopy(self.manifest['profile'])
        for case,value in [('production',min(admission.OPERATING_BOT_IDS, key=int)),('notify mismatch','900007')]:
            with self.subTest(case=case):
                profile=copy.deepcopy(original);profile['bots']['driver']=value;declare(profile)
                factory=mock.Mock()
                with mock.patch.object(driver,'load_assertions') as imported:
                    self.assertEqual(self.execute(rest_factory=factory)['status'],'UNEVALUABLE(identity)')
                factory.assert_not_called();imported.assert_not_called()
        declare(original)
        operating_command_id='900046'
        self.ids['command_bot_token']=operating_command_id
        next(row for row in self.observed if row['name']=='command_bot_token')['application_id']=operating_command_id;self.write_record()
        with mock.patch.object(admission,'OPERATING_BOT_IDS',
                               admission.OPERATING_BOT_IDS | {operating_command_id}):
            with self.assertRaises(admission.IdentityRefused):
                admission.admit(self.fixture.base,self.root.name,time.monotonic()+10,request=self.request)

    def test_rest_fixed_endpoint_roles_mentions_and_no_cleanup_authority(self):
        _,admission,rest=self.modules()
        admitted=admission.admit(self.fixture.base,self.root.name,time.monotonic()+10,request=self.request)
        calls=[]
        def request(role,method,path,body=None):
            calls.append((role,method,path,body))
            if path.endswith('/threads'):
                return {'id':'900008','parent_id':'900004','owner_id':'900003','type':11}
            if method=='POST':return {'id':'900009','channel_id':'900008','author':{'id':author}}
            return []
        client=rest.Client(admitted,time.monotonic()+10,request=request)
        author = '900003'
        thread=client.create_thread('900004');client.send_prompt(thread,'DISPATCH:synthetic')
        self.assertEqual(client.messages(thread,'900009'),[])
        self.assertEqual([row[:2] for row in calls],[('notify','POST'),('notify','POST'),('command','GET')])
        self.assertEqual(calls[0][3]['type'],11)
        self.assertEqual(calls[1][3]['allowed_mentions'],{'parse':[]})
        self.assertFalse(hasattr(client,'delete_message'));self.assertFalse(hasattr(client,'archive'))
        with self.assertRaises(Exception):client.send_prompt('123456','foreign')
        self.assertEqual(len(calls),3)
        author = '900002'
        with self.assertRaisesRegex(rest.InstanceError, 'input message identity mismatch'):
            client.send_prompt(thread, 'DISPATCH:foreign')

    def test_current_metadata_is_required_even_for_the_same_credential_value(self):
        _,admission,_=self.modules()
        path=self.root/'credential/command_bot_token'
        path.rename(self.root/'credential/old-synthetic')
        path.write_bytes(self.tokens['command_bot_token']);path.chmod(0o600)
        (self.root/'credential/old-synthetic').unlink()
        with self.assertRaises(admission.IdentityRefused):
            admission.admit(self.fixture.base,self.root.name,time.monotonic()+10,request=self.request)

    def test_coherent_operating_four_app_identities_are_never_admitted(self):
        _,admission,_=self.modules()
        from scripts.dev_instance.manifest import declared_manifest,receipt_for
        from scripts.dev_instance.config import build_config,build_org
        original=copy.deepcopy(self.manifest['profile']);original_ids=dict(self.ids)
        for name in sorted(self.ids):
            with self.subTest(credential=name):
                self.ids=dict(original_ids);self.ids[name]=dict(zip(sorted(self.ids),sorted(admission.OPERATING_BOT_IDS)))[name]
                profile=copy.deepcopy(original)
                for role,key in [('claude','claude_bot_token'),('codex','codex_bot_token'),('driver','notify_bot_token')]:
                    profile['bots'][role]=self.ids[key]
                self.manifest=declared_manifest(self.fixture.base,self.root.name,self.fixture.worktree,
                    self.manifest['head'],profile,self.manifest['api']['port'],self.manifest['postgres']['port'])
                for relative,data in [('manifest.json',self.manifest),('receipt.json',receipt_for(self.manifest)),
                    ('config/agentdesk.yaml',build_config(self.root,profile,self.manifest['api']['port'],
                        self.manifest['postgres']['port'],self.root.name)),('config/org.yaml',build_org(self.root,profile))]:
                    fixture_json(self.root,relative,data)
                self.record['identities']=[{'name':key,'application_id':self.ids[key],
                    **identity._credential(self.root,key)[0]} for key in sorted(self.ids)]
                self.write_record()
                with self.assertRaises(admission.IdentityRefused):
                    admission.admit(self.fixture.base,self.root.name,time.monotonic()+10,request=self.request)

    def test_assertion_author_overrides_are_scoped_after_admission(self):
        driver,admission,_=self.modules()
        admitted=admission.admit(self.fixture.base,self.root.name,time.monotonic()+10,request=self.request)
        module=importlib.import_module('scripts.e2e.tui_relay.assertions')
        before=(module.OUR_BOT_ID,module.PROVIDER_BOT_IDS)
        with driver.load_assertions(admitted.manifest['profile']['bots']) as configured:
            self.assertEqual(configured.OUR_BOT_ID,'900003')
            self.assertEqual(configured.PROVIDER_BOT_IDS,{'claude':'900001','codex':'900002'})
        self.assertEqual((module.OUR_BOT_ID,module.PROVIDER_BOT_IDS),before)

    def test_http_transport_reads_only_role_credentials_and_fixed_discord_url(self):
        _,admission,rest=self.modules()
        admitted=admission.admit(self.fixture.base,self.root.name,time.monotonic()+10,request=self.request)
        import io
        seen=[]
        def open_request(request,timeout):
            seen.append((request.full_url,request.get_method(),request.get_header('Authorization')))
            if request.get_method()=='POST':
                data={'id':'900008','parent_id':'900004','owner_id':'900003','type':11}
            else:data=[]
            response=io.BytesIO(json.dumps(data).encode());response.status=200
            return response
        with mock.patch.object(rest,'_transport') as transport:
            transport.return_value.__enter__.return_value.open.side_effect=open_request
            client=rest.Client(admitted,time.monotonic()+10)
            thread=client.create_thread('900004');client.messages(thread,'900009')
        self.assertEqual([row[:2] for row in seen],[
            ('https://discord.com/api/v10/channels/900004/threads','POST'),
            ('https://discord.com/api/v10/channels/900008/messages?after=900009&limit=100','GET')])
        self.assertEqual(seen[0][2],'Bot '+self.tokens['notify_bot_token'].decode())
        self.assertEqual(seen[1][2],'Bot '+self.tokens['command_bot_token'].decode())

    def test_inline_secret_arguments_are_rejected_without_echo(self):
        driver,_,_=self.modules()
        output,error=io.StringIO(),io.StringIO()
        with contextlib.redirect_stdout(output),contextlib.redirect_stderr(error):
            code=driver.main(['--instance',self.root.name,'--provider','claude','--token','SENTINEL_INLINE_SECRET'])
        self.assertEqual(code,3)
        self.assertNotIn('SENTINEL_INLINE_SECRET',output.getvalue()+error.getvalue())
        self.assertEqual(json.loads(output.getvalue()),{'status':'UNEVALUABLE(identity)','transmissions':0})

    def test_http_error_drops_echoed_token_body_and_request(self):
        _,admission,rest=self.modules()
        admitted=admission.admit(self.fixture.base,self.root.name,time.monotonic()+10,request=self.request)
        import io,urllib.error
        secret=self.tokens['notify_bot_token'].decode()
        error=urllib.error.HTTPError('https://discord.com/api/v10',403,secret,{},io.BytesIO(secret.encode()))
        with mock.patch.object(rest,'_transport') as transport:
            transport.return_value.__enter__.return_value.open.side_effect=error
            with self.assertRaises(Exception) as caught:
                rest.Client(admitted,time.monotonic()+10).create_thread('900004')
        self.assertNotIn(secret,str(caught.exception));self.assertIsNone(caught.exception.__cause__)


if __name__=='__main__':unittest.main()
