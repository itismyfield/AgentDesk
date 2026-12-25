"""Instance-only Discord adapter; credentials and remote effects are synthetic."""
import contextlib
import copy
from datetime import datetime, timezone
import importlib
import importlib.util
import io
import json
from pathlib import Path
import time
import unittest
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
        self.assertIsNotNone(importlib.util.find_spec('scripts.dev_instance.driver'),
                             'instance Driver and pre-import identity gate must exist')
        return (importlib.import_module('scripts.dev_instance.driver'),
                importlib.import_module('scripts.dev_instance.driver_admission'),
                importlib.import_module('scripts.dev_instance.discord_rest'))

    def execute(self, **kwargs):
        driver, _, _ = self.modules()
        return driver.run(self.fixture.base,self.root.name,'claude',10,
                          identity_request=self.request, **kwargs)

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
                if missing is None:
                    manifest["profile"]["features"]["herdr_codex"] = True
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
                        input_target="channel" if missing == "direct" else None, rest_factory=lambda admitted, deadline: rest.Client(admitted, deadline, request=discord))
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
                if 'progress update' not in text:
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
                          timeout=10, evidence_delays=None, followup_key='original', post_clear_key='fresh', failed_reads=None,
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
                        session = {'followup_turn': followup_key, 'post_clear_turn': post_clear_key}.get(step, 'original')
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
            ('claude', 'stop', 'text', {'stop_text': '이 세션의 호스트를 확인하지 못해 중지하지 않았어요.'}),
            ('claude', 'stop', 'text', {'stop_text': '중단 미확인: 중지하고 있어요...'}),
            ('claude', 'clear', 'absent', {}),
            ('claude', 'clear', 'reference', {}),
            ('claude', 'clear', 'text', {
                'clear_text': '대기 메시지 수를 확인하지 못했어요.\n세션 정리를 아직 확인하지 못했어요.'}),
            ('claude', 'clear', 'text', {'clear_text': '세션을 초기화했어요.\n이전 세션의 종료를 확인하지 못했어요.'}),
            ('codex', 'clear', 'text', {'clear_text': '대화는 초기화했어요.\n세션 정리 실패'}),
            ('claude', 'clear', 'text', {
                'clear_text': '대화는 초기화했어요.\n이전 Herdr 실행은 끝났지만 정리가 남아 있어요. 잠시 후 /clear를 다시 실행해 주세요.'}),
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
            ('claude', '중지하고 있어요...', '세션을 초기화했어요.'),
            ('claude', '이미 중지 중이에요.', '대화는 초기화했어요.'),
            ('codex', '중지할 활성 턴이 없어요.', '세션을 초기화했어요.'),
            ('codex', 'holder 노드가 중지 키를 보냈어요. 작업 종료 기록을 기다려요.', '대화는 초기화했어요.'),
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
            log = ('owner front handoff channel_id=900008 message_id=900009 delivered=true held=false at_ms=1\n'
                   f'owner front handoff channel_id=900008 message_id=900011 delivered=true held={held} at_ms=3')
            with mock.patch.object(driver.http.client, 'HTTPConnection') as http, \
                 mock.patch.object(driver, 'instance_log', return_value=log.encode()), \
                 mock.patch.object(driver.time, 'time_ns', return_value=2000000):
                http.return_value.request.side_effect = request
                response = http.return_value.getresponse.return_value
                response.status = 200
                response.read.return_value = b'{"ok":true,"turn_id":"discord:900008:900011"}'
                result = self.execute(rest_factory=factory, busy_wake=True)
            self.assertEqual([item['source'] for item in posted], ['wake-watch'])
            self.assertEqual(result['status']=='OBSERVED', held=='false', result)
            self.assertNotIn('lifecycle_steps', result)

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

    def test_channel_input_observes_only_the_parent_turn_and_its_herdr_launch(self):
        self._channel_launch_cases("claude", (
            "ok", "both", "both_no_launch", "both_timeout", "tmux", "no_response", "wrong_bot", "other_turn",
            "no_assistant", "no_launch", "stale_launch", "old_incarnation", "failed_probe", "wrong_channel",
            "wrong_session", "foreign_instance", "unrelated_first", "ambiguous_launch", "quoted_log",
        ))

    def test_codex_channel_requires_its_own_herdr_launch(self):
        self._channel_launch_cases("codex", ("ok", "no_launch", "claude_launch", "tmux"))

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
        launch = (f'2026-12-19T01:00:00Z \x1b[32mINFO\x1b[0m agentdesk::services::session_host::herdr::launch_host: herdr launch evidence '
                  f'pane=private-pane-title probed=Ok(ExpectedExecution {{ binding_provider: "{provider}", '
                  f'binding_nonce: "{nonce}", root: ProcessStamp {{ pid: 3 }}, provenance: "private-path" }})')
        folder = self.root / "runtime/binding_contexts" / provider
        folder.mkdir(parents=True)
        output = self.root / "logs/dcserver.stdout.log"
        for case in cases:
            with self.subTest(case=case):
                manifest = copy.deepcopy(self.manifest)
                manifest["profile"]["features"][f"herdr_{provider}"] = case != "tmux"
                if provider == "codex":
                    manifest["codex_login"] = {}
                    if case in ("claude_launch", "writer_not_ready"):
                        manifest["profile"]["features"].update(herdr_claude=True, herdr_codex=False)
                admitted = SimpleNamespace(manifest=manifest, run=self.record, observed=self.observed)
                context = dict(schema=1, provider=provider, execution_nonce=nonce, channel_id=int(
                    foreign if case == "wrong_channel" else parent), tmux_session="other" if case == "wrong_session" else session,
                    owner_runtime_root=str(self.root), host="foreign" if case == "foreign_instance" else self.root.name)
                output.write_text(launch + "\n" if case == "stale_launch" else "")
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
                        context['created_at'] = '2000-01-01T00:00:00Z' if case == 'old_incarnation' else datetime.now(timezone.utc).isoformat()
                        fixture_json(folder, nonce + ".json", context)
                        if case not in ("stale_launch", "no_launch", "both_no_launch", "tmux"):
                            with output.open("a") as stream:
                                if case == "writer_not_ready":
                                    print("WARN adk_discord::router::message_handler::intake_turn::host_refusal: "
                                          f"herdr turn refused: o_writer_not_ready channel_id={parent}", file=stream)
                                if case in ('unrelated_first', 'ambiguous_launch'):
                                    other = "b" * 32
                                    if case == "ambiguous_launch":
                                        fixture_json(folder, other + ".json", {**context, "execution_nonce":other})
                                    print(launch.replace(nonce, other), file=stream)
                                line = launch.replace("Ok(", "Err(") if case == "failed_probe" else launch
                                if case == "claude_launch":
                                    line = line.replace('"codex"', '"claude"')
                                print(("INFO other::logger: quoted " if case == "quoted_log" else "") + line, file=stream)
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

                with mock.patch.object(driver, "admit", side_effect=[admitted, driver.IdentityRefused("already admitted")]), \
                     mock.patch.object(driver, "request_json", side_effect=transcript), \
                     mock.patch.object(driver.discord_rest, "Client", side_effect=factory), \
                     mock.patch.object(driver.time, "monotonic", side_effect=lambda: now[0]), \
                     mock.patch.object(driver.time, "sleep", side_effect=lambda seconds: now.__setitem__(0, now[0]+seconds)), \
                     contextlib.redirect_stdout(io.StringIO()) as captured:
                    rc = driver.main(["--instance", self.root.name, "--provider", provider,
                                      "--timeout", "130" if case == "both_no_launch" else "2",
                                      "--input-target", "both" if both else "channel"])
                result = json.loads(captured.getvalue())
                if both:
                    self.assertEqual(rc == 0, case == "both")
                    channel, reply = result["observations"]["channel"], result["observations"]["thread"]
                    if case == "both_no_launch":
                        self.assertEqual(result["status"], "UNEVALUABLE(herdr_launch)")
                    else:
                        self.assertIn("herdr launch evidence", channel["herdr_launch_log"])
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
                self.assertEqual(rc == 0, case in ("ok", "tmux", "unrelated_first", "writer_not_ready"))
                self.assertEqual(result["status"] == "OBSERVED", rc == 0)
                if rc == 0:
                    self.assertEqual(result["response_ids"], [response])
                    self.assertEqual(result["admission"]["turn_id"], f"discord:{parent}:{message}")
                if case in ("ok", "writer_not_ready"):
                    self.assertIn("herdr launch evidence", result["herdr_launch_log"])
                    self.assertNotIn("private-path", result["herdr_launch_log"])
                    self.assertNotIn("private-pane-title", result["herdr_launch_log"])
                elif case in ("no_launch", "claude_launch"):
                    self.assertEqual(result["status"], "UNEVALUABLE(herdr_launch)")
                elif case == "no_response":
                    self.assertEqual(result["status"], "UNEVALUABLE(response)")
                    self.assertNotIn("response_ids", result)
                elif case == "tmux":
                    self.assertIsNone(result["herdr_launch_log"])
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
            'input_target':'thread', 'transcript_persisted':True, 'completion_mark':'✅',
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
        prefix = "WARN adk_discord::router::message_handler::intake_turn::host_refusal: herdr turn refused: "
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
                            log.write(f'{prefix}adk_discord::router::intake_dispatch::notice: intake_notice_posted provider="{provider}" channel_id={channel} input_id={input_id} notice_id={recorded} reason="{refusal}" reason_class="{kind}" notice_kind="blocked"\n')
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


