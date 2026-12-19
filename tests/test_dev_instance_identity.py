"""B2a identity and same-run health gates; no real credentials or network."""
import copy
import hashlib
import hmac
import importlib
import io
import json
import os
from pathlib import Path
import queue
import threading
import time
import subprocess
import sys
import uuid
import unittest
from unittest import mock

from scripts.dev_instance import files, lifecycle
from scripts.dev_instance.profile import TEST_ANTIGRAVITY_APP_ID
from tests import test_dev_instance_lifecycle as fixtures

NAMES = ('announce_bot_token', 'claude_bot_token', 'codex_bot_token', 'notify_bot_token')


class IdentityAdmissionTests(unittest.TestCase):
    def setUp(self):
        self.fixture = fixtures.InstanceSupervisorTests(methodName='runTest')
        self.fixture.setUp()
        self.addCleanup(self.fixture.doCleanups)
        self.root = self.fixture.root
        self.manifest = self.fixture.manifest
        self.frame = {'kind': 'admission', 'schema': 1,
                      'identities': dict(zip(NAMES, ('900003','900001','900002','900006')))}
        for index, name in enumerate(NAMES):
            path = self.root / 'credential' / name
            path.write_text('SYNTHETIC_PRIVATE_IDENTITY_' + str(index))
            path.chmod(0o600)

    def pipe(self, value):
        read, write = os.pipe()
        os.write(write, value)
        os.close(write)
        stream = os.fdopen(read, 'r')
        self.addCleanup(stream.close)
        return stream

    def identity(self):
        self.assertIsNotNone(importlib.util.find_spec('scripts.dev_instance.identity'),
                             'the normal B2a caller needs its identity implementation')
        return importlib.import_module('scripts.dev_instance.identity')

    def probe(self, **kwargs):
        values = {('SYNTHETIC_PRIVATE_IDENTITY_' + str(i)).encode(): self.frame['identities'][name]
                  for i, name in enumerate(NAMES)}
        return self.identity().probe(self.root, self.frame, time.monotonic()+2,
                                     request=kwargs.get('request', lambda token, deadline: values[token]),
                                     declared_roles=self.manifest['profile']['bots'])

    def test_explicit_incomplete_admission_is_not_ignored_by_existing_up(self):
        for name in NAMES:
            (self.root / 'credential' / name).unlink()
        digest = self.fixture.binary_fixture()
        bad = {'kind': 'admission', 'schema': 1, 'identities': {NAMES[0]: '910001'}}
        with self.assertRaises(files.InstanceError):
            self.fixture.supervise(digest, control_stream=self.pipe((json.dumps(bad)+'\n').encode()))
        self.assertFalse((self.root / 'child-capture.json').exists())

    def test_live_four_private_names_satisfy_require_credentials(self):
        files.require_profile_credentials(self.root, files.LIVE_CREDENTIAL_NAMES)

    def test_authentic_observed_ids_and_file_identity_are_required_for_all_four(self):
        observed = self.probe()
        self.assertEqual({item['name']: item['application_id'] for item in observed}, self.frame['identities'])
        for item in observed:
            metadata = (self.root/'credential'/item['name']).stat()
            self.assertEqual((item['device'], item['inode']), (metadata.st_dev, metadata.st_ino))
        self.assertNotIn('SYNTHETIC_PRIVATE_IDENTITY_', json.dumps(observed))

    def test_discord_identity_503_is_not_retried(self):
        from contextlib import nullcontext
        import urllib.error
        identity = self.identity()
        opener = mock.Mock()
        def refuse(request, **kwargs):
            raise urllib.error.HTTPError(request.full_url, 503, 'synthetic unavailable', {}, io.BytesIO(b'{}'))
        opener.open.side_effect = refuse
        with mock.patch.object(identity, '_transport', side_effect=lambda deadline: nullcontext(opener)), mock.patch.object(identity.time, 'sleep') as sleep:
            with self.assertRaises(files.InstanceError):
                identity.probe(self.root, self.frame, time.monotonic()+1, declared_roles=self.manifest['profile']['bots'])
        self.assertEqual(opener.open.call_count, 1)
        sleep.assert_not_called()

    def test_each_wrong_authenticated_identity_rejects(self):
        for index, name in enumerate(NAMES):
            wrong = ('SYNTHETIC_PRIVATE_IDENTITY_' + str(index)).encode()
            with self.subTest(name=name), self.assertRaises(files.InstanceError):
                self.probe(request=lambda token, deadline: '990000' if token == wrong else
                           self.frame['identities'][NAMES[int(token.rsplit(b'_', 1)[1])]])

    def test_schema_missing_duplicate_and_unknown_expected_ids_refuse(self):
        identity = self.identity()
        for mutation in ('missing', 'duplicate', 'unknown', 'integer', 'zero'):
            frame = copy.deepcopy(self.frame)
            if mutation == 'missing': frame['identities'].pop(NAMES[0])
            if mutation == 'duplicate': frame['identities'][NAMES[0]] = frame['identities'][NAMES[1]]
            if mutation == 'unknown': frame['unexpected'] = True
            if mutation == 'integer': frame['identities'][NAMES[0]] = 1234
            if mutation == 'zero': frame['identities'][NAMES[0]] = '0'
            with self.subTest(mutation=mutation), self.assertRaises(files.InstanceError):
                identity.parse_admission(frame)

    def test_provider_role_identity_mismatch_is_refused_before_api(self):
        request = mock.Mock()
        self.frame['identities']['claude_bot_token'] = '999999'
        with self.assertRaises(files.InstanceError): self.probe(request=request)
        request.assert_not_called()

    def test_credential_link_mode_extra_duplicate_and_midprobe_replacement_refuse(self):
        identity = self.identity()
        path = self.root/'credential'/NAMES[0]
        original = path.read_bytes()
        path.chmod(0o644)
        with self.assertRaises(files.InstanceError): self.probe()
        path.chmod(0o600)
        extra = self.root/'credential/antigravity_bot_token'
        extra.write_bytes(b'SYNTHETIC_LEGACY'); extra.chmod(0o600)
        with self.assertRaises(files.InstanceError): self.probe()
        extra.unlink()
        def replace(token, deadline):
            path.write_bytes(original+b'replaced')
            return self.frame['identities'][NAMES[int(token.rsplit(b'_', 1)[1])]]
        with self.assertRaises(files.InstanceError): self.probe(request=replace)
        path.write_bytes(original)
        other = self.root/'credential'/NAMES[1]
        other.write_bytes(original)
        with self.assertRaises(files.InstanceError): self.probe()

    def test_initial_prefill_preserves_legacy_partial_and_following_frames(self):
        first = (json.dumps(self.frame)+'\n').encode()
        legacy = '{"root":"old","nonce":"old","action":"down"}\n'
        admission, stream = lifecycle.initial_frame(self.pipe(first+legacy.encode()))
        self.assertEqual(admission, self.frame)
        self.assertEqual(stream.readline(), legacy)
        for prefix in (legacy.encode(), b'{"action":'):
            admission, stream = lifecycle.initial_frame(self.pipe(prefix))
            self.assertIsNone(admission)
            self.assertEqual(stream.readline(), prefix.decode())
        read, write = os.pipe(); self.addCleanup(os.close, write)
        stream = os.fdopen(read); self.addCleanup(stream.close)
        real_select = lifecycle.select.select
        def nonblocking(readers, writers, errors, timeout):
            self.assertEqual(timeout, 0)
            return real_select(readers, writers, errors, timeout)
        with mock.patch.object(lifecycle.select, 'select', side_effect=nonblocking) as select:
            self.assertIsNone(lifecycle.initial_frame(stream)[0])
        select.assert_called_once_with([read], [], [], 0)

    def test_raw_control_health_rejects_each_stale_or_missing_witness(self):
        identity = self.identity(); observed = self.probe()
        expected = {'schema': 1, 'instance_id': self.manifest['instance_id'], 'head': self.manifest['head'],
                    'pid': 123456, 'binary_sha256': 'a'*64, 'nonce': 'current-nonce',
                    'port': self.manifest['api']['port'], 'identities': observed, 'live_ready': False}
        result = identity.verify_health({'test_instance': expected}, self.manifest, 'current-nonce',
                                        123456, 'a'*64, observed)
        self.assertEqual(result, expected)
        for field in ('instance_id','head','pid','binary_sha256','nonce','port','identities','live_ready'):
            changed = copy.deepcopy(expected)
            changed[field] = True if field == 'live_ready' else [] if field == 'identities' else 'stale'
            with self.subTest(field=field), self.assertRaises(files.InstanceError):
                identity.verify_health({'test_instance': changed}, self.manifest, 'current-nonce',
                                       123456, 'a'*64, observed)
        with self.assertRaises(files.InstanceError):
            identity.verify_health({}, self.manifest, 'current-nonce', 123456, 'a'*64, observed)

    def test_ready_uses_only_current_scope_id_nonce_and_pid(self):
        identity = self.identity(); observed = self.probe()
        expected = {'schema':1, 'instance_id':self.manifest['instance_id'], 'head':self.manifest['head'],
                    'pid':123456, 'binary_sha256':'a'*64, 'nonce':'current-nonce',
                    'port':self.manifest['api']['port'], 'identities':observed, 'live_ready':True}
        body = {'test_instance':{'instance_id':self.manifest['instance_id'], 'nonce':'current-nonce',
                                 'pid':123456, 'head':'ignored-health-head', 'binary_sha256':'0'*64,
                                 'identities':[]}}
        with mock.patch.object(identity, 'request_json', return_value=body):
            result = identity.wait_health(self.manifest, 'current-nonce', 123456, 'a'*64,
                                          observed, time.monotonic()+2)
        self.assertEqual(result, expected)

    def test_ready_refuses_foreign_scope_id_nonce_or_pid(self):
        identity = self.identity(); observed = self.probe()
        current = {'instance_id':self.manifest['instance_id'], 'nonce':'current-nonce', 'pid':123456}
        for field, value in [('instance_id','foreign-instance'), ('nonce','foreign-run'), ('pid',654321)]:
            body = {'test_instance':{**current, field:value}}
            with self.subTest(field=field), mock.patch.object(identity, 'request_json', return_value=body):
                with self.assertRaises(files.InstanceError):
                    identity.wait_health(self.manifest, 'current-nonce', 123456, 'a'*64,
                                         observed, time.monotonic()+2)

    def test_health_observed_credential_replacement_is_not_accepted(self):
        identity = self.identity(); observed = self.probe()
        path = self.root/'credential'/NAMES[0]
        path.write_bytes(b'SYNTHETIC_REPLACED')
        with self.assertRaises(files.InstanceError): identity.recheck_credentials(self.root, observed)

    def test_late_extra_credential_invalidates_observed_inventory(self):
        identity = self.identity(); observed = self.probe()
        extra = self.root/'credential/antigravity_bot_token'
        extra.write_bytes(b'SYNTHETIC_LEGACY'); extra.chmod(0o600)
        with self.assertRaises(files.InstanceError): identity.recheck_credentials(self.root, observed)

    def test_validated_role_snapshot_does_not_follow_mutated_manifest(self):
        changed = copy.deepcopy(self.manifest)
        changed['profile']['bots']['claude'] = '999999'
        (self.root/'manifest.json').write_text(json.dumps(changed))
        self.frame['identities']['claude_bot_token'] = '999999'
        request = mock.Mock()
        with self.assertRaises(files.InstanceError): self.probe(request=request)
        request.assert_not_called()

    def test_runtime_ready_receipt_is_private_bounded_and_nonsecret(self):
        payload = {'schema':1,'verified':True,'live_ready':True,'identities':self.probe()}
        identity = files.publish_runtime(self.root,'runtime/instance-run.json',payload)
        self.assertEqual((self.root/'runtime/instance-run.json').stat().st_mode & 0o777,0o600)
        self.assertNotIn('SYNTHETIC_PRIVATE_IDENTITY_', (self.root/'runtime/instance-run.json').read_text())
        with self.assertRaises(files.InstanceError):
            files.publish_runtime(self.root,'runtime/foreign.json',payload)
        with self.assertRaises(files.InstanceError):
            files.publish_runtime(self.root,'runtime/instance-run.json',payload)


