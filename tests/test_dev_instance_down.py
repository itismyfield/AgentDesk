"""Public removal requires scoped shutdown and refuses linked trees."""
import contextlib
import io
import json
import os
from pathlib import Path
import select
import shutil
import socket
import subprocess
import sys
import time
import tempfile
import urllib.error
from types import SimpleNamespace
import unittest
from unittest.mock import patch

from tests import test_dev_instance as fixture, test_dev_instance_lifecycle as supervisor
from scripts.dev_instance import __main__ as cli, identity, discord_rest, keeper, lease, lifecycle
from scripts.dev_instance.files import write_private_json


SERVE = r"""
import json, os, socket, subprocess, sys
with socket.socket(socket.AF_UNIX) as listener:
    listener.bind(sys.argv[1])
    for alias in sys.argv[3:]:
        os.link(sys.argv[1], alias)
    os.chmod(sys.argv[1], int(sys.argv[2], 8))
    listener.listen(8)
    listener.settimeout(60)
    pane = subprocess.Popen([sys.executable, '-c', os.environ['PANE']]) if 'PANE' in os.environ else None
    try:
        while True:
            with listener.accept()[0] as client:
                line = client.makefile('rb').readline()
                if line and json.loads(line)['method'] == 'server.stop':
                    client.sendall(b'{"jsonrpc":"2.0","id":1,"result":{"stopped":true}}\n')
                    break
    finally:
        if pane:
            pane.terminate()
            pane.wait()
"""


def claude_output(root, parent='tmp', agent='a1f'):
    task = root/parent/f'claude-{os.getuid()}/-work/5e55/tasks/{agent}.output'
    transcript = root/f'home/.adk/profiles/claude/test-claude/projects/-work/5e55/subagents/agent-{agent}.jsonl'
    for path in (task, transcript): path.parent.mkdir(parents=True, exist_ok=True)
    transcript.write_text('{}')
    task.symlink_to(transcript)
    return task, transcript