class AgyDriverAdmissionTests(unittest.TestCase):
    def test_agy_driver_admission_requires_the_test_antigravity_discord_identity(self):
        from scripts.dev_instance import driver_admission as admission
        fixture = declarations.InstanceDeclarationTests(methodName='runTest')
        fixture.setUp(); self.addCleanup(fixture.doCleanups)
        manifest = fixture.prepare(declarations.agy_profile(), agy_login=declarations.agy_login(fixture.home))
        root = Path(manifest['root'])
        ids = {'antigravity_bot_token':declarations.TEST_ANTIGRAVITY_APP_ID, 'command_bot_token':'900006', 'notify_bot_token':'900003'}
        for name in ids:
            (root/'credential'/name).write_text('FAKE_SENTINEL_'+name); (root/'credential'/name).chmod(0o600)
        record = {'schema':1, 'instance_id':root.name, 'nonce':str(uuid.uuid4()), 'pid':43210, 'supervisor_pid':43211,
                  'head':manifest['head'], 'port':manifest['api']['port'], 'binary_sha256':'a'*64, 'live_ready':True,
                  'verified':True, 'identities':[{'name':name, 'application_id':ids[name], **identity._credential(root, name)[0]}
                                                 for name in sorted(ids)]}
        fixture_json(root, 'runtime/instance-run.json', record)
        keeper_fixture(self, root, record)
        def request(answer):
            def call(url, deadline, token=None):
                if url.endswith('/users/@me'):
                    return {'id': answer(token.decode().removeprefix('FAKE_SENTINEL_'))}
                return {'test_instance': {k: v for k, v in record.items() if k not in ('verified', 'supervisor_pid')}}
            return call
        admitted = admission.admit(fixture.base, root.name, time.monotonic()+10, request=request(ids.get))
        self.assertEqual(admitted.manifest['profile']['bots']['antigravity'], ids['antigravity_bot_token'])
        with self.assertRaises(admission.IdentityRefused):
            admission.admit(fixture.base, root.name, time.monotonic()+10,
                            request=request(lambda name: '900099' if name == 'antigravity_bot_token' else ids[name]))