class SharedWriterTests(unittest.TestCase):
    def test_actual_rust_writer_accepts_both_existing_utility_basenames(self):
        from tests.test_dev_instance_credential import InstanceCredentialCliTests
        fixture = InstanceCredentialCliTests(methodName='runTest')
        fixture.setUp(); self.addCleanup(fixture.doCleanups)
        for index, name in enumerate(('announce_bot_token', 'notify_bot_token', 'antigravity_bot_token', 'gemini_api_key')):
            token = ('SYNTHETIC_UTILITY_STDIN_ONLY_'+str(index)).encode()
            result = fixture.credential(name, token+b'\n')
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertEqual((fixture.root/'credential'/name).read_bytes(), token)
            self.assertNotIn(token, result.stdout+result.stderr)


AGY_IDS = {'antigravity_bot_token': TEST_ANTIGRAVITY_APP_ID, 'announce_bot_token': '900006',
           'notify_bot_token': '900003'}


class AgyIdentityAdmissionTests(unittest.TestCase):
    def setUp(self):
        from tests import test_dev_instance as declarations
        self.fixture = declarations.InstanceDeclarationTests(methodName='runTest')
        self.fixture.setUp()
        self.addCleanup(self.fixture.doCleanups)
        self.manifest = self.fixture.prepare(declarations.agy_profile(), agy_login=declarations.agy_login(self.fixture.home))
        self.root = Path(self.manifest['root'])
        self.frame = {'kind': 'admission', 'schema': 1, 'identities': dict(AGY_IDS)}
        for name in AGY_IDS:
            (self.root/'credential'/name).write_text('SYNTHETIC_'+name)
            (self.root/'credential'/name).chmod(0o600)

    def answer(self, token, deadline, mismatch=None):
        name = token.decode().removeprefix('SYNTHETIC_')
        if mismatch == 'silent':
            raise ConnectionError('synthetic /users/@me never answered')
        return '900099' if name == mismatch else AGY_IDS[name]

    def test_agy_probe_binds_test_antigravity_id_and_exactly_three_credentials(self):
        from scripts.dev_instance import identity
        probe = lambda frame=self.frame, mismatch=None: identity.probe(
            self.root, frame, time.monotonic()+2, request=lambda t, d: self.answer(t, d, mismatch),
            declared_roles=self.manifest['profile']['bots'])
        self.assertEqual({item['application_id'] for item in probe()}, set(AGY_IDS.values()))
        (self.root/'credential/gemini_api_key').write_text('SYNTHETIC_KEY')
        (self.root/'credential/gemini_api_key').chmod(0o600)
        self.assertEqual({item['name'] for item in probe()}, set(AGY_IDS))  # never sent to Discord
        tui = {'kind': 'admission', 'schema': 1, 'identities': dict(zip(NAMES, ('900003','900001','900002','900006')))}
        foreign = {**self.frame, 'identities': {**AGY_IDS, 'antigravity_bot_token': '900099'}}
        for frame, mismatch in [(self.frame, 'antigravity_bot_token'), (self.frame, 'silent'), (foreign, None),
                                (foreign, 'antigravity_bot_token'), (tui, None)]:
            with self.subTest(mismatch=mismatch, names=sorted(frame['identities'])):
                with self.assertRaises(files.InstanceError):
                    probe(frame, mismatch)
        (self.root/'credential/claude_bot_token').write_text('SYNTHETIC_extra')
        (self.root/'credential/claude_bot_token').chmod(0o600)
        with self.assertRaises(files.InstanceError):
            probe()

    def up(self, payload, mismatch=None, delay=0, resources={}):
        """Run `up` until the lease; report the refusal, probe calls and whether the lease was reached."""
        from scripts.dev_instance import identity
        worktree = self.fixture.worktree
        (worktree/'.git/info/exclude').write_text('target/\n')
        binary = worktree/'target/debug/agentdesk'
        binary.parent.mkdir(parents=True, exist_ok=True)
        binary.write_text('#!/bin/sh\n')
        binary.chmod(0o700)
        read, write = os.pipe()
        def produce():
            time.sleep(delay)
            os.write(write, payload)
            os.close(write)
        writer = threading.Thread(target=produce)
        writer.start()
        spawn = mock.Mock(side_effect=AssertionError('Gateway spawned before identity admission'))
        with os.fdopen(read) as stream, mock.patch.object(
                identity, 'request_json', side_effect=lambda url, end, token: {'id': self.answer(token, end, mismatch)}) as asked, \
                mock.patch.object(lifecycle, '_acquire_instance', side_effect=LookupError('lease reached')) as leased:
            with self.assertRaises((files.InstanceError, LookupError)) as refused:
                lifecycle.supervise(self.fixture.base, self.fixture.instance_id, {}, head=self.manifest['head'],
                                    binary_sha256=hashlib.sha256(binary.read_bytes()).hexdigest(), wall_timeout=2,
                                    stop_grace=.1, spawn=spawn, resources=resources, control_stream=stream)
        writer.join()
        spawn.assert_not_called()
        return str(refused.exception), asked.called, leased.called

    def test_up_refuses_a_foreign_discord_identity_before_gateway_spawn(self):
        frame = (json.dumps(self.frame)+'\n').encode()
        for mismatch in ('antigravity_bot_token', 'silent'):
            with self.subTest(mismatch=mismatch):
                reason, asked, leased = self.up(frame, mismatch)
                self.assertIn('application identity', reason)
                self.assertEqual((asked, leased), (True, False))

    def test_agy_resource_start_without_verification_never_launches_keeper(self):
        from scripts.dev_instance import keeper
        with mock.patch.object(keeper, 'launch') as launch, \
                self.assertRaisesRegex(files.InstanceError, 'verified identity run'):
            lifecycle._supervise_resources(self.manifest, {}, None, {}, None, time.monotonic()+5, .1, None, None)
        launch.assert_not_called()

    def test_o3_validate_accepts_the_agy_credential_set_without_going_live(self):
        result = self.fixture.cli('validate', '--instance', self.fixture.instance_id)
        self.assertEqual((result.returncode, json.loads(result.stdout)), (0, {
            'status': 'DECLARATION_VALID', 'live_ready': False, 'instance_id': self.fixture.instance_id}))

    def test_agy_up_requires_a_complete_admission_before_lease_or_keeper(self):
        frame = (json.dumps(self.frame)+'\n').encode()
        padded = lambda size: frame[:-1] + b' '*(size-len(frame)) + b'\n'
        for name, payload, resources in [('eof', b'', {}), ('partial', frame[:-5], {}), ('no-newline', frame[:-1], {}),
                                         ('no-resources', frame, None), ('4097-byte line', padded(4097), {})]:
            with self.subTest(case=name):
                self.assertEqual(self.up(payload, resources=resources)[1:], (False, False))
        self.assertEqual(self.up(padded(4096)), ('lease reached', True, True))
        self.assertEqual(self.up(frame, delay=.3), ('lease reached', True, True))
        self.assertEqual(self.up(frame, 'antigravity_bot_token', delay=.3)[1:], (True, False))
        (self.root/'credential/notify_bot_token').unlink()
        self.assertEqual(self.up(frame)[1:], (False, False))