class InstanceDownTests(unittest.TestCase):
    def setUp(self):
        self.fixture = fixture.InstanceDeclarationTests()
        self.fixture.setUp()
        self.addCleanup(self.fixture.doCleanups)
        self.manifest = self.fixture.prepare()
        self.root = self.fixture.base / self.fixture.instance_id

    def down(self):
        with patch.object(Path, 'home', return_value=self.fixture.home), patch.dict(os.environ, {}, clear=True):
            output = io.StringIO()
            with contextlib.redirect_stdout(output):
                code = cli.main(['down', '--instance', self.root.name])
            return code, json.loads(output.getvalue())

    def test_public_down_deletes_credentials_and_root(self):
        credential = self.root/'credential/claude_bot_token'
        credential.write_text('synthetic-private-token')
        credential.chmod(0o600)
        code, result = self.down()
        self.assertEqual(code, 0, result)
        self.assertEqual(result['status'], 'REMOVED')
        self.assertFalse(credential.exists())
        self.assertFalse(self.root.exists())

    def test_runtime_receipt_survives_concurrent_atomic_replace(self):
        from scripts.dev_instance.files import publish_runtime
        path = 'runtime/instance-run.json'
        identity = publish_runtime(self.root, path, {'pid': 1})
        pending = self.root/'data/turn.json.tmp'
        pending.touch()
        listing = os.listdir

        def commit(directory):
            names = listing(directory)
            if pending.name in names:
                pending.replace(pending.with_suffix(''))
            return names

        with patch.object(os, 'listdir', commit):
            publish_runtime(self.root, path, {'pid': 2}, identity)
        self.assertEqual(json.loads((self.root/path).read_text()), {'pid': 2})

    def test_down_removes_interrupted_publication_only_when_both_links_are_local(self):
        store = self.root/'o_store'
        store.mkdir()
        pending = store/'thread_children.floor.tmp'
        pending.write_text('1\n')
        os.link(pending, store/'thread_children.floor')
        outside = self.fixture.home/'outside'
        os.link(pending, outside)
        self.assertEqual(self.down()[0], 2)
        self.assertEqual(outside.read_text(), '1\n')
        outside.unlink()
        self.assertEqual(self.down()[0], 0)
        self.assertFalse(self.root.exists())

    def _tmux_socket(self, name='socket'):
        import socket
        listener = socket.socket(socket.AF_UNIX)
        parent = self.root/'runtime/tmux'
        # bind relative to the private directory, including on macOS's short socket limit.
        descriptor = os.open('.', os.O_RDONLY)
        try:
            os.chdir(parent)
            listener.bind(name)
        finally:
            os.fchdir(descriptor)
            os.close(descriptor)
        return listener

    def test_live_publication_witness_preserves_strictness_and_original_socket_identity(self):
        from scripts.dev_instance.files import publish_runtime, read_regular_text
        listener = self._tmux_socket()
        listener.close()
        leaf = self.root/'runtime/instance-run.json'
        for context in (None, [], {}):
            with self.assertRaises(ValueError):
                publish_runtime(self.root, 'runtime/instance-run.json', {'generation': 1}, live_sockets=context)
            self.assertFalse(leaf.exists())
        metadata = (self.root/'runtime/tmux/socket').lstat()
        exact = {str(self.root/'runtime/tmux/socket'): (metadata.st_dev, metadata.st_ino)}
        identity = publish_runtime(self.root, 'runtime/instance-run.json', {'generation': 1}, live_sockets=exact)
        original = read_regular_text(leaf)
        wrong = {str(self.root/'runtime/tmux/socket'): (metadata.st_dev, metadata.st_ino+1)}
        with self.assertRaises(ValueError):
            publish_runtime(self.root, 'runtime/instance-run.json', {'generation': 2}, identity, wrong)
        unknown = self._tmux_socket('unknown')
        unknown.close()
        with self.assertRaises(ValueError):
            publish_runtime(self.root, 'runtime/instance-run.json', {'generation': 2}, identity, exact)
        self.assertEqual(read_regular_text(leaf), original)

    def test_down_rejects_unknown_socket_and_fifo_without_partial_deletion(self):
        for kind in ('socket', 'fifo'):
            leaf = self.root/'runtime/tmux/unknown'
            if kind == 'socket':
                listener = self._tmux_socket('unknown')
                listener.close()
            else:
                os.mkfifo(leaf)
            with self.subTest(kind=kind):
                self.assertEqual(self.down()[0], 2)
                self.assertTrue((self.root/'manifest.json').exists())
                self.assertTrue(leaf.exists())
            leaf.unlink()

    def test_down_does_not_admit_a_symlink_as_the_tmux_socket(self):
        outside = self.fixture.home/'outside'
        outside.write_text('retained')
        (self.root/'runtime/tmux/socket').symlink_to(outside)
        self.assertEqual(self.down()[0], 2)
        self.assertEqual(outside.read_text(), 'retained')
        self.assertTrue((self.root/'manifest.json').exists())

    def test_down_unlinks_codex_arg0_links_and_preserves_external_cli(self):
        import uuid
        from scripts.dev_instance.config import codex_slot_dir, host_codex_login

        home = self.fixture.home
        slot = codex_slot_dir(home, 1)
        slot.mkdir(mode=0o700, parents=True)
        (slot / "auth.json").write_text("synthetic login")
        (slot / "auth.json").chmod(0o600)
        binary = home / "codex"
        binary.write_bytes(bytes.fromhex("cffaedfe"))
        binary.chmod(0o755)
        before = binary.stat()
        self.fixture.instance_id = str(uuid.uuid4())
        self.root = self.fixture.base / self.fixture.instance_id
        with patch("scripts.dev_instance.config.discover_codex_cli", return_value=str(binary)):
            login = host_codex_login(home, 1, self.root)
        self.fixture.prepare(codex_login=login)
        for platform, names in (("macos", ("applypatch", "apply_patch")),
                                ("linux", ("applypatch", "apply_patch", "codex-linux-sandbox"))):
            directory = Path(login["codex_home"]) / f"tmp/arg0-{platform}/codex-arg0A9"
            directory.mkdir(parents=True)
            for name in names:
                (directory / name).symlink_to(binary)
        code, result = self.down()
        self.assertEqual((code, result["status"]), (0, "REMOVED"), result)
        self.assertFalse(self.root.exists())
        self.assertTrue(os.path.samestat(before, binary.stat()))
        self.assertEqual(binary.read_bytes(), bytes.fromhex("cffaedfe"))

    def test_down_removes_claude_subagent_output_links(self):
        claude_output(self.root)
        claude_output(self.root, 'tmp/agentdesk-42', 'a2f')[1].unlink()
        self.assertEqual(self.down()[1]['status'], 'REMOVED')

    def test_rejection_reason_names_the_refused_symlink(self):
        log = self.root/'home/nested/cli.log'
        log.parent.mkdir(parents=True)
        log.symlink_to(self.fixture.home/'outside.log')
        code, result = self.down()
        self.assertEqual((code, result['status']), (2, 'REJECTED'))
        self.assertEqual(result['reason'], 'instance tree contains a symlink')

    def test_links_and_external_targets_are_refused_without_deletion(self):
        external = self.fixture.home/'outside'
        external.write_text('retain')
        for kind in ('symlink', 'hardlink'):
            leaf = self.root/'outputs/foreign'
            if kind == 'symlink': leaf.symlink_to(external)
            else: os.link(external, leaf)
            before = sorted(str(path.relative_to(self.root)) for path in self.root.rglob("*"))
            self.assertEqual(self.down()[0], 2)
            self.assertEqual(sorted(str(path.relative_to(self.root)) for path in self.root.rglob("*")), before)
            self.assertTrue(self.root.exists())
            self.assertTrue((self.root/'receipt.json').exists())
            self.assertEqual(external.read_text(), 'retain')
            leaf.unlink()
        for target in (external, self.fixture.home/'.adk/release/runtime'):
            target.parent.mkdir(parents=True, exist_ok=True)
            if not target.exists(): target.mkdir()
            from scripts.dev_instance.down import remove
            with patch.object(Path, 'home', return_value=self.fixture.home):
                with self.assertRaises(ValueError): remove(target.parent, target.name, {})
            self.assertTrue(target.exists())
        from scripts.dev_instance.down import remove
        with patch.object(Path, 'home', return_value=self.fixture.home):
            with self.assertRaises(ValueError): remove(self.fixture.home/'other', self.root.name, {})
        saved = self.root.with_name(self.root.name+'-saved')
        self.root.rename(saved)
        self.root.symlink_to(saved, target_is_directory=True)
        self.assertEqual(self.down()[0], 2)
        self.assertTrue((saved/'receipt.json').exists())
        self.root.unlink()
        saved.rename(self.root)

    def _canonical_alias_is_removed_without_traversal(self, absolute):
        from scripts.dev_instance.files import validate_tree
        marker = self.root/'credential/claude_bot_token'
        marker.write_text('synthetic');marker.chmod(0o600)
        alias = self.root/'config/credential'
        alias.symlink_to(str(self.root/'credential') if absolute else '../credential', target_is_directory=True)
        validate_tree(self.root)
        original = os.unlink
        removed = []
        def capture(name, *args, **kwargs):
            removed.append(name)
            return original(name, *args, **kwargs)
        with patch('scripts.dev_instance.down.os.unlink', side_effect=capture):
            code, result = self.down()
        self.assertEqual(code, 0, result)
        self.assertEqual(result['status'], 'REMOVED')
        self.assertEqual(removed.count('claude_bot_token'), 1)
        self.assertEqual(removed.count('credential'), 1)
        self.assertFalse(self.root.exists())

    def test_exact_internal_credential_alias_is_valid_and_removed_without_traversal(self):
        self._canonical_alias_is_removed_without_traversal(False)

    def test_absolute_canonical_credential_alias_is_removed_without_traversal(self):
        self._canonical_alias_is_removed_without_traversal(True)

    def test_dangling_exact_internal_alias_is_unlinked_without_following_target(self):
        from scripts.dev_instance.files import validate_tree
        alias = self.root/'config/credential'
        missing = self.root/'credential'
        missing.rmdir()
        alias.symlink_to('../credential', target_is_directory=True)
        validate_tree(self.root)
        original = os.unlink
        removed = []
        def capture(name, *args, **kwargs):
            removed.append(name)
            return original(name, *args, **kwargs)
        with patch('scripts.dev_instance.down.os.unlink', side_effect=capture):
            code, result = self.down()
        self.assertEqual(code, 0, result)
        self.assertEqual(removed.count('credential'), 1)
        self.assertFalse(missing.exists())
        self.assertFalse(self.root.exists())

    def test_noncanonical_internal_alias_targets_are_rejected_without_deletion(self):
        from scripts.dev_instance.files import validate_tree
        alias = self.root/'config/credential'
        for target in ['../outputs', '..', '../outputs/missing', str(self.root/'outputs')]:
            alias.symlink_to(target, target_is_directory=True)
            before = sorted(str(p.relative_to(self.root)) for p in self.root.rglob('*'))
            with self.subTest(target=target):
                with self.assertRaises(ValueError):validate_tree(self.root)
                self.assertEqual(self.down()[0], 2)
                self.assertEqual(before, sorted(str(p.relative_to(self.root)) for p in self.root.rglob('*')))
                self.assertTrue((self.root/'manifest.json').exists())
            alias.unlink()

    def test_dangling_external_alias_is_rejected_without_deletion(self):
        from scripts.dev_instance.files import validate_tree
        alias = self.root/'config/credential'
        target = self.fixture.home/'outside-missing'
        alias.symlink_to(target, target_is_directory=True)
        before = sorted(str(p.relative_to(self.root)) for p in self.root.rglob('*'))
        with self.assertRaises(ValueError):validate_tree(self.root)
        self.assertEqual(self.down()[0], 2)
        self.assertEqual(before, sorted(str(p.relative_to(self.root)) for p in self.root.rglob('*')))
        self.assertTrue(alias.is_symlink())
        self.assertFalse(target.exists())

    def test_dangling_wrong_alias_name_is_rejected_without_deletion(self):
        from scripts.dev_instance.files import validate_tree
        alias = self.root/'config/credentials'
        alias.symlink_to('../outputs/missing', target_is_directory=True)
        before = sorted(str(p.relative_to(self.root)) for p in self.root.rglob('*'))
        with self.assertRaises(ValueError):validate_tree(self.root)
        self.assertEqual(self.down()[0], 2)
        self.assertEqual(before, sorted(str(p.relative_to(self.root)) for p in self.root.rglob('*')))
        self.assertTrue(alias.is_symlink())

    def _canonical_alias_down_in_order(self, first):
        from scripts.dev_instance import down
        alias = self.root/'config/credential'
        alias.symlink_to('../credential', target_is_directory=True)
        original_listdir = os.listdir
        root_identity = self.root.stat().st_ino
        def ordered(descriptor):
            names = original_listdir(descriptor)
            if isinstance(descriptor, int) and os.fstat(descriptor).st_ino == root_identity:
                return sorted(names, key=lambda name: (name != first, name))
            return names
        with patch.object(down.os, 'listdir', side_effect=ordered):
            code, result = self.down()
        self.assertEqual(code, 0, result)
        self.assertEqual(result['status'], 'REMOVED')
        self.assertFalse(self.root.exists())

    def test_alias_removal_survives_target_directory_deleted_first(self):
        self._canonical_alias_down_in_order('credential')

    def test_alias_removal_survives_config_directory_deleted_first(self):
        self._canonical_alias_down_in_order('config')

    def test_down_recovers_missing_required_directories_with_intact_declarations(self):
        from scripts.dev_instance.files import validate_tree
        from scripts.dev_instance.manifest import validate
        alias = self.root/'config/credential'
        alias.symlink_to('../credential', target_is_directory=True)
        (self.root/'credential').rmdir()
        validate_tree(self.root)
        with self.assertRaisesRegex(ValueError, 'declared instance directory is missing'):
            validate(self.fixture.base, self.root.name, {})
        code, result = self.down()
        self.assertEqual(code, 0, result)
        self.assertFalse(self.root.exists())

    def test_partial_root_without_manifest_is_preserved(self):
        (self.root/'credential').rmdir()
        (self.root/'manifest.json').unlink()
        self.assertEqual(self.down()[0], 2)
        self.assertTrue((self.root/'receipt.json').exists())

    def test_cleanup_refuses_existing_wrong_layout_type(self):
        (self.root/'home').rename(self.root/'outputs/saved-home')
        (self.root/'home').write_text('invalid directory replacement')
        self.assertEqual(self.down()[0], 2)
        self.assertTrue((self.root/'manifest.json').exists())
        self.assertEqual((self.root/'home').read_text(), 'invalid directory replacement')

    def test_erase_refuses_alias_replacement_or_new_hardlink_after_scan(self):
        from scripts.dev_instance import down
        alias = self.root/'config/credential'
        alias.symlink_to('../credential', target_is_directory=True)
        original_listdir = os.listdir
        root_inode = self.root.stat().st_ino
        def alias_first(descriptor):
            names = original_listdir(descriptor)
            first = 'config' if os.fstat(descriptor).st_ino == root_inode else 'credential'
            return sorted(names, key=lambda name: (name != first, name))
        for kind in ['replacement', 'hardlink']:
            descriptor = down._open_dir(self.root)
            try:
                entries = down._scan(descriptor, root=self.root)
                link = self.fixture.home/'changed-alias'
                if kind == 'replacement':
                    link.symlink_to('../credential', target_is_directory=True)
                    os.replace(link, alias)
                else:os.link(alias, link, follow_symlinks=False)
                with self.subTest(kind=kind), patch.object(down.os, 'listdir', side_effect=alias_first):
                    with self.assertRaises(ValueError):down._erase(descriptor, entries, root=self.root)
                self.assertTrue(alias.is_symlink())
                self.assertTrue((self.root/'manifest.json').exists())
                if link.is_symlink():link.unlink()
            finally:os.close(descriptor)

    def test_alias_target_parent_cancellation_is_rejected_before_deletion(self):
        from scripts.dev_instance.files import validate_tree
        alias = self.root/'config/credential'
        alias.symlink_to('credential/../../credential', target_is_directory=True)
        with self.assertRaises(ValueError):validate_tree(self.root)
        self.assertEqual(self.down()[0], 2)
        self.assertTrue((self.root/'manifest.json').exists())
        self.assertTrue(alias.is_symlink())

    def test_alias_boundary_rejects_outside_wrong_name_and_hardlink_without_deletion(self):
        from scripts.dev_instance.files import validate_tree
        outside = self.fixture.home/'outside-dir'
        outside.mkdir()
        marker = outside/'marker'
        marker.write_text('unchanged')
        cases = [('config/credential',outside,'symlink'),
                 ('config/credentials',self.root/'credential','symlink'),
                 ('outputs/credential',self.root/'credential','symlink'),
                 ('config/credential',marker,'hardlink')]
        for name,target,kind in cases:
            alias=self.root/name
            if kind=='symlink':alias.symlink_to(target,target_is_directory=True)
            else:os.link(target,alias)
            before=sorted(str(p.relative_to(self.root)) for p in self.root.rglob('*'))
            with self.subTest(name=name,kind=kind):
                with self.assertRaises(ValueError):validate_tree(self.root)
                self.assertEqual(self.down()[0],2)
                self.assertEqual(before,sorted(str(p.relative_to(self.root)) for p in self.root.rglob('*')))
                self.assertEqual(marker.read_text(),'unchanged')
            alias.unlink()

    def test_hardlinked_credential_alias_is_rejected(self):
        from scripts.dev_instance.files import validate_tree
        alias=self.root/'config/credential'
        alias.symlink_to('../credential',target_is_directory=True)
        linked=self.fixture.home/'linked-alias'
        os.link(alias,linked,follow_symlinks=False)
        self.assertEqual(alias.lstat().st_nlink,2)
        with self.assertRaises(ValueError):validate_tree(self.root)
        self.assertEqual(self.down()[0],2)
        self.assertTrue(alias.is_symlink())
        self.assertTrue((self.root/'receipt.json').exists())
        linked.unlink()
        alias.unlink()

    def test_down_accepts_retired_config_key_only_with_intact_ownership(self):
        path = self.root / 'config/agentdesk.yaml'
        config = json.loads(path.read_text())
        config['routines']['headless_fresh_agents'] = False
        path.write_text(json.dumps(config))
        result = self.fixture.cli('up', '--instance', self.root.name, '--head', self.manifest['head'],
                                  '--binary-sha256', '0' * 64, '--wall-timeout', '1', '--stop-grace', '1')
        self.assertEqual((result.returncode, json.loads(result.stdout)['reason']),
                         (2, 'explicit config differs from its declaration'))
        for name in ('manifest.json', 'receipt.json'):
            with self.subTest(declaration=name):
                proof = self.root / name
                original = proof.read_text()
                proof.write_text(json.dumps({**json.loads(original), 'execution_node_id': 'not-this-instance'}))
                code, result = self.down()
                self.assertEqual((code, result['reason']), (2, 'manifest or receipt differs from its declaration'))
                self.assertTrue(path.exists())
                proof.write_text(original)
        code, result = self.down()
        self.assertEqual((code, result['status']), (0, 'REMOVED'), result)
        self.assertFalse(self.root.exists())

    def test_down_removes_unchanged_declaration_after_worktree_head_advances(self):
        config_path = self.root / 'config/agentdesk.yaml'
        config = json.loads(config_path.read_text())
        endpoint_key = self.manifest['hosts']['hc']['endpoint_key']
        config['session_hosts']['herdr_core']['endpoints'][endpoint_key]['execution_node'] = 'foreign'
        config_path.write_text(json.dumps(config))
        self.fixture.git('commit','--allow-empty','-qm','later clean head')
        from scripts.dev_instance.manifest import validate
        with self.assertRaisesRegex(ValueError, 'worktree head changed'):
            validate(self.fixture.base, self.root.name, {})
        with self.assertRaisesRegex(ValueError, 'explicit config differs'):
            validate(self.fixture.base, self.root.name, {}, check_head=False)
        self.assertEqual(self.down()[0],0)
        self.assertFalse(self.root.exists())

    def test_down_reclaims_crashed_keeper_with_live_resources_and_sockets(self):
        from scripts.dev_instance.manifest import child_environment, resource_plan
        process, parent = self._fixture_keeper(r'''
import os, socket, sys, uuid
from pathlib import Path
from scripts.dev_instance import keeper, resources
from scripts.dev_instance.manifest import read_json
from tests.test_dev_instance_down import SERVE
class Owner(resources.ResourceOwner):
    def start(self):
        self._startup, self._started = self.deadline, True
        pg, hosts = self.manifest['postgres'], self.manifest['hosts']
        name = '.s.PGSQL.' + str(pg['port'])
        hc = self.root / 'hc'
        for kind, cwd, path, mode, aliases in (
                ('postgres', Path(pg['data_dir']), Path(pg['socket_dir'])/name, '777', [self.root/name]),
                ('tmux', self.root, Path(hosts['tmux']['socket']), '750', []),
                ('hc', hc.parent, hc, '755', [])):
            if kind == 'tmux' and self.tmux_bin is None:
                continue
            child = self._spawn(kind, [sys.executable, '-c', SERVE, os.path.relpath(path, cwd), mode,
                                       *map(str, aliases)], cwd=str(cwd))
            if kind == 'hc':
                self.hc['start_identity'] = resources.host.process_start(child.pid)
            for each in (path, *aliases):
                self._listener(each, child)
        return self
resources.ResourceOwner = Owner
with socket.socket(fileno=int(sys.argv[1])) as lifeline:
    root = Path(sys.argv[2])
    keeper.serve(lifeline, read_json(root/'manifest.json'), read_json(Path(sys.argv[3])), str(uuid.uuid4()))
''')
        ready = keeper.receive(parent)
        self.assertEqual(ready['state'], 'RUNNING', ready)
        pids = [child['pid'] for child in ready['resources']]
        expected = ['postgres', 'hc']
        if resource_plan(child_environment(self.manifest, {}))[1] is not None:
            expected.append('tmux')
        self.assertCountEqual((child['kind'] for child in ready['resources']), expected)
        def reap():
            for pid in pids:
                with contextlib.suppress(ProcessLookupError): os.kill(pid, 9)
        self.addCleanup(reap)
        process.kill()
        process.wait(timeout=5)
        code, result = self.down()
        self.assertEqual((code, result['status']), (0, 'REMOVED'), result)
        for pid in pids:
            with self.assertRaises(ProcessLookupError): os.kill(pid, 0)
        self.assertFalse(self.root.exists())
        self.assertFalse((self.root.parent / lease.seat_file(keeper.MARKER_NAME, fixture.profile()["channels"])).exists())

    def test_stale_full_owner_is_removed_only_after_all_pids_and_lease_are_gone(self):
        import uuid
        dead = subprocess.Popen([sys.executable,'-c','pass'])
        dead.wait(timeout=5)
        write_private_json(self.root,'runtime/resources-owner.json',
            {'root':str(self.root),'nonce':str(uuid.uuid4()),'state':'RUNNING',
             'keeper_pid':dead.pid,'known_resources_closed':False,'gateway_exit_confirmed':False,
             'sockets':{},'resources':[{'kind':kind,'pid':dead.pid,'exitcode':None,'state':'LIVE'}
                                      for kind in ['postgres','hc','tmux']]})
        self.assertEqual(self.down()[0],0)
        self.assertFalse(self.root.exists())

    def test_retired_owner_cannot_be_deleted_while_kernel_lease_is_held(self):
        import uuid
        from scripts.dev_instance.lease import acquire
        dead=subprocess.Popen([sys.executable,'-c','pass']);dead.wait(timeout=5)
        write_private_json(self.root,'runtime/resources-owner.json',
            {'root':str(self.root),'nonce':str(uuid.uuid4()),'state':'RUNNING',
             'keeper_pid':dead.pid,'known_resources_closed':False,'gateway_exit_confirmed':False,
             'sockets':{},'resources':[{'kind':kind,'pid':dead.pid,'exitcode':None,'state':'LIVE'}
                                      for kind in ['postgres','hc','tmux']]})
        with acquire(self.root, self.root.name, fixture.profile()["channels"]),patch('scripts.dev_instance.lifecycle.MAX_STOP_GRACE_SECONDS',.05):
            self.assertEqual(self.down()[0],6)
        self.assertTrue((self.root/'receipt.json').exists())

    def test_stale_owner_with_live_resource_is_hold_and_never_signals_it(self):
        import uuid
        dead = subprocess.Popen([sys.executable,'-c','pass']);dead.wait(timeout=5)
        write_private_json(self.root,'runtime/resources-owner.json',
            {'root':str(self.root),'nonce':str(uuid.uuid4()),'state':'RUNNING',
             'keeper_pid':dead.pid,'known_resources_closed':False,'gateway_exit_confirmed':False,
             'sockets':{},'resources':[{'kind':kind,'pid':os.getpid(),'exitcode':None,'state':'LIVE'}
                                      for kind in ['postgres','hc','tmux']]})
        self.assertEqual(self.down()[0],6)
        self.assertTrue((self.root/'receipt.json').exists())

    def test_external_instance_pool_is_refused_before_any_deletion(self):
        from scripts.dev_instance.down import remove
        from scripts.dev_instance.manifest import prepare
        other = self.fixture.home/'other'
        manifest = prepare(other, self.root.name, self.fixture.worktree, fixture.profile(), {})
        with patch.object(Path, 'home', return_value=self.fixture.home):
            with self.assertRaises(ValueError): remove(other, self.root.name, {})
        self.assertTrue((Path(manifest['root'])/'receipt.json').exists())

    def test_uncertain_cleanup_preserves_root_and_credential(self):
        credential = self.root/'credential/claude_bot_token'
        credential.write_text('synthetic-private-token')
        credential.chmod(0o600)
        dead = subprocess.Popen([sys.executable, '-c', 'pass'])
        dead.wait(timeout=5)
        write_private_json(self.root, 'runtime/resources-owner.json',
                           {'root':str(self.root), 'nonce':'fixture', 'keeper_pid':dead.pid, 'sockets':{},
                            'known_resources_closed':False, 'gateway_exit_confirmed':True, 'resources':[]})
        with patch('scripts.dev_instance.keeper.request', return_value={'state':'HOLD','known_resources_closed':False}):
            self.assertEqual(self.down()[0], 6)
        self.assertTrue(credential.exists())
        self.assertTrue((self.root/'receipt.json').exists())

    def test_keeper_disconnect_is_hold_without_deletion(self):
        import socket
        import threading
        from scripts.dev_instance import keeper
        from scripts.dev_instance.files import publish_runtime
        with socket.socket(socket.AF_UNIX) as listener:
            listener.bind(str(self.root/keeper.SOCKET_FILE))
            listener.listen(1)
            listener.settimeout(5)
            metadata = (self.root/keeper.SOCKET_FILE).lstat()
            sockets = {str(self.root/keeper.SOCKET_FILE):(metadata.st_dev,metadata.st_ino)}
            publish_runtime(self.root, keeper.OWNER_FILE,
                {'root':str(self.root),'nonce':'fixture','sockets':sockets},live_sockets=sockets)
            def disconnect():
                with listener.accept()[0] as channel:
                    channel.settimeout(5)
                    keeper.receive(channel)
            worker = threading.Thread(target=disconnect)
            worker.start()
            result = self.fixture.cli('down','--instance',self.root.name)
            worker.join(timeout=5)
            self.assertFalse(worker.is_alive())
        self.assertEqual(result.returncode,6,result.stdout+result.stderr)
        self.assertEqual(json.loads(result.stdout)['status'],'HOLD')
        self.assertTrue((self.root/'receipt.json').exists())

    def test_missing_gateway_ack_is_hold_even_with_closed_resources(self):
        dead = subprocess.Popen([sys.executable, '-c', 'pass'])
        dead.wait(timeout=5)
        write_private_json(self.root, 'runtime/resources-owner.json',
            {'root':str(self.root),'nonce':'fixture','keeper_pid':dead.pid,'sockets':{},
             'known_resources_closed':True,'gateway_exit_confirmed':False,'resources':[]})
        self.assertEqual(self.down()[0],6)
        self.assertTrue((self.root/'receipt.json').exists())

    def test_unwitnessed_host_owner_is_hold(self):
        from scripts.dev_instance import host
        write_private_json(self.root, host.OWNER_FILE, {'unconfirmed':True})
        self.assertEqual(self.down()[0], 6)
        self.assertTrue((self.root/'receipt.json').exists())

    def test_recorded_orphan_is_reclaimed_before_removal(self):
        dead = subprocess.Popen([sys.executable, '-c', 'pass'])
        dead.wait(timeout=5)
        child = subprocess.Popen([sys.executable, '-c', 'import time; time.sleep(60)'],cwd=self.root)
        def finish():
            if child.poll() is None: child.kill()
            child.wait(timeout=5)
        self.addCleanup(finish)
        write_private_json(self.root, 'runtime/instance-run.json',
            {'instance_id':self.root.name,'pid':child.pid,'supervisor_pid':dead.pid,'nonce':'fixture'})
        original = __import__('scripts.dev_instance.lifecycle',fromlist=['_pid_alive'])._pid_alive
        with patch('scripts.dev_instance.lifecycle.MAX_STOP_GRACE_SECONDS', .1), \
                patch('scripts.dev_instance.lifecycle._pid_alive', side_effect=lambda pid: child.poll() is None if pid==child.pid else original(pid)):
            self.assertEqual(self.down()[0],0)
        self.assertIsNotNone(child.poll())
        self.assertFalse(self.root.exists())

    def test_claimed_closed_but_live_pid_keeps_root(self):
        dead = subprocess.Popen([sys.executable, '-c', 'pass'])
        dead.wait(timeout=5)
        child = subprocess.Popen([sys.executable, '-c', 'import time; time.sleep(60)'],cwd=self.root)
        def finish():
            if child.poll() is None: child.kill()
            child.wait(timeout=5)
        self.addCleanup(finish)
        write_private_json(self.root, 'runtime/resources-owner.json',
            {'root':str(self.root),'nonce':'fixture','keeper_pid':dead.pid,'sockets':{},
             'known_resources_closed':True,'gateway_exit_confirmed':True,'resources':[{'pid':child.pid,'exitcode':0}]})
        with patch('scripts.dev_instance.lifecycle.MAX_STOP_GRACE_SECONDS', .05):
            self.assertEqual(self.down()[0],6)
        self.assertTrue((self.root/'receipt.json').exists())
        self.assertIsNone(child.poll())

    def test_down_stops_postgres_despite_tmux_timeout(self):
        with self._supervised_resources(tmux_timeout=True) as supervisor:
            self.assertEqual(self.down()[0], 6)
            held = json.loads((self.root / keeper.OWNER_FILE).read_text())
            self.assertFalse(held['known_resources_closed'])
            pg = next(child for child in held['resources'] if child['kind'] == 'postgres')
            self.assertEqual(pg['exitcode'], 0)
            self.assertEqual(held['cleanup_pending'], ['tmux'])
            with self.assertRaises(ProcessLookupError):
                os.kill(pg['pid'], 0)
            with self.assertRaises(lifecycle.CleanupPending):
                supervisor.result(timeout=10)
            self.assertTrue(json.loads((self.root / keeper.OWNER_FILE).read_text())['gateway_exit_confirmed'])
            self.assertEqual(self.down()[0], 0)

    def test_second_down_finishes_pending_postgres_and_releases_seat(self):
        marker = self.root.parent / lease.seat_file(keeper.MARKER_NAME, self.manifest['profile']['channels'])
        with self._supervised_resources(slow_pg=True) as supervisor:
            self.assertEqual(self.down()[0], 6)
            held = json.loads((self.root / keeper.OWNER_FILE).read_text())
            self.assertTrue(held['gateway_exit_confirmed'])
            self.assertTrue(marker.exists())
            self.assertTrue(any(child['kind'] == 'postgres' and child['state'] == 'LIVE' for child in held['resources']))
            code, result = self.down()
            self.assertEqual((code, result['status']), (0, 'REMOVED'))
            self.assertEqual(supervisor.result(timeout=10)['status'], 'STOPPED')
        self.assertFalse(marker.exists())

    def test_down_reaps_term_resistant_tmux_without_retry(self):
        with self._supervised_resources() as supervisor:
            code, result = self.down()
            self.assertEqual((code, result['status']), (0, 'REMOVED'))
            tmux = next(child for child in result['resources'] if child['kind'] == 'tmux')
            self.assertEqual(tmux['exitcode'], -9)
            self.assertEqual(supervisor.result(timeout=10)['status'], 'STOPPED')

    @unittest.skipUnless(shutil.which('tmux', path='/usr/bin:/bin'), 'instance tmux server requires tmux')
    def test_down_removes_instance_with_live_claude_socket_under_the_keeper_tmux_server(self):
        program = r'''
import socket, sys
from pathlib import Path
from scripts.dev_instance import keeper, resources
from scripts.dev_instance.manifest import read_json
class Owner(resources.ResourceOwner):
    def start(self):
        self._startup, self._started = self.deadline, True
        self._start_tmux()
        return self
resources.ResourceOwner = Owner
with socket.socket(fileno=int(sys.argv[1])) as lifeline:
    root=Path(sys.argv[2]); keeper.serve(lifeline,read_json(root/'manifest.json'),read_json(Path(sys.argv[3])),'fixture')
'''
        process, parent = self._fixture_keeper(program)
        ready = keeper.receive(parent)
        self.assertEqual(ready['state'], 'RUNNING', ready)
        server = ready['resources'][0]['pid']
        claude = self._pane(unlink=True)
        self._stale_pane_socket()
        self._acknowledge_and_down(process, parent)
        for pid in (server, claude):
            with self.assertRaises(ProcessLookupError): os.kill(pid, 0)

    def test_hc_pane_socket_survives_validation_and_is_removed_at_shutdown(self):
        process, parent = self._fixture_keeper(r'''
import select, socket, subprocess, sys
from pathlib import Path
from scripts.dev_instance import keeper, resources
from scripts.dev_instance.manifest import read_json
PANE = """
import os, signal, socket
os.makedirs('tmp/cc-socks', mode=0o700, exist_ok=True)
os.chdir('tmp/cc-socks')
with socket.socket(socket.AF_UNIX) as pane:
    pane.bind(f'{os.getpid()}.sock')
    print(os.getpid(), flush=True)
    signal.pause()
"""
from tests.test_dev_instance_down import SERVE
class Owner(resources.ResourceOwner):
    def _launch(self, argv, **options):
        return super()._launch([sys.executable, '-c', SERVE, options['env']['HC_SOCKET'], '755'],
                               env={**self.environment, 'PANE': PANE}, cwd=str(self.root), stdout=subprocess.PIPE)

    def start(self):
        self._startup = self.deadline
        self._start_hc()
        with self._hc.child.stdout as ready:
            if not select.select([ready], [], [], self._remaining())[0] or not ready.readline():
                raise TimeoutError()
        return self
resources.ResourceOwner = Owner
with socket.socket(fileno=int(sys.argv[1])) as lifeline:
    root = Path(sys.argv[2])
    keeper.serve(lifeline, read_json(root/'manifest.json'), read_json(Path(sys.argv[3])), 'fixture')
''')
        ready = keeper.receive(parent)
        self.assertEqual(ready['state'], 'RUNNING', ready)
        pane, = (self.root/'tmp/cc-socks').glob('*.sock')
        self.assertTrue(pane.is_socket())
        self._acknowledge_and_down(process, parent)
        with self.assertRaises(ProcessLookupError):
            os.kill(int(pane.stem), 0)

    def _fixture_spec(self):
        from scripts.dev_instance.manifest import child_environment, resource_plan
        max_aux, _ = resource_plan(child_environment(self.manifest, {}))
        binary = self.fixture.home/'fixture-bin'
        binary.write_text('#!/bin/sh\nexit 0\n')
        binary.chmod(0o700)
        return dict(postgres_bin=str(binary),initdb_bin=str(binary),psql_bin=str(binary),hc_bin=str(binary),startup_timeout=5,stop_grace=2,max_aux=max_aux,pg_pool=4,pg_reserve=1)

    def _stale_pane_socket(self):
        import socket
        dead = subprocess.Popen([sys.executable, '-c', 'pass'])
        dead.wait(timeout=5)
        directory = self.root/'tmp/cc-socks'
        directory.mkdir(mode=0o700, exist_ok=True)
        descriptor = os.open('.', os.O_RDONLY)
        try:
            os.chdir(directory)
            with socket.socket(socket.AF_UNIX) as stale:
                stale.bind(f'{dead.pid}.sock')
        finally:
            os.fchdir(descriptor)
            os.close(descriptor)
        return directory/f'{dead.pid}.sock'

    def _pane(self, unlink):
        leave = "os.unlink(name);sys.exit(0)" if unlink else "os._exit(0)"
        pane = ("import os,signal,socket,sys,time\n"
                "os.makedirs('tmp/cc-socks',mode=0o700,exist_ok=True);os.chdir('tmp/cc-socks')\n"
                "name=str(os.getpid())+'.sock';s=socket.socket(socket.AF_UNIX);s.bind(name);s.listen(1)\n"
                f"def leave(*_):\n {leave}\n"
                "signal.signal(signal.SIGHUP,leave);signal.signal(signal.SIGTERM,leave)\n"
                "r=socket.socket(socket.AF_UNIX);r.connect(sys.argv[1]);r.sendall(str(os.getpid()).encode());r.close()\n"
                "time.sleep(60)\n")
        scratch = tempfile.mkdtemp(prefix='pane-', dir='/tmp')
        self.addCleanup(os.rmdir, scratch)
        ready = socket.socket(socket.AF_UNIX)
        ready.bind(os.path.join(scratch, 'ready'))
        self.addCleanup(os.unlink, os.path.join(scratch, 'ready'))
        self.addCleanup(ready.close)
        ready.listen(1)
        session = self.manifest['hosts']['tmux']['prefix']+'-claude'
        tmux = ['tmux', '-S', self.manifest['hosts']['tmux']['socket']]
        environment = {'PATH': '/usr/bin:/bin', 'TMUX_TMPDIR': self.manifest['hosts']['tmux']['tmpdir']}
        subprocess.run([*tmux, 'new-session', '-d', '-s', session, '-c', str(self.root), '--',
                        sys.executable, '-c', pane, os.path.join(scratch, 'ready')], env=environment, check=True)
        while not select.select([ready], [], [], 1)[0]:
            alive = subprocess.run([*tmux, 'has-session', '-t', '='+session], env=environment,
                                   stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
            self.assertEqual(alive.returncode, 0, 'pane exited before binding its socket')
        channel, _ = ready.accept()
        with channel:
            pid = b''
            while chunk := channel.recv(32):
                pid += chunk
        return int(pid)

    @unittest.skipUnless(shutil.which('tmux', path='/usr/bin:/bin'), 'instance tmux server requires tmux')
    def test_keeper_close_removes_unclean_and_stale_pane_sockets_without_a_prior_witness(self):
        from scripts.dev_instance import resources
        from scripts.dev_instance.files import validate_tree
        owner = resources.ResourceOwner(self.manifest, self._fixture_spec(), time.monotonic() + 20)
        owner._startup, owner._started = owner.deadline, True
        owner._start_tmux()
        self.addCleanup(lambda: owner.close(time.monotonic() + 5))
        stale = self._stale_pane_socket()
        claude = self._pane(unlink=False)
        self.assertTrue(owner.close(time.monotonic() + 10))
        self.assertEqual(list((self.root/'tmp/cc-socks').iterdir()), [])
        self.assertFalse(stale.exists())
        with self.assertRaises(ProcessLookupError): os.kill(claude, 0)
        validate_tree(self.root)

    def _fixture_keeper(self, program):
        spec = self.fixture.home/'resources.json'
        spec.write_text(json.dumps(self._fixture_spec()))
        import socket
        parent, child = socket.socketpair()
        process = subprocess.Popen([sys.executable,'-c',program,str(child.fileno()),str(self.root),str(spec)],
                                   cwd=fixture.REPOSITORY, pass_fds=(child.fileno(),),stderr=subprocess.PIPE)
        child.close()
        def finish():
            parent.close()
            try: process.wait(timeout=5)
            except subprocess.TimeoutExpired:
                process.kill(); process.wait(timeout=5)
            process.stderr.close()
        self.addCleanup(finish)
        parent.settimeout(10)
        return process, parent

    def _acknowledge_and_down(self, process, parent):
        import threading
        def acknowledge():
            frame = keeper.receive(parent)
            keeper.send(parent, {'nonce':'fixture','exit':0,'deadline':frame['deadline']})
            process.wait(timeout=10)
        worker = threading.Thread(target=acknowledge)
        worker.start()
        code, result = self.down()
        worker.join(timeout=10)
        self.assertFalse(worker.is_alive())
        self.assertEqual(code, 0, result)
        self.assertFalse(self.root.exists())
        self.assertNotEqual(process.poll(), None)

    @contextlib.contextmanager
    def _supervised_resources(self, *, slow_pg=False, tmux_timeout=False):
        from concurrent.futures import ThreadPoolExecutor
        from threading import Event
        from scripts.dev_instance.manifest import child_environment
        owner = lease.acquire(self.root, self.root.name, self.manifest['profile']['channels'])
        self.addCleanup(owner.close)
        spec, started = self._fixture_spec(), Event()
        program = rf'''
import select, socket, subprocess, sys
from pathlib import Path
from unittest.mock import Mock
from scripts.dev_instance import keeper, resources
from scripts.dev_instance.manifest import read_json
class Owner(resources.ResourceOwner):
    def start(self):
        self._startup = self.deadline
        server = """
import signal
signals = {{signal.SIGINT}}
signal.pthread_sigmask(signal.SIG_BLOCK, signals)
print('ready', flush=True)
for _ in range({2 if slow_pg else 1}):
    signal.sigwait(signals)
"""
        terminal = "import signal; signal.signal(signal.SIGTERM, signal.SIG_IGN); print('ready', flush=True); signal.pause()"
        for kind, code in [('postgres', server), ('tmux', terminal)]:
            child = self._spawn(kind, [sys.executable, '-c', code], stdout=subprocess.PIPE)
            with child.stdout:
                if not select.select([child.stdout], [], [], self._remaining())[0] or not child.stdout.readline():
                    raise RuntimeError(kind + ' fixture did not start')
            if kind == 'tmux' and {tmux_timeout}:
                child.wait = Mock(side_effect=subprocess.TimeoutExpired('tmux', 0))
        if self.spec["max_aux"] == 3:
            self._spawn('hc', [sys.executable, '-c', 'import signal; signal.pause()'])
resources.ResourceOwner = Owner
with socket.socket(fileno=int(sys.argv[1])) as lifeline:
    root = Path(sys.argv[2])
    keeper.serve(lifeline, read_json(root/'manifest.json'), read_json(Path(sys.argv[3])), {owner.nonce!r})
'''
        def spawn(argv, **kwargs):
            child = subprocess.Popen([sys.executable, '-c', 'import signal; signal.pause()'], **kwargs)
            started.set()
            return child
        def supervise():
            with owner:
                return lifecycle._supervise_resources(self.manifest, spec, sys.executable,
                    child_environment(self.manifest, {}), owner, time.monotonic()+15, spec['stop_grace'], spawn, None)
        with patch.object(keeper, 'launch', return_value=self._fixture_keeper(program)), ThreadPoolExecutor(1) as pool:
            supervisor = pool.submit(supervise)
            self.assertTrue(started.wait(10))
            yield supervisor
            self.assertFalse(self.root.exists())


class FakeDiscord:
    def __init__(self):
        self.threads, self.messages, self.requests, self.limited, self.unreadable = {}, {}, [], False, False

    def __enter__(self): return self

    def __exit__(self, *args): pass

    def archived(self):
        return [thread for thread, row in self.threads.items() if row['thread_metadata']['archived']]

    def open(self, request, timeout):
        method, path = request.get_method(), request.full_url.removeprefix('https://discord.com/api/v10/channels/')
        self.requests.append((method, path))
        if self.limited:
            raise urllib.error.HTTPError(request.full_url, 429, 'limited', {}, io.BytesIO(b'{}'))
        target, _, rest = path.partition('/')
        if method == 'POST':
            thread = str(910000 + len(self.threads))
            result = self.threads[thread] = {'id':thread, 'type':11, 'parent_id':target, 'owner_id':'900003',
                                            'name':json.loads(request.data)['name'],
                                            'thread_metadata':{'archived':False}}
            self.messages[thread] = [{'id':'920000', 'channel_id':thread, 'author':{'id':'900003', 'bot':True}}]
        elif method == 'PATCH':
            assert json.loads(request.data) == {'archived':True}
            result = self.threads[target]
            result['thread_metadata']['archived'] = True
        elif rest:
            before = rest.partition('before=')[2]
            result = [] if self.unreadable else [row for row in self.messages[target] if not before or int(row['id']) < int(before)][:100]
        else:
            rows = self.messages.get(target, [])
            result = {**self.threads[target], 'message_count':len(rows),
                      'last_message_id':max((row['id'] for row in rows), default=None)}
        response = io.BytesIO(json.dumps(result).encode())
        response.status = 200
        return response


class CreatedThreadArchiveTests(unittest.TestCase):
    def setUp(self):
        self.supervisor = supervisor.InstanceSupervisorTests(methodName='runTest')
        self.supervisor.setUp()
        self.addCleanup(self.supervisor.doCleanups)
        self.fixture, self.manifest, self.root = self.supervisor.fixture, self.supervisor.manifest, self.supervisor.root
        self.ids = {'claude_bot_token':'900001', 'codex_bot_token':'900002',
                    'command_bot_token':'900006', 'notify_bot_token':'900003'}
        for name in self.ids:
            path = self.root/'credential'/name
            path.write_text('synthetic-'+name)
            path.chmod(0o600)
        self.observed = [{'name':name, 'application_id':value, **identity._credential(self.root, name)[0]}
                         for name, value in self.ids.items()]
        self.discord = FakeDiscord()
        transport = patch.object(discord_rest, '_transport', return_value=self.discord)
        transport.start()
        self.addCleanup(transport.stop)

    def create_threads(self, count, manifest=None):
        manifest = manifest or self.manifest
        admitted = SimpleNamespace(manifest=manifest, observed=self.observed)
        client = discord_rest.Client(admitted, time.monotonic()+10)
        return [client.create_thread('900004') for _ in range(count)]

    def record_run(self):
        dead = subprocess.Popen([sys.executable, '-c', 'pass'])
        dead.wait(timeout=5)
        write_private_json(self.root, 'runtime/instance-run.json',
            {'instance_id':self.root.name, 'pid':dead.pid, 'supervisor_pid':dead.pid, 'nonce':'fixture',
             'identities':self.observed})
        return dead.pid

    down = InstanceDownTests.down

    def test_down_archives_only_its_own_threads_without_human_messages(self):
        own, human, foreign = self.create_threads(3)
        self.discord.messages[human] = [
            {'id':str(920200-index), 'channel_id':human, 'author':{'id':'900001', 'bot':True}} for index in range(100)
        ] + [{'id':'920001', 'channel_id':human, 'author':{'id':'930000'}}]
        self.discord.threads[foreign]['owner_id'] = '930000'
        self.discord.threads['940000'] = {**self.discord.threads[own], 'id':'940000', 'thread_metadata':{'archived':False}}
        self.record_run()
        code, result = self.down()
        self.assertEqual((code, result['status']), (0, 'REMOVED'), result)
        self.assertEqual(self.discord.archived(), [own])
        self.assertEqual([row for row in self.discord.requests if row[0] not in ('GET', 'POST')], [('PATCH', own)])
        self.assertEqual(result['threads'], {'archived':[own], 'kept':{human:'human_message', foreign:'not_owned'}})

    def test_unreadable_history_is_not_empty_history(self):
        thread, = self.create_threads(1)
        self.discord.messages[thread].append({'id':'920001', 'channel_id':thread, 'author':{'id':'930000'}})
        self.discord.unreadable = True
        self.record_run()
        result = self.down()[1]
        self.assertEqual(self.discord.archived(), [])
        self.assertEqual(result['threads'], {'archived':[], 'kept':{thread:'unconfirmed'}})

    def test_foreign_instance_record_cannot_authorize_archive(self):
        foreign, = self.create_threads(1, {**self.manifest, 'instance_id':'other-instance'})
        own, = self.create_threads(1)
        self.discord.threads['940000'] = {**self.discord.threads[own], 'id':'940000', 'thread_metadata':{'archived':False}}
        self.discord.messages['940000'] = []
        (self.root/'outputs/created-thread-940000').write_text('940000\n')
        self.record_run()
        self.assertEqual(self.down()[0], 0)
        self.assertEqual(self.discord.archived(), [own])
        self.assertNotIn(('PATCH', foreign), self.discord.requests)

    def test_mixed_instance_record_cannot_authorize_archive(self):
        foreign, = self.create_threads(1, {**self.manifest, 'instance_id':'other-instance'})
        path, = (self.root/'outputs').glob('created-thread-*.json')
        path.write_text(json.dumps({**json.loads(path.read_text()), 'instance_id':self.manifest['instance_id']}))
        self.record_run()
        self.assertEqual(self.down()[0], 0)
        self.assertNotIn(('PATCH', foreign), self.discord.requests)

    def test_down_during_thread_creation_does_not_lose_the_thread(self):
        self.record_run()
        respond, interrupted = self.discord.open, []

        def interleave(request, timeout):
            response = respond(request, timeout)
            if request.get_method() == 'POST':
                interrupted.append(self.down())
            return response

        with patch.object(self.discord, 'open', side_effect=interleave), \
                patch.object(lifecycle, 'MAX_STOP_GRACE_SECONDS', 1):
            thread, = self.create_threads(1)
        self.assertEqual(len(interrupted), 1)
        self.down()
        self.assertEqual(self.discord.archived(), [thread], interrupted)
        self.assertFalse(self.root.exists())

    def test_nested_record_does_not_stop_the_shutdown(self):
        own, = self.create_threads(1)
        (self.root/'outputs/created-thread-nested.json').write_text('['*100000+']'*100000)
        self.record_run()
        self.assertEqual(self.down()[0], 0)
        self.assertEqual(self.discord.archived(), [own])

    def test_unrecordable_thread_is_never_created(self):
        (self.root/'outputs').chmod(0o755)
        with contextlib.suppress(discord_rest.InstanceError):
            self.create_threads(1)
        self.assertEqual(self.discord.threads, {})

    def test_unconfirmed_shutdown_still_archives_the_threads(self):
        own, = self.create_threads(1)
        pid = self.record_run()
        write_private_json(self.root, keeper.OWNER_FILE,
            {'root':str(self.root), 'nonce':'fixture', 'keeper_pid':pid, 'sockets':{},
             'known_resources_closed':True, 'gateway_exit_confirmed':False, 'resources':[]})
        self.assertEqual(self.down()[0], 6)
        self.assertEqual(self.discord.archived(), [own])

    def test_failed_up_archives_the_threads(self):
        digest = self.supervisor.binary_fixture()
        frame = json.dumps({'kind':'admission', 'schema':1, 'identities':self.ids})+'\n'

        def admission():
            read, write = os.pipe()
            os.write(write, frame.encode())
            os.close(write)
            stream = os.fdopen(read)
            self.addCleanup(stream.close)
            return stream

        for outcome in ({'status':'TIMEOUT'}, lifecycle.CleanupPending(None)):
            created = []

            def failing(*args, **kwargs):
                created.extend(self.create_threads(1))
                if isinstance(outcome, Exception):
                    raise outcome
                return outcome

            with self.subTest(outcome=outcome), patch.object(identity, 'probe', return_value=self.observed), \
                    patch.object(lifecycle, '_supervise_resources', side_effect=failing), \
                    contextlib.suppress(lifecycle.CleanupPending):
                self.supervisor.supervise(digest, resources={}, control_stream=admission())
            self.assertEqual(len(created), 1)
            self.assertIn(created[0], self.discord.archived())

    def test_rate_limit_stops_archiving_and_is_reported(self):
        threads = self.create_threads(3)
        self.record_run()
        self.discord.limited = True
        self.discord.requests.clear()
        code, result = self.down()
        self.assertEqual((code, result['status']), (0, 'REMOVED'), result)
        self.assertEqual(len(self.discord.requests), 1)
        self.assertEqual(result['threads'], {'archived':[], 'kept':dict.fromkeys(threads, 'rate_limited')})


class DiscordUserAgentTests(unittest.TestCase):
    def test_identity_and_driver_use_the_shared_user_agent(self):
        expected = "DiscordBot (https://github.com/itismyfield/AgentDesk, 0.1)"
        requests=[]
        class Response:
            status=200
            def __enter__(self): return self
            def __exit__(self,*args): pass
            def read(self,*args): return b'{}'
        class Transport:
            def __enter__(self): return self
            def __exit__(self,*args): pass
            def open(self, request, **kwargs): requests.append(request); return Response()
        with patch.object(identity,'_transport',return_value=Transport()):
            identity.request_json('https://discord.com/api/v10/oauth2/applications/@me',time.monotonic()+5,b'synthetic')
        admission=SimpleNamespace(manifest={'root':'/synthetic'},observed={})
        with patch.object(discord_rest,'_transport',return_value=Transport()), \
                patch.object(discord_rest,'recheck_credentials'), \
                patch.object(discord_rest,'_credential',return_value=(None,b'synthetic')):
            discord_rest.Client(admission,time.monotonic()+5)._http('notify','GET','/synthetic')
        self.assertEqual(len(requests),2)
        self.assertEqual([r.get_header('User-agent') for r in requests],[expected,expected])