class AgyRecordedObservationTests(unittest.TestCase):
    def setUp(self):
        self.fixture = declarations.InstanceDeclarationTests(methodName="runTest")
        self.fixture.setUp()
        self.addCleanup(self.fixture.doCleanups)
        profile = declarations.agy_profile()
        profile.update(name="agy-acp", human_user="900042")
        profile["features"].update(tui_writer=True, tui_turn=False)
        self.manifest = self.fixture.prepare(profile, agy_login=declarations.agy_login(self.fixture.home))
        self.root = Path(self.manifest["root"])
        self.channel = int(profile["channels"][0])
        self.original, self.steering = 900071, 900072
        self.marker, self.execution, self.log = "ADK_ACP_CAPTURED", uuid.uuid4(), uuid.uuid4()
        self.proof = {"id": self.original, "nonce": str(uuid.uuid4()), "execution": str(self.execution)}
        self.run = {"nonce": str(uuid.uuid4()), "pid": 31040, "binary_sha256": "b"*64}
        self.bot = profile["bots"]["antigravity"]
        self.human = profile["human_user"]
        self.state = self.root / "o_store" / str(self.channel) / "agy-delivery" / f"{self.original}.json"
        self.state.parent.mkdir(parents=True)
        self.row = {"version": 5, "key": {"id": self.original, "destination": self.channel, "nonce": self.proof["nonce"]},
                    "live": {"execution_nonce": self.proof["execution"], "cards": []}, "ended": None}
        self.state.write_text(json.dumps(self.row))

    def prefix(self, *, complete=True, second_write=False):
        relay = self.root / "ar" / self.execution.hex / "relay"
        relay.mkdir(parents=True, mode=0o700, exist_ok=True)
        log = bytearray()
        def append(entry):
            start = len(log)
            data = json.dumps(entry).encode()
            log.extend(len(data).to_bytes(8, "big") + data + bytes(32))
            return start
        append({"kind": "header", "header": {"log_id": str(self.log), "execution_nonce": self.proof["execution"],
                "destination": self.channel, "config_id": "fixture", "wire_version": 1, "log_version": 1,
                "procedure_version": 1}})
        intent = append({"kind": "intent", "epoch": 2, "body": {"kind": "steering_prompt",
                        "destination": self.channel, "id": self.original, "nonce": self.proof["nonce"],
                        "message": self.steering}})
        accepted = append({"kind": "accepted", "epoch": 2, "action": {"cause": intent,
                          "key": f"steering-prompt:{self.proof['nonce']}:{self.steering}",
                          "members": [f"discord:{self.channel}:{self.steering}"]}})
        for _ in range(2 if second_write else 1):
            append({"kind": "write_result", "accepted_start": accepted, "complete": complete})
        (relay / "relay.log").write_bytes(log)
        (relay / "durable-end").write_text(json.dumps({"log_id": str(self.log), "end": len(log), "digest": [0]*32}))
        return relay

    def observe(self, *, duplicate=False, changed=True, authentic_human=True, stage="Complete", failed=False, spans=()):
        from types import SimpleNamespace
        from scripts.dev_instance import driver
        after = {**self.run, "pid": self.run["pid"] + 1, "restarted_from": self.run["pid"],
                 "restart_custody": self.proof if changed else None}
        response = {"id": "900091", "author": {"id": self.bot, "bot": True}, "content": self.marker}
        human_rows = [{"id": str(message), "author": {"id": self.human, "bot": not authentic_human}}
                      for message in (self.original, self.steering)]
        before_client = mock.Mock()
        before_client.channel_messages.return_value = human_rows
        after_client = mock.Mock()
        after_client.channel_messages.return_value = [*human_rows, response,
            {"id": "900092", "author": {"id": self.bot, "bot": True}, "content": "footer"}]
        if duplicate:
            after_client.channel_messages.return_value.append({**response, "id": "900093"})
        restart_frames = []
        def ready(event):
            restart_frames.append(event)
            fixture_json(self.root, "runtime/instance-run.json", after)
            terminal = "Failed" if failed else {"Done": {"body": self.marker, "conversation": str(self.log)}}
            if spans:
                self.row["version"] = 7
            self.row.update(ended=stage, recorded={"terminal": terminal, "tool_spans": list(spans)}, receipts=[{"message":900091, "bot":int(self.bot)}],
                            footer={"message":900092, "bot":int(self.bot)})
            self.state.write_text(json.dumps(self.row))
        now = [100.0]
        with (
            mock.patch.object(driver, "admit", side_effect=[
                SimpleNamespace(manifest=self.manifest, run=self.run),
                SimpleNamespace(manifest=self.manifest, run=after)]),
            mock.patch.object(driver.time, "monotonic", side_effect=lambda: now[0]),
            mock.patch.object(driver.time, "sleep", side_effect=lambda delta: now.__setitem__(0, now[0]+delta)),
        ):
            result = driver.observe_agy_acp(
                self.fixture.base, self.root.name, str(self.original), str(self.steering),
                self.marker, 1, ready=ready, rest_factory=mock.Mock(side_effect=[before_client, after_client]))
        for client in (before_client, after_client):
            client.send_prompt.assert_not_called()
            client.send_command.assert_not_called()
        return result, restart_frames

    def test_real_prefix_human_and_exact_owned_restart_prove_one_response(self):
        self.prefix()
        result, frames = self.observe()
        self.assertEqual(result["status"], "OBSERVED")
        self.assertTrue(result["busy_steering"] and result["restart_survived"])
        self.assertEqual((result["duplicate_posts"], result["transmissions"]), (0, 0))
        self.assertEqual(frames, [{"status":"RESTART_READY", "frame":{"root":str(self.root), "nonce":self.run["nonce"],
            "pid":self.run["pid"], "turn":self.proof, "action":"agy-acp-restart"}}])

    def test_a_turn_sealed_with_tool_spans_proves_one_response(self):
        self.prefix()
        result, _ = self.observe(spans=[{"call_id": "a", "tool_name": "Read", "offset_ms": 1000, "status": "completed"}])
        self.assertEqual((result["status"], result.get("duplicate_posts")), ("OBSERVED", 0))

    def test_footer_is_not_restart_completion(self):
        self.prefix()
        result, _ = self.observe(stage="Footer")
        self.assertEqual(result["status"], "UNEVALUABLE(completion)")

    def test_failed_record_makes_the_restart_observation_fail(self):
        self.prefix()
        result, _ = self.observe(stage="Footer", failed=True)
        self.assertEqual(result["status"], "FAIL(acp_terminal_failed)")

    def test_duplicate_response_cannot_be_claimed_clean(self):
        self.prefix()
        result, _ = self.observe(duplicate=True)
        self.assertEqual((result["status"], result["duplicate_posts"]), ("FAIL(duplicate_post)", 1))

    def test_changed_process_without_old_turn_custody_is_not_a_restart_proof(self):
        self.prefix()
        result, _ = self.observe(changed=False)
        self.assertEqual(result, {"status": "UNEVALUABLE(restart)", "transmissions": 0})

    def test_no_cooperative_restart_for_an_incomplete_or_duplicated_steering_write(self):
        for value in ({"complete": False}, {"second_write": True}):
            with self.subTest(value=value):
                self.prefix(**value)
                result, restart = self.observe()
                expected = {"status": "UNEVALUABLE(steering)", "transmissions": 0}
                if value.get("second_write"):
                    self.assertIn("recorded ACP steering was sent more than once", result.pop("observation_error"))
                self.assertEqual((result, restart), (expected, []))

    def test_bot_cannot_stand_in_for_declared_human_steering(self):
        self.prefix()
        result, frames = self.observe(authentic_human=False)
        self.assertEqual((result["status"], frames), ("UNEVALUABLE(steering)", []))

    def test_instance_cli_observer_relays_only_the_owned_restart_frame(self):
        import contextlib
        import io
        from scripts.dev_instance import __main__, driver
        restart = {"status":"RESTART_READY", "frame":{"root":str(self.root), "nonce":self.run["nonce"],
                   "pid":self.run["pid"], "turn":self.proof, "action":"agy-acp-restart"}}

        def observe(base, instance_id, original, steering, marker, timeout, *, ready):
            self.assertEqual((base, instance_id, original, steering, marker, timeout),
                (self.fixture.base, self.root.name, str(self.original), str(self.steering), self.marker, 18))
            ready(restart)
            return {"status":"OBSERVED", "transmissions":0}

        output = io.StringIO()
        with (contextlib.redirect_stdout(output), mock.patch.object(Path, "home", return_value=self.fixture.home),
              mock.patch.object(driver, "observe_agy_acp", side_effect=observe)):
            code = __main__.main(["observe-agy-acp", "--instance", self.root.name,
                 "--original", str(self.original), "--steering", str(self.steering), "--marker", self.marker, "--timeout", "18"])
        self.assertEqual(code, 0)
        self.assertEqual(list(map(json.loads, output.getvalue().splitlines())),
                         [restart, {"status":"OBSERVED", "transmissions":0}])

    def test_after_stop_custody_needs_the_journal_execution_relay(self):
        from scripts.dev_instance.agy_acp_evidence import pending
        self.assertTrue(pending(self.manifest, self.proof))
        self.assertFalse(pending(self.manifest, self.proof, after_stop=True))
        self.prefix()
        self.assertTrue(pending(self.manifest, self.proof, after_stop=True))
        card = {"pending": {"payload": {}, "attempt": "HandedOff"}, "receipt": None}
        fixture_json(self.root, self.state.relative_to(self.root),
                     {**self.row, "live": {**self.row["live"], "cards": [card]}})
        self.assertTrue(pending(self.manifest, self.proof, after_stop=True))
        fixture_json(self.root, self.state.relative_to(self.root), {**self.row, "ended": "Inflight"})
        self.assertFalse(pending(self.manifest, self.proof, after_stop=True))

    def test_private_test_relay_socket_is_not_a_wildcard_cleanup_authorization(self):
        import os
        import socket
        from scripts.dev_instance import down, files
        relay = self.prefix()
        with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as listener:
            cwd = os.open(".", os.O_RDONLY)
            try:
                os.chdir(relay)
                listener.bind("control.sock")
            finally:
                os.fchdir(cwd)
                os.close(cwd)
            path = relay / "control.sock"
            path.chmod(0o600)
            files.validate_tree(self.root)
            owner = files._open_dir(self.root)
            try:
                entries = down._scan(owner, root=self.root)
                self.assertIn(path.relative_to(self.root).parts, entries)
                path.chmod(0o660)
                with self.assertRaises(files.InstanceError):
                    files.validate_tree(self.root)
                path.chmod(0o600)
                (relay / "durable-end").write_text("{}")
                with self.assertRaises(files.InstanceError):
                    files.validate_tree(self.root)
                with self.assertRaises(files.InstanceError):
                    down._scan(owner, root=self.root)
                (self.root / "manifest.json").unlink()
                (relay / "durable-end").unlink()
                down._erase(owner, entries, root=self.root)
                self.assertFalse(path.exists())
                self.assertEqual(os.listdir(owner), [])
            finally:
                os.close(owner)