class IdentityTransportTests(unittest.TestCase):
    def test_slow_body_is_bounded_by_total_deadline(self):
        from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
        from scripts.dev_instance import identity

        partial_sent = threading.Event()
        release_server = threading.Event()
        result = queue.Queue()

        class Handler(BaseHTTPRequestHandler):
            def log_message(self, *args):
                pass

            def do_GET(self):
                self.send_response(200)
                self.send_header('Content-Length', '15')
                self.end_headers()
                self.wfile.write(b'{"id":')
                partial_sent.set()
                release_server.wait(30)

        server = ThreadingHTTPServer(('127.0.0.1', 0), Handler)
        threading.Thread(target=server.serve_forever, daemon=True).start()
        self.addCleanup(server.server_close)
        self.addCleanup(server.shutdown)

        def request():
            try:
                result.put(identity.request_json(f'http://127.0.0.1:{server.server_port}/slow', 40))
            except Exception as error:
                result.put(error)

        # Fire the transport's deadline callback while a partial response is still open.
        with mock.patch.object(identity, 'time', mock.Mock(monotonic=lambda: 10)), \
                mock.patch.object(identity, 'threading', mock.Mock()) as timers:
            worker = threading.Thread(target=request, daemon=True)
            worker.start()
            try:
                self.assertTrue(partial_sent.wait(15), 'HTTP fixture never sent the partial response')
                timers.Timer.assert_called_once()
                timeout, expire = timers.Timer.call_args.args
                self.assertEqual(timeout, 30)
                timers.Timer.return_value.start.assert_called_once_with()
                expire()
                self.assertIsInstance(result.get(timeout=15), (files.InstanceError, ConnectionError))
            finally:
                release_server.set()
                worker.join(timeout=15)
        self.assertFalse(worker.is_alive())

    def test_dns_wait_is_bounded_without_any_credential_handoff(self):
        from scripts.dev_instance import identity

        resolver_started = threading.Event()
        release_resolver = threading.Event()
        answers = queue.Queue()
        queue_api = mock.Mock(Queue=mock.Mock(return_value=answers), Empty=queue.Empty)

        def slow_resolver(*args, **kwargs):
            resolver_started.set()
            release_resolver.wait(30)
            return []

        def expire_dns(*, timeout):
            self.assertEqual(timeout, 2)
            self.assertTrue(resolver_started.wait(15), 'resolver did not start')
            raise queue.Empty

        with mock.patch.object(identity, 'time', mock.Mock(monotonic=lambda: 10)), \
                mock.patch.object(identity, 'queue', queue_api), \
                mock.patch.object(answers, 'get', side_effect=expire_dns), \
                mock.patch.object(identity.socket, 'getaddrinfo', side_effect=slow_resolver), \
                mock.patch.object(identity.socket, 'socket') as connect:
            try:
                with self.assertRaises(ConnectionError):
                    identity.request_json('http://fixture.invalid:1/', 12, b'SYNTHETIC_AUTH_ONLY')
                answers.get.assert_called_once_with(timeout=2)
                connect.assert_not_called()
            finally:
                release_resolver.set()

    def test_proxy_is_ignored_and_redirect_does_not_forward_credentials(self):
        import threading
        from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
        from scripts.dev_instance import identity
        seen = []
        class Handler(BaseHTTPRequestHandler):
            def log_message(self, *args): pass
            def do_GET(self):
                seen.append(self.path)
                if self.path == '/redirect':
                    self.send_response(302); self.send_header('Location','/forbidden'); self.end_headers()
                else:
                    data = b'{"id":"900001"}'
                    self.send_response(200);self.send_header('Content-Length',str(len(data)));self.end_headers();self.wfile.write(data)
        server = ThreadingHTTPServer(('127.0.0.1',0),Handler)
        thread=threading.Thread(target=server.serve_forever,daemon=True);thread.start()
        self.addCleanup(server.server_close);self.addCleanup(server.shutdown)
        with mock.patch.dict(os.environ, {'HTTP_PROXY':'http://synthetic.invalid:1','HTTPS_PROXY':'http://synthetic.invalid:1'}):
            body=identity.request_json(f'http://127.0.0.1:{server.server_port}/identity',time.monotonic()+15,b'SYNTHETIC_AUTH_ONLY')
            self.assertEqual(body['id'],'900001')
            with self.assertRaises(files.InstanceError):
                identity.request_json(f'http://127.0.0.1:{server.server_port}/redirect',time.monotonic()+15,b'SYNTHETIC_AUTH_ONLY')
        self.assertEqual(seen,['/identity','/redirect'])


