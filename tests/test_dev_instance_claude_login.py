"""Explicit default Claude login binding, without reading login material."""
import copy
import hashlib
import json
import stat
from pathlib import Path
from unittest import TestCase
from unittest.mock import patch

from tests import test_dev_instance as declarations
from scripts.dev_instance.files import InstanceError
from scripts.dev_instance.manifest import child_environment, validate


def answer_claude_prompts(slot):
    profile, workspace = slot/'profile', slot/'workspace'
    for directory in (slot, profile, workspace):
        directory.mkdir(mode=0o700, parents=True, exist_ok=True)
    path = profile/'.claude.json'
    state = json.loads(path.read_text()) if path.exists() else {}
    path.write_text(json.dumps({**state, 'projects': {str(workspace): {'hasTrustDialogAccepted': True}}}))
    (profile/'settings.json').write_text(json.dumps({'skipDangerousModePermissionPrompt': True}))
    return profile


class ClaudeLoginTests(TestCase):
    def setUp(self):
        self.fixture = declarations.InstanceDeclarationTests()
        self.fixture.setUp()
        self.addCleanup(self.fixture.doCleanups)
        home = self.fixture.home
        self.slot = home / '.adk/dev/claude-login/slot-3'
        self.profile = answer_claude_prompts(self.slot)
        self.login = {'mode': 'default_active', 'account_slot': 3, 'login_home': str(home),
                      'config_dir': str(self.profile), 'cli': str(home / '.local/share/claude/versions/fixture')}

    def test_prepare_never_answers_the_claude_prompts_for_a_person(self):
        import shutil
        from scripts.dev_instance.config import BlockedClaudeLogin
        shutil.rmtree(self.slot)
        path = self.profile/'.claude.json'
        settings = self.profile/'settings.json'
        root = self.fixture.base/self.fixture.instance_id
        def blocked():
            with self.assertRaisesRegex(BlockedClaudeLogin, 'not answered yet') as raised:
                self.fixture.prepare(claude_login=self.login)
            self.assertFalse(root.exists())
            return raised.exception.login[0]
        for _ in range(2):
            command = blocked()
            self.assertEqual(json.loads(path.read_text()), {'hasCompletedOnboarding': True, 'theme': 'dark'})
            self.assertEqual(stat.S_IMODE(path.stat().st_mode), 0o600)
            self.assertFalse(settings.exists())
        self.assertIn(f"cd {self.slot/'workspace'} && CLAUDE_CONFIG_DIR={self.profile} CLAUDE_SECURESTORAGE_CONFIG_DIR='' "
                      f"{self.login['cli']} --dangerously-skip-permissions", command)
        trusted = {str(self.slot/'workspace'): {'hasTrustDialogAccepted': True}}
        for projects, consent in [(trusted, {}), ({}, {'skipDangerousModePermissionPrompt': True}),
                                  (trusted, {'skipDangerousModePermissionPrompt': 'true'})]:
            path.write_text(json.dumps({'projects': projects})); settings.write_text(json.dumps(consent))
            with self.subTest(projects=projects, consent=consent):
                blocked()
        answer_claude_prompts(self.slot)
        manifest = self.fixture.prepare(claude_login=self.login)
        root = Path(manifest['root'])
        self.assertEqual(list((root/'credential').iterdir()), [])
        self.assertEqual(list((root/'home/.adk/profiles/codex/test-codex').iterdir()), [])
        self.assertFalse((self.fixture.home/'.claude').exists())
        self.assertFalse(list((root/'home').rglob('.credentials.json')))
        self.assertEqual(validate(self.fixture.base, manifest['instance_id'], {})['claude_login'], manifest['claude_login'])

    def test_opt_in_log_capture_keeps_initial_evidence_beyond_the_old_tail(self):
        from scripts.dev_instance import driver
        manifest = self.fixture.prepare(claude_login=self.login)
        root = Path(manifest['root'])
        first = 'PreparationHold reason=composer_unread\n'
        tail = 'END_OF_CAPTURE\n'
        text = first + 'safe diagnostic line\n'*9000 + tail
        (root/'logs/dcserver.stdout.log').write_text(text)
        self.assertNotIn(first, text[-131072:])
        capture = driver.preserve_instance_log(manifest)
        self.assertGreater(capture['source_bytes'], 131072)
        self.assertEqual(capture['status'], 'SAVED')
        self.assertEqual(capture['limit_bytes'], 8*1024*1024)
        saved = root/capture['path']
        self.assertTrue(saved.read_text().startswith(first))
        self.assertTrue(saved.read_text().endswith(tail))
        self.assertEqual(stat.S_IMODE(saved.stat().st_mode), 0o600)

    def test_log_capture_without_opt_in_does_not_read_or_create_any_file(self):
        from scripts.dev_instance import driver
        manifest = self.fixture.prepare()
        root = Path(manifest['root'])
        source = root/'logs/dcserver.stdout.log'
        source.write_text('private diagnostic')

        def files():
            return {path: (path.lstat().st_mode, path.read_bytes() if path.is_file() else None)
                    for path in root.rglob('*')}

        before = files()
        with patch('os.open', side_effect=AssertionError('must not open files')), \
                patch('io.open', side_effect=AssertionError('must not open files')), \
                patch('builtins.open', side_effect=AssertionError('must not open files')):
            self.assertIsNone(driver.preserve_instance_log(manifest))
            self.assertIsNone(driver.preserve_instance_log({}))
        self.assertEqual(files(), before)
        changed = {**manifest, 'claude_login': self.login, 'root': str(self.fixture.home/'outside')}
        with self.assertRaises(InstanceError):
            driver.preserve_instance_log(changed)

    def test_opt_in_log_capture_redacts_and_refuses_links_or_oversize(self):
        import os
        from scripts.dev_instance import driver
        manifest = self.fixture.prepare(claude_login=self.login)
        root = Path(manifest['root'])
        source = root/'logs/dcserver.stdout.log'
        source.write_text('https://private.invalid/path person@example.invalid token=private-value\n'
                          'Account: private-identity\n' + 'opaque_'+'x'*60+'\n'
                          '{"token":"json-private-value"}\n{"organizationName":"json-private-identity"}\n'
                          'authorization=Bearer short-private-header\n')
        capture = driver.preserve_instance_log(manifest)
        saved = root/capture['path'];text = saved.read_text()
        for value in ['private.invalid', 'person@example.invalid', 'private-value', 'private-identity', 'x'*60, 'json-private-value', 'json-private-identity', 'short-private-header']:
            self.assertNotIn(value, text)
        self.assertIn('<redacted>', text)
        saved.unlink();source.unlink()
        outside = self.fixture.home/'outside-log';outside.write_text('do not read')
        for kind in ['symlink', 'hardlink', 'oversize']:
            if kind == 'symlink':source.symlink_to(outside)
            elif kind == 'hardlink':os.link(outside, source)
            else:source.write_bytes(b'x'*(8*1024*1024+1))
            with self.subTest(kind=kind), self.assertRaises((InstanceError, OSError)):
                driver.preserve_instance_log(manifest)
            self.assertFalse(saved.exists())
            source.unlink()
        self.assertEqual(outside.read_text(), 'do not read')

    def test_opt_in_log_capture_redacts_cookie_and_secret_fields(self):
        from scripts.dev_instance import driver
        manifest = self.fixture.prepare(claude_login=self.login)
        root = Path(manifest['root'])
        fields = [('Cookie: ', 'short-cookie-a'), ('Set-Cookie: ', 'short-cookie-b'),
                  ('client_secret=', 'short-client-a'), ('CLIENT-SECRET: ', 'short-client-b'),
                  ('{"client_secret":"', 'short-client-c'), ('{"Cookie":"', 'short-cookie-c'),
                  ('private_key=', 'short-private-a'), ('{"secret":"', 'short-secret-a')]
        source = root/'logs/dcserver.stdout.log'
        source.write_text('SAFE_EARLY_EVIDENCE\n'+''.join(key+value+('"}' if key.startswith('{') else '')+'\n' for key, value in fields))
        capture = driver.preserve_instance_log(manifest)
        text = (root/capture['path']).read_text()
        self.assertTrue(text.startswith('SAFE_EARLY_EVIDENCE\n'))
        for key, value in fields:
            with self.subTest(field=key):self.assertNotIn(value, text)
        self.assertEqual(text.count('<redacted>'), len(fields))

    def test_no_opt_in_leaves_claude_profile_empty_and_isolated(self):
        manifest = self.fixture.prepare()
        root = Path(manifest['root'])
        profile = root/'home/.adk/profiles/claude/test-claude'
        self.assertFalse(list(root.rglob('.claude.json')))
        self.assertFalse(list(profile.iterdir()))
        self.assertFalse(list((root/'credential').iterdir()))
        env = child_environment(manifest, {})
        self.assertEqual(env['CLAUDE_CONFIG_DIR'], str(profile))
        self.assertNotIn('AGENTDESK_CLAUDE_PATH', env)

    def test_opt_in_binds_manifest_receipt_and_only_claude_catalog(self):
        m = self.fixture.prepare(claude_login=self.login)
        root = Path(m['root'])
        expected = self.login
        self.assertEqual(m['claude_login'], expected)
        self.assertEqual(json.loads((root/'receipt.json').read_text())['claude_login'], expected)
        org = json.loads((root/'config/org.yaml').read_text())
        self.assertEqual(org['provider_auth_profiles']['test-claude']['home'], expected['config_dir'])
        self.assertEqual(org['provider_auth_profiles']['test-codex']['home'], str(root/'home/.adk/profiles/codex/test-codex'))
        workspaces = {'claude': str(self.slot/'workspace'), 'codex': str(root/'home/workspaces/codex')}
        self.assertEqual({name: agent['workspace'] for name, agent in org['agents'].items()}, workspaces)
        config = json.loads((root/'config/agentdesk.yaml').read_text())
        self.assertEqual({provider: channel['workspace'] for agent in config['agents']
                          for provider, channel in agent['channels'].items()}, workspaces)
        self.assertEqual(config['workspaces']['lab']['tools_dir'], workspaces['claude'])
        env = child_environment(m, {})
        self.assertEqual(env['HOME'], str(root/'home'))
        self.assertEqual(env['CLAUDE_CONFIG_DIR'], expected['config_dir'])
        self.assertEqual(env['CODEX_HOME'], str(root/'home/.adk/profiles/codex/test-codex'))
        from scripts.dev_instance.config import provider_runtime_path
        self.assertEqual(env['PATH'], provider_runtime_path(self.fixture.worktree, True))
        self.assertFalse(any((root/'home').rglob('auth.json')))
        self.assertEqual(list((root/'credential').iterdir()), [])
        self.assertEqual(validate(self.fixture.base, m['instance_id'], {})['claude_login'], expected)

    def test_no_opt_in_keeps_original_declaration_and_runtime_path(self):
        m = self.fixture.prepare()
        self.assertNotIn('claude_login', m)
        self.assertNotIn('claude_login', json.loads((Path(m['root'])/'receipt.json').read_text()))
        self.assertEqual(child_environment(m, {})['PATH'], str(self.fixture.worktree/'target/debug')+':/usr/bin:/bin')

    def test_claude_login_refuses_to_start_without_owned_resources(self):
        from scripts.dev_instance import lifecycle
        manifest = self.fixture.prepare(claude_login=self.login)
        with self.assertRaisesRegex(InstanceError, 'a Claude login requires owned runtime resources'):
            lifecycle.supervise(self.fixture.base, manifest['instance_id'], {}, binary_sha256='0'*64,
                                head=manifest['head'], wall_timeout=5, stop_grace=.1, resources=None)

    def test_slot_one_and_noncanonical_binding_are_rejected_before_create(self):
        for key, value in [('account_slot', 1), ('account_slot', True), ('mode', 'implicit'),
                           ('config_dir', str(self.fixture.home/'other')), ('config_dir', str(self.fixture.home/'.claude')),
                           ('config_dir', str(self.slot.with_name('slot-2')/'profile')),
                           ('config_dir', str(self.fixture.base/self.fixture.instance_id/'home/.adk/profiles/claude/test-claude')),
                           ('extra', 'forbidden')]:
            with self.subTest(key=key, value=value):
                changed = {**self.login, key: value}
                with self.assertRaises(InstanceError):
                    self.fixture.prepare(claude_login=changed)
                self.assertFalse((self.fixture.base/self.fixture.instance_id).exists())

    def test_changed_binding_is_rejected_even_if_receipt_is_changed(self):
        m = self.fixture.prepare(claude_login=self.login)
        root = Path(m['root'])
        for name in ['manifest.json', 'receipt.json']:
            d = json.loads((root/name).read_text());d['claude_login']['config_dir'] = str(self.fixture.home/'other')
            (root/name).write_text(json.dumps(d))
        with self.assertRaises(InstanceError):
            validate(self.fixture.base, m['instance_id'], {})

    def test_discovery_uses_only_active_slot_and_discards_private_fields(self):
        from scripts.dev_instance.config import active_claude_login
        from types import SimpleNamespace
        output = json.dumps({'activeAccountNumber': 3, 'accounts': [{'number': 1, 'email': 'private@example.invalid'}]})
        executable = self.fixture.home/'.local/bin/claude'
        executable.parent.mkdir(parents=True)
        executable.write_text('fixture executable')
        with patch('scripts.dev_instance.config.subprocess.run', return_value=SimpleNamespace(returncode=0, stdout=output)) as run:
            value = active_claude_login(self.fixture.home)
        self.assertEqual(value['account_slot'], 3)
        self.assertNotIn('private@example.invalid', json.dumps(value))
        self.assertEqual(run.call_args.args[0][-2:], ['list', '--json'])
        with patch('scripts.dev_instance.config.subprocess.run', return_value=SimpleNamespace(returncode=0, stdout='{"activeAccountNumber":1}')):
            with self.assertRaises(InstanceError):active_claude_login(self.fixture.home)

    def test_discovery_timeout_rejects_without_exposing_output(self):
        from scripts.dev_instance.config import active_claude_login
        import subprocess
        with patch('scripts.dev_instance.config.subprocess.run', side_effect=subprocess.TimeoutExpired(['cswap', 'list'], 30, output='private@example.invalid')):
            with self.assertRaises(InstanceError) as raised:
                active_claude_login(self.fixture.home)
        self.assertNotIn('private@example.invalid', str(raised.exception))

    def test_opt_in_does_not_expose_codex_and_uses_claude_override(self):
        import shutil
        import subprocess
        outside = self.fixture.home / '.local/bin/codex'
        outside.parent.mkdir(parents=True)
        outside.write_text('#!/bin/sh\nexit 99\n')
        outside.chmod(0o700)
        cli = Path(self.login['cli'])
        cli.parent.mkdir(parents=True)
        cli.write_text('#!/bin/sh\nprintf "fixture-claude-version\\n"\n')
        cli.chmod(0o700)
        manifest = self.fixture.prepare(claude_login=self.login)
        env = child_environment(manifest, {})
        legacy = copy.deepcopy(manifest)
        legacy.pop('claude_login')
        previous = child_environment(legacy, {})
        self.assertNotEqual(shutil.which('codex', path=env['PATH']), str(outside))
        import sys
        expected_path = previous['PATH']
        if sys.platform == 'darwin':
            formula = next(p for p in (Path('/opt/homebrew/opt/tmux/bin'), Path('/usr/local/opt/tmux/bin')) if p.exists())
            expected_path += ':'+str(formula.resolve(strict=True))
        self.assertEqual(env['PATH'], expected_path)
        self.assertNotIn('/opt/homebrew/bin', env['PATH'].split(':'))
        self.assertEqual(shutil.which('codex', path=env['PATH']),
                         shutil.which('codex', path=previous['PATH']))
        self.assertEqual(env['CODEX_HOME'], previous['CODEX_HOME'])
        self.assertNotIn('AGENTDESK_CLAUDE_PATH', previous)
        self.assertEqual(env['AGENTDESK_CLAUDE_PATH'], str(cli))
        probe = subprocess.run([env['AGENTDESK_CLAUDE_PATH'], '--version'], env=env,
                               capture_output=True, text=True, check=True)
        self.assertEqual(probe.stdout, 'fixture-claude-version\n')
        self.assertFalse((Path(manifest['root'])/'home/.adk/profiles/codex/test-codex/auth.json').exists())


    def test_instances_share_the_slot_profile_and_removal_keeps_it(self):
        from scripts.dev_instance.down import remove
        from scripts.dev_instance.files import claude_output_link
        from scripts.dev_instance.turn_evidence import provider_input
        (self.profile/'kept').write_text('person state')
        def state():
            return {str(p): (p.stat().st_ino, p.read_bytes()) for p in self.slot.rglob('*') if p.is_file()}
        before = state()
        manifests = []
        for _ in range(2):
            self.fixture.instance_id = str(declarations.uuid.uuid4())
            manifests.append(self.fixture.prepare(claude_login=self.login))
        for m in manifests:
            self.assertEqual(child_environment(m, {})['CLAUDE_CONFIG_DIR'], str(self.profile))
        self.assertEqual(state(), before)
        root = Path(manifests[0]['root'])
        transcript = self.profile/'projects/-work/5e55.jsonl'
        transcript.parent.mkdir(parents=True)
        transcript.write_text(json.dumps({'sessionId': '5e55', 'type': 'user', 'message': {'content': 'MARK'}}))
        self.assertEqual(provider_input(root, 'claude', 'MARK'), (transcript, '5e55'))
        import os
        relative = ('tmp', f'claude-{os.geteuid()}', '-work', '5e55', 'tasks', 'a1f.output')
        link = root.joinpath(*relative)
        link.parent.mkdir(parents=True)
        parent = os.open(link.parent, os.O_RDONLY)
        self.addCleanup(os.close, parent)
        for home, allowed in ((root/'home/.adk/profiles/claude/test-claude', False), (self.profile, True)):
            link.unlink(missing_ok=True)
            link.symlink_to(home/'projects/-work/5e55/subagents/agent-a1f.jsonl')
            with self.subTest(home=home):
                self.assertEqual(claude_output_link(root, relative, parent, link.lstat()), allowed)
        before = state()
        with patch.object(Path, 'home', return_value=self.fixture.home):
            for m in manifests:
                self.assertEqual(remove(self.fixture.base, m['instance_id'], {})['status'], 'REMOVED')
        self.assertEqual(state(), before)

    def test_login_home_comes_from_the_binding_and_must_own_the_pool(self):
        with patch.object(Path, 'home', return_value=self.fixture.base/'runtime-home'):
            m = self.fixture.prepare(claude_login=self.login)
            self.assertEqual(m['claude_login']['login_home'], self.login['login_home'])
            self.assertEqual(child_environment(m, {})['CLAUDE_CONFIG_DIR'], m['claude_login']['config_dir'])
        foreign = self.fixture.home/'foreign'
        changed = {**self.login, 'login_home': str(foreign),
                   'config_dir': str(foreign/'.claude'), 'cli': str(foreign/'.local/bin/claude')}
        with self.assertRaises(InstanceError):
            from scripts.dev_instance.manifest import declared_manifest
            declared_manifest(self.fixture.base, m['instance_id'], self.fixture.worktree,
                              m['head'], m['profile'], m['api']['port'], m['postgres']['port'], changed)

    def test_legacy_global_binding_can_still_be_removed_without_launch(self):
        from scripts.dev_instance.down import remove
        m = self.fixture.prepare(claude_login=self.login)
        root = Path(m['root'])
        for name in ['manifest.json', 'receipt.json']:
            path = root/name
            value = json.loads(path.read_text())
            value['claude_login']['config_dir'] = str(self.fixture.home/'.claude')
            path.write_text(json.dumps(value))
        path = root/'config/org.yaml'
        org = json.loads(path.read_text())
        org['provider_auth_profiles']['test-claude']['home'] = str(self.fixture.home/'.claude')
        path.write_text(json.dumps(org))
        with self.assertRaises(InstanceError):
            child_environment(json.loads((root/'manifest.json').read_text()), {})
        with patch.object(Path, 'home', return_value=self.fixture.home):
            self.assertEqual(remove(self.fixture.base, m['instance_id'], {})['status'], 'REMOVED')
        self.assertFalse(root.exists())

    def test_opt_in_exposes_only_the_dedicated_tmux_directory(self):
        import shutil
        import subprocess
        if shutil.which('tmux', path='/usr/bin:/bin'):
            self.skipTest('host /usr/bin has tmux; the darwin PATH this test models has none there')
        directory = self.fixture.home/'formula/tmux/bin'
        directory.mkdir(parents=True)
        binary = directory/'tmux'
        binary.write_text('#!/bin/sh\nprintf "fixture-tmux\\n"\n')
        binary.chmod(0o700)
        outside = self.fixture.home/'.local/bin/codex'
        outside.parent.mkdir(parents=True)
        outside.write_text('#!/bin/sh\nexit 99\n')
        outside.chmod(0o700)
        m = self.fixture.prepare(claude_login=self.login)
        with patch('scripts.dev_instance.config.sys.platform', 'darwin'), patch('scripts.dev_instance.config.TMUX_FORMULA_BINS', (directory,), create=True):
            env = child_environment(m, {})
            self.assertEqual(env['PATH'], str(self.fixture.worktree/'target/debug')+':/usr/bin:/bin:'+str(directory))
            self.assertEqual(shutil.which('tmux', path=env['PATH']), str(binary))
            self.assertIsNone(shutil.which('codex', path=env['PATH']))
            result = subprocess.run(['tmux', '--version'], env=env, capture_output=True, text=True, check=True)
            self.assertEqual(result.stdout, 'fixture-tmux\n')
            (directory/'codex').write_text('unexpected executable')
            with self.assertRaises(InstanceError):child_environment(m, {})

    @patch("scripts.dev_instance.config.sys.platform", "linux")
    def test_linux_launch_refuses_redirected_slot_and_legacy_operating_home(self):
        home = self.fixture.home
        slot = self.slot
        credential = slot / ".credentials.json"
        credential.write_text("SYNTHETIC_TEST_LOGIN")
        credential.chmod(0o600)
        login = {**self.login, "mode": "test_slot"}
        manifest = self.fixture.prepare(claude_login=login)
        data = manifest["claude_login"]["config_dir"]
        self.assertEqual(child_environment(manifest, {})["CLAUDE_CONFIG_DIR"], data)
        backup = home / ".claude-swap-backup"
        slot.parent.rename(backup)
        slot.parent.symlink_to(backup, target_is_directory=True)
        operating = backup / "slot-3/.credentials.json"
        operating.write_text("SYNTHETIC_OPERATING_LOGIN")
        with patch.object(Path, "open", side_effect=AssertionError("must not open credentials")):
            for binding in (manifest["claude_login"], {**self.login, "config_dir": str(home / ".claude")}):
                with self.subTest(mode=binding["mode"]), self.assertRaises(InstanceError):
                    child_environment({**manifest, "claude_login": binding}, {})
        self.assertFalse(list(Path(manifest["root"]).rglob(".credentials.json")))
        self.assertEqual(operating.read_text(), "SYNTHETIC_OPERATING_LOGIN")

    def test_linux_test_slot_blocks_until_login_and_never_touches_operating_credentials(self):
        import contextlib
        import io
        import os
        from scripts.dev_instance import __main__ as cli
        from scripts.dev_instance.config import validate_claude_login
        home = self.fixture.home
        executable = home/'.local/share/claude/versions/fixture'
        executable.parent.mkdir(parents=True)
        executable.write_text('#!/bin/sh\n'); executable.chmod(0o700)
        (home/'.local/bin').mkdir(parents=True)
        (home/'.local/bin/claude').symlink_to(executable)
        sentinel = 'OPERATING_LOGIN_SENTINEL'
        operating = [home/'.claude/.credentials.json', home/'.claude-swap-backup/slot-2/.credentials.json']
        for path in operating:
            path.parent.mkdir(parents=True); path.write_text(sentinel); path.chmod(0)
        profile_file = home/'profile.json'
        profile_file.write_text(json.dumps(declarations.profile()))
        def prepare():
            output = io.StringIO()
            with patch.object(Path, 'home', return_value=home), patch('scripts.dev_instance.config.sys.platform', 'linux'), \
                    contextlib.redirect_stdout(output):
                code = cli.main(['prepare', str(self.fixture.worktree), '--profile', str(profile_file), '--claude-login',
                                 '--claude-slot', '2', '--instance', self.fixture.instance_id])
            return code, json.loads(output.getvalue())
        slot = home/'.adk/dev/claude-login/slot-2'
        code, blocked = prepare()
        self.assertEqual((code, blocked['status']), (4, 'BLOCKED'))
        profile = slot/'profile'
        command = (f'install -d -m 700 {slot} {profile} {slot/"workspace"} && cd {slot/"workspace"} && '
                   f'CLAUDE_CONFIG_DIR={profile} CLAUDE_SECURESTORAGE_CONFIG_DIR={slot} {executable} --dangerously-skip-permissions')
        self.assertEqual((blocked['reason'], blocked['login'][0]), ('Claude test login slot has no login', command))
        self.assertFalse((self.fixture.base/self.fixture.instance_id).exists())
        (slot/'.credentials.json').write_text('SYNTHETIC_SLOT_LOGIN'); (slot/'.credentials.json').chmod(0o200)
        code, blocked = prepare()
        self.assertEqual((code, blocked['status'], blocked['login'][0]), (4, 'BLOCKED', command))
        self.assertIn('not answered yet', blocked['reason'])
        answer_claude_prompts(slot)
        code, manifest = prepare()
        self.assertEqual(code, 0, manifest)
        root = Path(manifest['root'])
        data = profile
        self.assertEqual((manifest['claude_login']['mode'], manifest['claude_login']['config_dir']), ('test_slot', str(data)))
        self.assertEqual(child_environment(manifest, {})['CLAUDE_CONFIG_DIR'], str(data))
        self.assertEqual(json.loads((root/'config/org.yaml').read_text())['provider_auth_profiles']['test-claude']['home'], str(data))
        self.assertEqual(sorted(os.listdir(slot)), ['.credentials.json', 'profile', 'workspace'])
        self.assertEqual(list((root/'home/.adk/profiles/claude/test-claude').iterdir()), [])
        self.assertFalse([p for p in root.rglob('*') if p.is_file() and sentinel in p.read_text(errors='replace')])
        self.assertFalse(list(root.rglob('.credentials.json')))
        for path in operating:
            self.assertEqual((path.stat().st_mode & 0o777, path.stat().st_size), (0, len(sentinel)))
        with self.assertRaises(InstanceError):
            validate_claude_login({**manifest['claude_login'], 'config_dir': str(home/'.claude')}, home)
        slot.rename(home/'moved-slot'); slot.symlink_to(home/'.claude')
        with self.assertRaises(InstanceError):
            child_environment(manifest, {})

    def check_codex_slot_loss(self, invoke, manifest, source, executable, env):
        import os
        from scripts.dev_instance.lifecycle import CleanupPending
        from scripts.dev_instance.manifest import resource_plan

        home = self.fixture.home
        root = Path(manifest['root'])
        worktree = self.fixture.worktree
        (worktree / '.git/info/exclude').write_text('target/\n')
        binary = worktree / 'target/debug/agentdesk'
        binary.parent.mkdir(parents=True)
        binary.write_bytes(b'fixture')
        binary.chmod(0o775)
        resources = home / 'resources.json'
        resources.write_text(json.dumps(dict(postgres_bin=str(executable), initdb_bin=str(executable),
                                             psql_bin=str(executable), hc_bin=str(executable), startup_timeout=.1,
                                             stop_grace=.1, max_aux=resource_plan(env)[0], pg_pool=4, pg_reserve=1)))
        up = ['up', '--instance', root.name, '--head', manifest['head'], '--resources', str(resources),
              '--binary-sha256', hashlib.sha256(binary.read_bytes()).hexdigest(), '--wall-timeout', '2', '--stop-grace', '.1']
        frame = dict(kind='admission', schema=1, identities=dict(command_bot_token='900003', claude_bot_token='900001',
                                                                codex_bot_token='900002', notify_bot_token='900006'))
        def lose_slot(*args, **kwargs):
            source.unlink()
            return frame['identities']

        read, write = os.pipe()
        with os.fdopen(write, 'w') as writer:
            print(json.dumps(frame), file=writer)
        with os.fdopen(read) as stream, patch('sys.stdin', stream), \
                patch('scripts.dev_instance.identity.probe', side_effect=lose_slot), \
                patch('scripts.dev_instance.keeper.launch', side_effect=CleanupPending(None)):
            code, blocked = invoke(up)
        self.assertFalse(source.exists())
        with self.subTest(path='identity lookup'):
            self.assertEqual((code, blocked['status'], any(self.fixture.base.glob('.gateway*.lease')),
                              (root / 'runtime/agentdesk').exists()), (4, 'BLOCKED', False, False))
        return up

    def test_codex_standalone_release_is_admitted_only_in_the_slot_hosts_installation(self):
        from scripts.dev_instance.config import codex_slot_dir, host_codex_login

        home = self.fixture.home
        root = self.fixture.base / self.fixture.instance_id
        slot = codex_slot_dir(home, 1)
        slot.mkdir(mode=0o700, parents=True)
        (slot / "auth.json").write_bytes(b"synthetic test login")
        (slot / "auth.json").chmod(0o600)
        release = ".codex/packages/standalone/releases/0.179.0/bin/codex"
        cli = home / release
        cli.parent.mkdir(parents=True)
        cli.write_bytes(bytes.fromhex("7f454c46"))
        cli.chmod(0o700)
        launcher = home / ".local/bin/codex"
        launcher.parent.mkdir(parents=True, exist_ok=True)
        launcher.symlink_to(cli)
        with patch('scripts.dev_instance.config.discover_codex_cli', return_value=str(cli)):
            login = host_codex_login(home, 1, root)
        for location in (home / ".codex/tmp/bin/codex", home / "other" / release,
                         cli.with_name("codex-wrapper"), cli.parent.parent / "codex",
                         cli.parent.parent.parent / ".cache/bin/codex"):
            location.parent.mkdir(parents=True, exist_ok=True)
            location.write_bytes(cli.read_bytes())
            location.chmod(0o700)
            with self.subTest(path=location), self.assertRaises(InstanceError):
                self.fixture.prepare(codex_login={**login, "cli": str(location)})
        manifest = self.fixture.prepare(codex_login=login)
        self.assertEqual(host_codex_login(home, 1, root), login)
        self.assertEqual(child_environment(manifest, {})["AGENTDESK_CODEX_PATH"], str(cli))
        self.assertEqual(validate(self.fixture.base, root.name, {})["codex_login"], login)

    def test_codex_test_slot_blocks_until_login_and_isolates_codex_home(self):
        import contextlib
        import io
        import os
        from scripts.dev_instance import __main__ as cli

        home = self.fixture.home
        root = self.fixture.base / self.fixture.instance_id
        executable = home / '.local/bin/codex'
        executable.parent.mkdir(parents=True)
        executable.write_bytes(b'\x7fELFfixture')
        executable.chmod(0o700)
        production = home / '.codex/auth.json'
        production.parent.mkdir(mode=0o700)
        production.write_bytes(b'OPERATING_SENTINEL')
        production.chmod(0)
        profile = home / 'profile.json'
        profile.write_text(json.dumps(declarations.profile()))
        slot = home / '.adk/dev/codex-login/slot-1'
        output = root / 'home/.adk/profiles/codex/test-codex/auth.json'
        command = ['prepare', str(self.fixture.worktree), '--profile', str(profile),
                   '--instance', root.name, '--codex-login']

        def invoke(args):
            stdout = io.StringIO()
            with patch.dict(os.environ, {'HOME': str(home), 'PATH': str(executable.parent)}, clear=True), \
                    patch.object(Path, 'home', return_value=home), contextlib.redirect_stdout(stdout):
                code = cli.main(args)
            return code, json.loads(stdout.getvalue())

        def check_blocked(login_allowed):
            code, blocked = invoke(command)
            self.assertEqual((code, blocked['status'], blocked['live_ready']), (4, 'BLOCKED', False))
            self.assertFalse(root.exists())
            if login_allowed:
                self.assertIn(f'CODEX_HOME={slot} codex login', blocked['login'])
            else:
                self.assertEqual(blocked['login'], [])
                self.assertNotIn('codex login', json.dumps(blocked))

        check_blocked(True)
        slot.parent.symlink_to(production.parent)
        with self.subTest(path='linked parent'):
            check_blocked(False)
        slot.parent.unlink()
        slot.parent.mkdir()
        slot.symlink_to(production.parent)
        with self.subTest(path='linked slot'):
            check_blocked(False)
        slot.unlink()
        slot.mkdir(mode=0o700)
        check_blocked(True)
        slot.chmod(0o750)
        with self.subTest(path='shared empty slot'):
            check_blocked(False)
        slot.chmod(0o700)
        source = slot / 'auth.json'
        for target in (production, home / 'absent'):
            source.symlink_to(target)
            with self.subTest(link=target):
                check_blocked(False)
            source.unlink()
        source.write_bytes(b'SYNTHETIC_TEST_LOGIN')
        source.chmod(0o600)
        other = slot / 'linked'
        os.link(source, other)
        with self.subTest(path='hard link'):
            check_blocked(False)
        other.unlink()
        self.assertEqual(invoke([*command, '--codex-slot', '4'])[0], 2)
        self.assertFalse(root.exists())

        for bad in (0o644, 0o400):
            source.chmod(bad)
            with self.subTest(mode=bad):
                check_blocked(False)
        source.chmod(0o600)
        slot.chmod(0o750)
        with self.subTest(path='shared slot'):
            check_blocked(False)
        slot.chmod(0o700)
        from scripts.dev_instance.config import check_codex_slot, discover_codex_cli

        def lost_slot(value, **options):
            if options.get('read'):
                source.unlink()
            return check_codex_slot(value, **options)

        with patch('scripts.dev_instance.manifest.check_codex_slot', side_effect=lost_slot):
            self.assertEqual(invoke(command)[0], 4)
        self.assertFalse(root.exists())
        source.write_bytes(b'SYNTHETIC_TEST_LOGIN')
        source.chmod(0o600)
        code, manifest = invoke(command)
        self.assertEqual(code, 0, manifest)
        self.assertEqual(manifest['codex_login'], {'mode': 'test_slot', 'account_slot': 1, 'login_home': str(slot),
                                                 'codex_home': str(output.parent), 'cli': str(executable)})
        self.assertEqual(manifest['codex_login'], json.loads((root / 'receipt.json').read_text())['codex_login'])
        self.assertNotIn('SYNTHETIC_TEST_LOGIN', json.dumps(manifest))
        env = child_environment(manifest, {'CODEX_HOME': str(production.parent)})
        self.assertEqual((env['CODEX_HOME'], env['AGENTDESK_CODEX_PATH']), (str(output.parent), str(executable)))
        self.assertEqual((stat.S_IMODE(output.stat().st_mode), output.stat().st_nlink), (0o600, 1))
        self.assertFalse(output.samefile(source))
        self.assertEqual(output.read_bytes(), b'SYNTHETIC_TEST_LOGIN')
        self.assertEqual(stat.S_IMODE(production.stat().st_mode), 0)
        up = self.check_codex_slot_loss(invoke, manifest, source, executable, env)
        code, blocked = invoke(up)
        self.assertEqual((code, blocked['status']), (4, 'BLOCKED'))
        self.assertIn(f'CODEX_HOME={slot} codex login', blocked['login'])
        source.write_bytes(output.read_bytes())
        source.chmod(0o600)
        output.unlink()
        code, blocked = invoke(up)
        self.assertEqual((code, blocked['status'], blocked['login']), (4, 'BLOCKED', []))
        self.assertNotIn('codex login', json.dumps(blocked))
        self.assertEqual({p.name for p in (root / 'runtime').iterdir()}, {'tmux', 'hc'})
        self.assertEqual({p.name for p in self.fixture.base.iterdir()}, {root.name})
        self.assertEqual(invoke(['down', '--instance', root.name])[0], 0)
        self.assertFalse(root.exists())

        executable.unlink()
        base = home / 'npm/node_modules/@openai/codex'
        script = base / 'bin/codex.js'
        script.parent.mkdir(parents=True)
        script.write_text('not a native binary')
        executable.symlink_to(script)
        native = base / 'node_modules/@openai/codex-linux-x64/vendor/x86_64-unknown-linux-musl/codex/codex'
        native.parent.mkdir(parents=True)
        native.write_bytes(b'\x7fELFfixture')
        native.chmod(0o700)
        with patch('scripts.dev_instance.config.platform.machine', return_value='x86_64'), \
                patch('scripts.dev_instance.config.sys.platform', 'linux'):
            self.assertEqual(discover_codex_cli(home), str(native))