if __name__=='__main__':unittest.main()


class AgySingleTurnDriverTests(unittest.TestCase):
    setUp = AgyRecordedObservationTests.setUp
    def single_turn(self, *, ready=True, receipt_bot=None, footer_only=False, profile="agy-acp"):
        from types import SimpleNamespace
        from scripts.dev_instance import driver
        from scripts.e2e.agy_cell import scenario

        self.manifest["profile"]["name"] = profile
        self.manifest["api"]["self_url"] = "http://127.0.0.1:9000"
        admitted = SimpleNamespace(manifest=self.manifest, run=self.run)
        client = mock.Mock()
        factory = mock.Mock(return_value=client)
        now = [100.0]

        def deliver(base, agent, text, author, guid, deadline):
            self.assertEqual((base, agent, author, deadline), ("http://127.0.0.1:9000", "antigravity", self.human, 101.0))
            marker = text.split()[-1]
            self.row.update(ended="Complete", recorded={"terminal": {"Done": {"body": marker, "conversation": str(self.log)}}},
                            receipts=[{"message": 900091, "bot": int(receipt_bot or self.bot)}],
                            footer={"message": 900092, "bot": int(self.bot)})
            self.state.write_text(json.dumps(self.row))
            client.channel_messages.return_value = [
                {"id": "900091", "author": {"id": self.bot, "bot": True}, "content": "" if footer_only else marker},
                {"id": "900092", "author": {"id": self.bot, "bot": True}, "content": marker if footer_only else "footer"},
            ]
            return {"turn_id": f"discord:{self.channel}:{self.original}"}

        with (
            mock.patch.object(driver, "admit", return_value=admitted),
            mock.patch.object(driver.time, "monotonic", side_effect=lambda: now[0]),
            mock.patch.object(driver.time, "sleep", side_effect=lambda delta: now.__setitem__(0, now[0]+delta)),
            mock.patch.object(scenario, "local_json", return_value={"tui_o_writer_readiness": [
                {"provider": "antigravity", "channel_id": str(self.channel), "accepts": ready}]}),
            mock.patch.object(scenario, "snowflake_at", return_value="900070"),
            mock.patch.object(scenario, "deliver", side_effect=deliver) as send,
            mock.patch.object(driver, "load_assertions") as load_assertions,
        ):
            result = driver.run(self.fixture.base, self.root.name, "agy", 1, rest_factory=factory)
        load_assertions.assert_not_called()
        client.create_thread.assert_not_called()
        client.send_prompt.assert_not_called()
        client.send_command.assert_not_called()
        return result, send.call_count

    def test_single_turn_requires_recorded_acp_and_owned_reply(self):
        result, sends = self.single_turn()
        self.assertEqual((result["status"], result.get("response_ids"), result["transmissions"], sends),
                         ("OBSERVED", ["900091"], 1, 1))
        for options in ({"receipt_bot": "900002"}, {"footer_only": True}):
            with self.subTest(options=options):
                result, sends = self.single_turn(**options)
                self.assertNotEqual(result["status"], "OBSERVED")
                self.assertEqual(sends, 1)

    def test_no_send_without_acp_profile_or_writer(self):
        for options in ({"ready": False}, {"profile": "agy-headless"}):
            with self.subTest(options=options):
                result, sends = self.single_turn(**options)
                self.assertEqual((result["transmissions"], sends), (0, 0))
                self.assertNotEqual(result["status"], "OBSERVED")

    def test_home_cycle_posts_one_command_on_standby_and_observes_only_after_home_returns(self):
        from types import SimpleNamespace
        from scripts.dev_instance import driver
        from scripts.e2e.agy_cell import scenario

        self.manifest["profile"]["features"]["preferred_node"] = "test-home"
        command = "900047"
        admitted = SimpleNamespace(manifest=self.manifest, run=self.run,
                                   observed=[{"name": "command_bot_token", "application_id": command}])
        client, messages, replies = mock.Mock(), {}, {}
        log = self.root / "logs/dcserver.stdout.log"
        log.write_bytes(b"")
        log.chmod(0o600)
        def send(channel, text):
            self.assertEqual(channel, str(self.channel))
            self.assertRegex(text, NO_TOOL_REPLY)
            message = str(self.original + len(messages))
            messages[message] = {"id":message, "content":text, "channel_id":channel, "author":{"id":command,"bot":True}}
            return message
        def record(manifest, message, proof=None):
            if self.run["home_phase"] == 1: return None
            marker = messages[str(message)]["content"].split()[-1]
            reply = str(message+100)
            replies[reply] = {"id":reply,"author":{"id":self.bot,"bot":True},"content":marker, "channel_id":str(self.channel)}
            state = {**self.row,"ended":"Complete","recorded":{"terminal":{"Done":{"conversation":str(self.log),"body":marker}}},
                     "receipts":[{"message":reply,"bot":self.bot}],"footer":{"message":message+101,"bot":self.bot}}
            return state, {**self.proof,"id":message}
        def read(channel,after):
            if self.run["home_phase"] == 1:
                return [messages[str(self.steering)]]
            return [*messages.values(),*replies.values()]
        client.send_command.side_effect = send
        client.channel_messages.side_effect = read
        self.run["home_phase"] = 0
        def stage(phase):
            return driver.run(self.fixture.base,self.root.name,"agy",2,rest_factory=lambda *_: client,home_phase=phase)
        with (
            mock.patch.object(driver, "admit", return_value=admitted),
            mock.patch.object(scenario, "local_json", side_effect=lambda *args:{"tui_o_writer_readiness":[
                {"provider":"antigravity","channel_id":str(self.channel),"accepts":self.run["home_phase"] != 1}]}),
            mock.patch.object(driver, "turn_state", side_effect=record),
            mock.patch.object(scenario, "deliver", side_effect=AssertionError("human API input used")),
        ):
            initial = stage("baseline")
            self.assertEqual(initial["frame"]["action"], "agy-standby",initial)
            self.run.update(home_phase=1, restarted_from=self.run["pid"],pid=self.run["pid"]+1)
            post=stage("post")
            self.assertEqual((post["status"],post["message_id"]),("SUBMITTED",str(self.steering)),post)
            self.assertEqual(stage("post")["transmissions"],0)
            self.run["restarted_from"] += 1
            self.assertIn("observation_error",stage("release"))
            self.run["restarted_from"] -= 1
            self.assertNotIn("frame",stage("release"))
            with log.open("a") as target:
                target.write(f"INFO adk_runtime::logging::intake_stage: intake_stage msg_id={self.steering} stage=auth since_created_ms=4 result=allowed_automation\n")
                target.write(f"INFO adk_discord::services::discord::router::intake_gate::gate: O input left unread for its remote writer channel={self.channel} owner={self.root.name}\n")
            messages[str(self.steering)]["author"]["id"] = self.bot
            self.assertNotIn("frame",stage("release"))
            messages[str(self.steering)]["author"]["id"] = command
            self.assertEqual(stage("release")["frame"]["action"], "agy-home")
            self.run.update(home_phase=2, restarted_from=self.run["pid"],pid=self.run["pid"]+1)
            conversation = self.log
            self.log = uuid.uuid4()
            self.assertEqual(stage("verify")["status"], "FAIL(changed_conversation)")
            self.log = conversation
            done=stage("verify")
            self.assertEqual((done["status"],done["message_id"],done["conversation"]),
                             ("OBSERVED",str(self.steering),str(self.log)),done)
        self.assertEqual(client.send_command.call_count,2)
        client.send_prompt.assert_not_called()