class HealthStartupTests(unittest.TestCase):
    def setUp(self):
        from scripts.dev_instance import identity
        self.identity = identity
        self.manifest = {'api': {'port': 18791}, 'instance_id': 'synthetic', 'head': 'a'*40}
        self.body = {'test_instance': {'instance_id': 'synthetic', 'nonce': 'nonce', 'pid': 123}}
        self.clock, self.calls, self.sleeps = 0.0, [], []

    def wait(self, responses, error_url=None, deadline=.05):
        from contextlib import nullcontext
        import urllib.error
        class Response:
            status = 200
            def __init__(self, body):self.body = body
            def read(self, count):return json.dumps(self.body).encode()
            def __enter__(self):return self
            def __exit__(self, *args):pass
        def request(request, **kwargs):
            self.calls.append(request.full_url)
            item = responses.pop(0) if len(responses)>1 else responses[0]
            if type(item) is int:
                raise urllib.error.HTTPError(error_url or request.full_url, item, 'synthetic status', {}, io.BytesIO(b'{}'))
            return Response(item)
        def sleep(delay):
            self.sleeps.append(delay)
            self.clock += delay
        opener = mock.Mock();opener.open.side_effect = request
        with mock.patch.object(self.identity, '_transport', side_effect=lambda end: nullcontext(opener)), mock.patch.object(self.identity.time, 'monotonic', side_effect=lambda:self.clock), mock.patch.object(self.identity.time, 'sleep', side_effect=sleep):
            return self.identity.wait_health(self.manifest, 'nonce', 123, 'b'*64, [], deadline)

    def test_local_health_503_then_200_reaches_ready(self):
        result = self.wait([503, self.body])
        self.assertTrue(result['live_ready'])
        self.assertEqual(self.calls, ['http://127.0.0.1:18791/api/health']*2)
        self.assertEqual(self.sleeps, [.02])

    def test_local_health_500_is_not_retried(self):
        with self.assertRaises(files.InstanceError) as refused:self.wait([500, self.body])
        self.assertEqual(vars(refused.exception), {'status': 500, 'local_health_port': 18791})
        self.assertEqual(str(refused.exception), 'identity or health request was refused')
        self.assertEqual(len(self.calls), 1)
        self.assertEqual(self.sleeps, [])

    def test_health_503_at_other_endpoint_is_not_retried(self):
        for endpoint in ['https://discord.com/api/v10/users/@me',
                         'http://127.0.0.2:18791/api/health',
                         'http://localhost:18791/api/health',
                         'http://127.0.0.1:18792/api/health',
                         'http://127.0.0.1:18791/other',
                         'http://127.0.0.1:18791/api/health?extra=1',
                         'http://user@127.0.0.1:18791/api/health']:
            self.calls.clear();self.sleeps.clear()
            with self.subTest(endpoint=endpoint), self.assertRaises(files.InstanceError):
                self.wait([503, self.body], error_url=endpoint)
            self.assertEqual(len(self.calls), 1)
            self.assertEqual(self.sleeps, [])

    def test_health_503_retry_stops_at_deadline(self):
        with self.assertRaisesRegex(files.InstanceError, 'health did not become available before deadline'):
            self.wait([503])
        self.assertEqual(len(self.calls), 3)
        self.assertAlmostEqual(self.clock, .05)
        self.assertTrue(all(0<delay<=.02 for delay in self.sleeps))

    def test_identity_mismatch_after_503_is_not_retried(self):
        wrong = copy.deepcopy(self.body);wrong['test_instance']['nonce'] = 'foreign'
        with self.assertRaisesRegex(files.InstanceError, 'current instance health identity mismatch'):
            self.wait([503, wrong, self.body])
        self.assertEqual(len(self.calls), 2)
        self.assertEqual(self.sleeps, [.02])


class ControlProtocolTests(unittest.TestCase):
    def setUp(self):
        from scripts.dev_instance import identity
        self.identity = identity
        self.base = IdentityAdmissionTests(methodName='runTest')
        self.base.setUp()
        self.addCleanup(self.base.doCleanups)
        self.root, self.manifest = self.base.root, copy.deepcopy(self.base.manifest)
        self.observed = self.base.probe()
        self.nonce, self.digest = str(uuid.uuid4()), 'a'*64
        self.mode, self.requests, self.paths, self.mutate = 'normal', [], [], lambda value: None
        self.ack = self.root/'runtime/instance-control-ack.json'

    def api(self, name):
        value = getattr(self.identity, name, None)
        self.assertTrue(callable(value), name+' must authenticate the existing lifecycle caller')
        return value

    @staticmethod
    def canonical(value):
        return json.dumps(value, sort_keys=True, separators=(',', ':'), ensure_ascii=False).encode()

    def key(self):
        value = bytearray(b'agentdesk-test-control-key-v1\0')
        for name in sorted(NAMES):
            encoded, raw = name.encode(), (self.root/'credential'/name).read_bytes()
            value.extend(len(encoded).to_bytes(4, 'big')+encoded+len(raw).to_bytes(4, 'big')+raw)
        return hashlib.sha256(value).digest()

    def sign(self, value, direction):
        return hmac.new(self.key(), b'agentdesk-test-control-v1/'+direction+b'\0'+self.canonical(value),
                        hashlib.sha256).hexdigest()

    def start(self):
        import threading
        from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
        self.child = subprocess.Popen([sys.executable, '-c', 'import sys; sys.stdin.read()'],
                                      stdin=subprocess.PIPE, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        def cleanup():
            if self.child.poll() is None: self.child.terminate()
            self.child.wait(timeout=15)
            if not self.child.stdin.closed: self.child.stdin.close()
        self.addCleanup(cleanup)
        owner = self
        class Handler(BaseHTTPRequestHandler):
            def log_message(self, *args): pass
            def do_GET(self):
                owner.paths.append(self.path); self.send_response(403); self.end_headers()
            def do_POST(self):
                owner.paths.append(self.path)
                request = json.loads(self.rfile.read(int(self.headers['Content-Length'])))
                owner.requests.append(request)
                unsigned = {key: value for key, value in request.items() if key != 'proof'}
                if (self.path != '/_agentdesk/test-control' or request['action'] != 'stop'
                        or request['proof'] != owner.sign(unsigned, b'request')):
                    self.send_response(403); self.end_headers(); return
                if owner.mode == 'redirect':
                    self.send_response(302); self.send_header('Location', '/control-forbidden'); self.end_headers(); return
                witness = {'schema':1, 'instance_id':owner.manifest['instance_id'], 'head':owner.manifest['head'],
                           'pid':owner.child.pid, 'binary_sha256':owner.digest, 'nonce':owner.nonce,
                           'port':owner.manifest['api']['port'], 'identities':owner.observed, 'live_ready':False}
                reply = {'schema':1, 'action':request['action'], 'challenge':request['challenge'],
                         'witness':witness, 'accepted':True}
                owner.mutate(reply)
                reply['proof'] = owner.sign(reply, b'response')
                if owner.mode == 'forged': reply['proof'] = '0'*64
                if request['action'] == 'stop':
                    if owner.mode not in {'missing', 'eof-missing'}:
                        ack = copy.deepcopy(reply)
                        if owner.mode == 'old-ack':
                            ack['challenge'] = str(uuid.uuid4()); ack.pop('proof')
                            ack['proof'] = owner.sign(ack, b'response')
                        owner.ack.write_bytes(owner.canonical(ack)); owner.ack.chmod(0o600)
                        if owner.mode == 'public-ack': owner.ack.chmod(0o644)
                        if owner.mode == 'linked-ack': os.link(owner.ack, owner.root/'hardlink-ack')
                    if owner.mode != 'no-exit': owner.child.stdin.close()
                    if owner.mode.startswith('eof'):
                        self.close_connection = True; return
                body = owner.canonical(reply)
                self.send_response(200); self.send_header('Content-Length', str(len(body))); self.end_headers()
                self.wfile.write(body)
        server = ThreadingHTTPServer(('127.0.0.1', 0), Handler)
        self.manifest['api']['port'] = server.server_port
        thread = threading.Thread(target=server.serve_forever, daemon=True); thread.start()
        self.addCleanup(server.server_close); self.addCleanup(server.shutdown)

    def test_single_stop_waits_for_the_original_child(self):
        stop = self.api('cooperative_stop')
        self.start()
        with mock.patch.object(self.child, 'wait', wraps=self.child.wait) as wait:
            result = stop(self.manifest, self.nonce, self.child, self.digest, self.observed, time.monotonic()+15)
            wait.assert_called_once()
        self.assertIsNone(result)
        self.assertEqual(self.child.returncode, 0)
        self.assertEqual([item['action'] for item in self.requests], ['stop'])
        self.assertEqual(str(uuid.UUID(self.requests[0]['challenge'])), self.requests[0]['challenge'])

    def test_only_an_authenticated_and_reaped_restart_consumes_the_stop_ack(self):
        stop = self.api("cooperative_stop")
        self.start()
        wait = self.child.wait

        def inspect_before_wait(*args, **kwargs):
            self.assertTrue(self.ack.is_file())
            return wait(*args, **kwargs)

        with mock.patch.object(self.child, "wait", side_effect=inspect_before_wait):
            stop(self.manifest, self.nonce, self.child, self.digest, self.observed, time.monotonic()+15,
                 prepare_restart=True)
        self.assertEqual(self.child.returncode, 0)
        self.assertFalse(self.ack.exists())

    def test_public_nonce_does_not_authenticate_a_forged_control_reply(self):
        stop = self.api('cooperative_stop'); self.start(); self.mode = 'forged'
        with self.assertRaises(self.identity.ControlRefused):
            stop(self.manifest, self.nonce, self.child, self.digest, self.observed, time.monotonic()+15)

    def test_signed_reply_still_requires_exact_schema_challenge_and_witness(self):
        stop = self.api('cooperative_stop'); self.start(); self.mode = 'no-exit'
        variants = [('schema', True), ('action', 'probe'), ('challenge', str(uuid.uuid4())),
                    ('accepted', False), ('extra', True)]
        for field, value in variants:
            self.mutate = lambda reply, field=field, value=value: reply.__setitem__(field, value)
            with self.subTest(field=field, value=value), self.assertRaises(self.identity.ControlRefused):
                stop(self.manifest, self.nonce, self.child, self.digest, self.observed, time.monotonic()+15)
        self.mutate = lambda reply: reply['witness'].__setitem__('nonce', 'old-run')
        with self.assertRaises(self.identity.ControlRefused):
            stop(self.manifest, self.nonce, self.child, self.digest, self.observed, time.monotonic()+15)
        self.assertEqual(len(self.requests), len(variants)+1)

    def test_valid_http_reply_without_durable_ack_is_refused_before_wait(self):
        stop = self.api('cooperative_stop'); self.start(); self.mode = 'missing'
        with mock.patch.object(self.child, 'wait', wraps=self.child.wait) as wait:
            with self.assertRaises(self.identity.ControlRefused):
                stop(self.manifest, self.nonce, self.child, self.digest, self.observed, time.monotonic()+15)
            wait.assert_not_called()

    def test_eof_is_accepted_only_with_the_signed_fresh_ack(self):
        stop = self.api('cooperative_stop'); self.start(); self.mode = 'eof'
        result = stop(self.manifest, self.nonce, self.child, self.digest, self.observed, time.monotonic()+15)
        self.assertIsNone(result); self.assertEqual(self.child.returncode, 0)

    def test_eof_without_ack_cannot_claim_gateway_exit(self):
        stop = self.api('cooperative_stop'); self.start(); self.mode = 'eof-missing'
        with self.assertRaises(self.identity.ControlRefused):
            stop(self.manifest, self.nonce, self.child, self.digest, self.observed, time.monotonic()+15)

    def test_old_challenge_and_public_ack_files_are_refused(self):
        stop = self.api('cooperative_stop'); self.start(); self.mode = 'old-ack'
        with self.assertRaises(self.identity.ControlRefused):
            stop(self.manifest, self.nonce, self.child, self.digest, self.observed, time.monotonic()+15)

    def test_wait_timeout_cannot_be_replaced_by_http_success(self):
        stop = self.api('cooperative_stop'); self.start(); self.mode = 'no-exit'
        with mock.patch.object(self.child, 'wait', side_effect=subprocess.TimeoutExpired('owned-child', .01)) as wait:
            with self.assertRaises(self.identity.ControlRefused):
                stop(self.manifest, self.nonce, self.child, self.digest, self.observed, time.monotonic()+15)
            wait.assert_called_once()

    def test_ack_must_remain_private_even_with_a_valid_signature(self):
        stop = self.api('cooperative_stop'); self.start(); self.mode = 'public-ack'
        with self.assertRaises(self.identity.ControlRefused):
            stop(self.manifest, self.nonce, self.child, self.digest, self.observed, time.monotonic()+15)

    def test_ack_hardlink_is_not_adopted_as_a_private_acknowledgement(self):
        stop = self.api('cooperative_stop'); self.start(); self.mode = 'linked-ack'
        with self.assertRaises(self.identity.ControlRefused):
            stop(self.manifest, self.nonce, self.child, self.digest, self.observed, time.monotonic()+15)

    def test_removed_epoch_and_control_ready_fields_are_rejected(self):
        stop = self.api('cooperative_stop'); self.start(); self.mode = 'no-exit'
        for field in ('epoch', 'control_ready'):
            self.mutate = lambda reply, field=field: reply.__setitem__(field, 7)
            with self.subTest(field=field), self.assertRaises(self.identity.ControlRefused):
                stop(self.manifest, self.nonce, self.child, self.digest, self.observed, time.monotonic()+15)
        self.assertEqual(len(self.requests), 2)

    def test_post_control_ignores_proxy_and_does_not_follow_redirects(self):
        import threading
        from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
        stop = self.api('cooperative_stop'); self.start(); self.mode = 'redirect'; received = []
        class Proxy(BaseHTTPRequestHandler):
            def log_message(self, *args): pass
            def do_POST(self):
                received.append(self.path); self.send_response(403); self.end_headers()
        server = ThreadingHTTPServer(('127.0.0.1', 0), Proxy)
        threading.Thread(target=server.serve_forever, daemon=True).start()
        self.addCleanup(server.server_close); self.addCleanup(server.shutdown)
        with mock.patch.dict(os.environ, {'HTTP_PROXY':f'http://127.0.0.1:{server.server_port}',
                                         'http_proxy':f'http://127.0.0.1:{server.server_port}',
                                         'NO_PROXY':'', 'no_proxy':''}):
            with self.assertRaises(self.identity.ControlRefused):
                stop(self.manifest, self.nonce, self.child, self.digest, self.observed, time.monotonic()+15)
        self.assertEqual(received, [])
        self.assertEqual(self.paths, ['/_agentdesk/test-control'])

    def test_changed_credential_metadata_refuses_before_any_control_request(self):
        stop = self.api('cooperative_stop'); self.start()
        (self.root/'credential'/NAMES[0]).write_bytes(b'SYNTHETIC_REPLACED')
        with self.assertRaises(self.identity.ControlRefused):
            stop(self.manifest, self.nonce, self.child, self.digest, self.observed, time.monotonic()+15)
        self.assertEqual(self.requests, [])

    def test_observed_inventory_cannot_carry_extra_private_fields(self):
        stop = self.api('cooperative_stop'); self.start()
        observed = copy.deepcopy(self.observed); observed[0]['private'] = 'SYNTHETIC_UNEXPECTED'
        with mock.patch.object(self.identity, '_post_control') as request:
            with self.assertRaises(self.identity.ControlRefused):
                stop(self.manifest, self.nonce, self.child, self.digest, observed, time.monotonic()+15)
            request.assert_not_called()

    def test_cross_rust_public_synthetic_key_and_request_vector(self):
        derive = self.api('_control_key'); mac = self.api('_control_mac')
        for name, value in zip(sorted(NAMES), (b'fixture-announce', b'fixture-claude', b'fixture-codex', b'fixture-notify')):
            (self.root/'credential'/name).write_bytes(value)
        observed = [{**item, **self.identity._credential(self.root, item['name'])[0]} for item in self.observed]
        key = derive(self.root, observed)
        self.assertEqual(key.hex(), 'b5608c372adc5486f387dfa64c820fb55585348284b575a6d206e6de12293d8a')
        request = {'schema':1, 'action':'stop', 'root':'/tmp/adk-control-vector',
                   'instance_id':'12345678-1234-4234-8234-123456789abc',
                   'nonce':'22345678-1234-4234-8234-123456789abc',
                   'challenge':'32345678-1234-4234-8234-123456789abc'}
        self.assertEqual(mac(key, b'request', request),
                         'ab2729a91124a68241bd4ddd2ee230cc3c6291238b957c382512951fba238249')

    def test_key_derivation_uses_exact_raw_file_bytes_including_final_newline(self):
        derive = self.api('_control_key')
        path = self.root/'credential'/NAMES[0]
        path.write_bytes(path.read_bytes()+b'\n')
        observed = [{**item, **self.identity._credential(self.root, item['name'])[0]} for item in self.observed]
        self.assertEqual(derive(self.root, observed), self.key())


if __name__ == '__main__': unittest.main()
