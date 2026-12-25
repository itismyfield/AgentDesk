"""Kernel lease and bounded, non-ready instance supervisor effects."""

import concurrent.futures
import contextlib
import errno
import fcntl
import hashlib
import json
import os
from pathlib import Path
import queue
import resource
import signal
import stat
import subprocess
import sys
import tempfile
import threading
import time
import unittest
import uuid
from unittest import mock

from scripts.dev_instance import keeper, lease
from scripts.dev_instance.files import InstanceError
from scripts.dev_instance import lifecycle
from tests import test_dev_instance as declarations

CHANNELS = ["900011", "900012"]
SECOND = ["900013", "900014"]


class InstanceLeaseTests(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory(prefix="instance-lease-")
        self.addCleanup(self.temporary.cleanup)
        self.base = Path(self.temporary.name).resolve()
        self.base.chmod(0o700)
        self.instance_id = str(uuid.uuid4())
        self.root = self.base / self.instance_id
        self.root.mkdir(mode=0o700)

    def test_exclusive_lease_is_real_and_close_only(self):
        with lease.acquire(self.root, self.instance_id, CHANNELS) as owner:
            path = self.base / lease.seat_file(lease.LEASE_NAME, CHANNELS)
            identity = path.stat()
            self.assertEqual(json.loads(path.read_text()), owner.witness())
            self.assertFalse(os.get_inheritable(owner.fd))
            with self.assertRaises(lease.LeaseBusy):
                lease.acquire(self.root, self.instance_id, CHANNELS)
        with lease.acquire(self.root, self.instance_id, CHANNELS):
            self.assertEqual(path.stat().st_ino, identity.st_ino)

    def test_private_fixed_path_rejects_links_modes_and_foreign_roots(self):
        path = self.base / lease.seat_file(lease.LEASE_NAME, CHANNELS)
        foreign = self.base / "foreign"
        foreign.write_text("preserve foreign bytes")
        path.symlink_to(foreign)
        with self.assertRaises((InstanceError, OSError)):
            lease.acquire(self.root, self.instance_id, CHANNELS)
        self.assertEqual(foreign.read_text(), "preserve foreign bytes")
        path.unlink()
        os.link(foreign, path)
        with self.assertRaises(InstanceError):
            lease.acquire(self.root, self.instance_id, CHANNELS)
        path.unlink()
        path.write_text("existing")
        path.chmod(0o644)
        with self.assertRaises(InstanceError):
            lease.acquire(self.root, self.instance_id, CHANNELS)
        path.chmod(0o600)
        self.base.chmod(0o755)
        with self.assertRaises(InstanceError):
            lease.acquire(self.root, self.instance_id, CHANNELS)
        self.base.chmod(0o700)
        with self.assertRaises(InstanceError):
            lease.acquire(self.root, str(uuid.uuid4()), CHANNELS)

    def second_seat(self, available_kib, platform="linux"):
        root = self.base / str(uuid.uuid4())
        root.mkdir(mode=0o700)
        memory = self.base / "meminfo"
        memory.write_text(f"MemTotal: 99999999 kB\nMemAvailable: {available_kib} kB\n")
        with mock.patch.object(lease, "MEMORY_INFO", memory), mock.patch.object(lease.sys, "platform", platform), \
                lease.acquire(root, root.name, SECOND) as owner:
            lease.admit_memory(owner)
            return keeper.ResourceLock(root, str(uuid.uuid4()), SECOND)

    def test_linux_runs_two_channel_seats_only_while_memory_exceeds_eight_gib(self):
        limit = 8 << 20
        with mock.patch.object(lease.sys, "platform", "linux"), lease.acquire(self.root, self.instance_id, CHANNELS), \
                contextlib.closing(keeper.ResourceLock(self.root, str(uuid.uuid4()), CHANNELS)):
            with self.assertRaises(lease.LeaseBusy):
                lease.acquire(self.root, self.instance_id, CHANNELS[::-1])
            with self.assertRaises(lease.LeaseBusy):
                self.second_seat(limit)
            with contextlib.closing(self.second_seat(limit + 1)) as second:
                second.finish()
        with contextlib.closing(self.second_seat(limit)):
            pass

    def test_darwin_keeps_one_seat_for_every_channel_set(self):
        with mock.patch.object(lease.sys, "platform", "darwin"), lease.acquire(self.root, self.instance_id, CHANNELS):
            self.assertTrue((self.base / lease.LEASE_NAME).exists())
            with self.assertRaises(lease.LeaseBusy):
                self.second_seat(64 << 20, "darwin")

    def test_witness_drift_and_replaced_inode_refuse_without_deletion(self):
        with lease.acquire(self.root, self.instance_id, CHANNELS) as owner:
            path = self.base / lease.seat_file(lease.LEASE_NAME, CHANNELS)
            record = owner.witness()
            record["nonce"] = str(uuid.uuid4())
            path.write_text(json.dumps(record))
            with self.assertRaises(InstanceError):
                owner.verify()
        with lease.acquire(self.root, self.instance_id, CHANNELS) as owner:
            path.rename(self.base / "old-owned-inode")
            path.write_text("foreign replacement remains")
            path.chmod(0o600)
            with self.assertRaises(InstanceError):
                owner.verify()
        self.assertEqual(path.read_text(), "foreign replacement remains")

    def test_publication_failure_releases_only_its_fd_and_keeps_inode(self):
        with mock.patch.object(lease.os, "pwrite", side_effect=OSError("synthetic write failure")):
            with self.assertRaises(OSError):
                lease.acquire(self.root, self.instance_id, CHANNELS)
        path = self.base / lease.seat_file(lease.LEASE_NAME, CHANNELS)
        inode = path.stat().st_ino
        with lease.acquire(self.root, self.instance_id, CHANNELS):
            self.assertEqual(path.stat().st_ino, inode)

    def test_parent_close_does_not_unlock_inherited_child_description(self):
        owner = lease.acquire(self.root, self.instance_id, CHANNELS)
        lease_path = self.base / lease.seat_file(lease.LEASE_NAME, CHANNELS)
        original_inode = lease_path.stat().st_ino
        child = subprocess.Popen(
            [sys.executable, "-c", "import os,sys;os.fstat(int(sys.argv[1]));print('held',flush=True);sys.stdin.read()", str(owner.fd)],
            stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
            pass_fds=(owner.fd,), text=True, env={"PATH": "/usr/bin:/bin"})
        try:
            self.assertEqual(child.stdout.readline(), "held\n")
            owner.close()
            with self.assertRaises(lease.LeaseBusy):
                lease.acquire(self.root, self.instance_id, CHANNELS)
        finally:
            owner.close()
            child.communicate(input="stop", timeout=5)
        self.assertEqual(child.returncode, 0)
        try:
            next_owner = lease.acquire(self.root, self.instance_id, CHANNELS)
        except lease.LeaseBusy:
            self.fail("last inherited child exited but the fixed-inode lease remained busy")
        with next_owner:
            self.assertEqual(lease_path.stat().st_ino, original_inode)
        print("LAST_HOLDER_REACQUIRE " + json.dumps({
            "child_exit": child.returncode, "inode_before": original_inode,
            "inode_after": lease_path.stat().st_ino, "reacquired": True,
            "release": "parent close then child cooperative stdin exit", "lease_unlink": False}), flush=True)

    def test_1000_independent_opens_have_one_held_winner_and_999_busy(self):
        count, workers = 1000, 32
        original_limits = resource.getrlimit(resource.RLIMIT_NOFILE)
        needed = 2 * count + 128
        hard = original_limits[1]
        self.assertTrue(hard == resource.RLIM_INFINITY or hard >= needed,
                        "test process hard FD limit cannot support the explicit 1000-open bound")
        resource.setrlimit(resource.RLIMIT_NOFILE, (max(original_limits[0], needed), hard))
        candidates = []
        gate, release = threading.Event(), threading.Event()
        first_lock = threading.Lock()
        first = []
        results = queue.Queue()
        worker_ready = queue.Queue()

        def attempt(index, candidate):
            if index < workers:
                worker_ready.put((index, threading.get_ident()))
            gate.wait()
            owns_barrier = False
            try:
                candidate.lock()
                with first_lock:
                    if not first:
                        first.append(index)
                        owns_barrier = True
                results.put((index, "winner"))
                if owns_barrier:
                    if not release.wait(30):
                        results.put((index, "barrier_timeout"))
            except lease.LeaseBusy as error:
                results.put((index, "busy" if error.errno == errno.EWOULDBLOCK else f"errno:{error.errno}"))
            except BaseException as error:
                results.put((index, type(error).__name__))
            finally:
                candidate.close()

        try:
            for _ in range(count):
                candidates.append(lease.open_candidate(self.root, self.instance_id, CHANNELS))
            self.assertEqual(len({candidate.fd for candidate in candidates}), count)
            self.assertEqual(len({candidate.parent_fd for candidate in candidates}), count)
            self.assertEqual(len(candidates), count)
            original_inode = (self.base / lease.seat_file(lease.LEASE_NAME, CHANNELS)).stat().st_ino
            with concurrent.futures.ThreadPoolExecutor(max_workers=workers) as executor:
                futures = []
                try:
                    for index, candidate in enumerate(candidates):
                        futures.append(executor.submit(attempt, index, candidate))
                    ready = [worker_ready.get(timeout=10) for _ in range(workers)]
                    self.assertEqual({index for index, _ in ready}, set(range(workers)))
                    self.assertEqual(len({identity for _, identity in ready}), workers)
                    gate.set()
                    actual = [results.get(timeout=20) for _ in range(count)]
                    self.assertEqual({index for index, _ in actual}, set(range(count)))
                    self.assertEqual(len(actual), count)
                    outcomes = [outcome for _, outcome in actual]
                    print("LEASE_1000 " + json.dumps({
                        "selected": count, "executed": len(actual), "winner": outcomes.count("winner"),
                        "busy": outcomes.count("busy"), "busy_errno": errno.EWOULDBLOCK,
                        "busy_errno_name": "EWOULDBLOCK", "other": sum(value not in {"winner", "busy"} for value in outcomes),
                        "duplicate_attempts": len(actual) - len({index for index, _ in actual}),
                        "independent_opens": len(candidates), "workers": workers, "open_gate_prepared": count,
                        "worker_ready_ids": sorted(index for index, _ in ready), "worker_ready_count": len(ready),
                        "worker_thread_ids": sorted(identity for _, identity in ready),
                        "winner_held_until_results": len(actual) if first and not release.is_set() else 0,
                        "fd_limit_before": original_limits, "fd_limit_applied": resource.getrlimit(resource.RLIMIT_NOFILE),
                        "executed_ids": sorted(index for index, _ in actual)}), flush=True)
                    self.assertEqual(outcomes.count("winner"), 1)
                    self.assertEqual(outcomes.count("busy"), 999)
                    self.assertEqual(set(outcomes), {"winner", "busy"})
                    with self.assertRaises(lease.LeaseBusy):
                        lease.acquire(self.root, self.instance_id, CHANNELS)
                finally:
                    gate.set()
                    release.set()
                for future in futures:
                    future.result(timeout=5)
            self.assertTrue(results.empty())
            with lease.acquire(self.root, self.instance_id, CHANNELS):
                self.assertEqual((self.base / lease.seat_file(lease.LEASE_NAME, CHANNELS)).stat().st_ino, original_inode)
        finally:
            release.set()
            for candidate in candidates:
                candidate.close()
            resource.setrlimit(resource.RLIMIT_NOFILE, original_limits)
        self.assertEqual(resource.getrlimit(resource.RLIMIT_NOFILE), original_limits)


class BotLeaseTests(unittest.TestCase):
    TUI = {"claude": "900001", "codex": "900002", "driver": "900003"}
    AGY = {"antigravity": "900004", "driver": "900003"}

    def setUp(self):
        temporary = tempfile.TemporaryDirectory(prefix="bot-lease-")
        self.addCleanup(temporary.cleanup)
        self.home = Path(temporary.name).resolve()
        self.shared = self.home / "lease-host/.adk/dev/instances"
        self.other = self.home / "other-host/.adk/dev/instances"
        for pool in (self.shared, self.other):
            pool.mkdir(mode=0o700, parents=True)
        ssh = self.home / "bin/ssh"
        ssh.parent.mkdir()
        ssh.write_text(f"""#!{sys.executable}
import os, subprocess, sys, threading
host, command = sys.argv[-2:]
if host != "lease-host" or "BatchMode=yes" not in sys.argv:
    sys.exit(255)
os.environ["HOME"] = {str(self.home / "lease-host")!r}
with subprocess.Popen(["sh", "-c", command], stdin=subprocess.PIPE, stdout=subprocess.PIPE) as remote:
    def relay():
        while data := os.read(remote.stdout.fileno(), 4096):
            os.write(1, data)
        os._exit(0)
    threading.Thread(target=relay, daemon=True).start()
    while data := os.read(0, 4096):
        remote.stdin.write(data)
""")
        ssh.chmod(0o700)
        self.enterContext(mock.patch.dict(os.environ, {
            "PATH": os.pathsep.join((str(ssh.parent), str(Path(sys.executable).parent), "/usr/bin", "/bin"))}))

    def test_one_bot_set_has_one_holder_and_is_free_as_soon_as_it_closes(self):
        with lease.acquire_bots(self.shared, self.TUI, CHANNELS, {}):
            with self.assertRaises(lease.LeaseBusy):
                lease.acquire_bots(self.shared, dict(reversed(self.TUI.items())), CHANNELS, {})
            with lease.acquire_bots(self.shared, self.AGY, SECOND, {}) as other:
                self.assertTrue(other.alive())
        with lease.acquire_bots(self.shared, self.TUI, CHANNELS, {}):
            pass

    def test_two_channel_seats_of_one_bot_run_together_without_sharing_a_channel(self):
        with lease.acquire_bots(self.shared, self.TUI, CHANNELS, {}) as first:
            with lease.acquire_bots(self.shared, self.TUI, SECOND, {}) as second:
                self.assertTrue(first.alive() and second.alive())
                for channels in (CHANNELS, SECOND, [CHANNELS[0], "900015"]):
                    with self.assertRaises(lease.LeaseBusy):
                        lease.acquire_bots(self.shared, self.TUI, channels[::-1], {})

    def test_two_hosts_contend_for_the_same_kernel_lock_and_link_loss_frees_it(self):
        (self.other / lease.HOST_FILE).write_text("lease-host\n")
        with lease.acquire_bots(self.shared, self.TUI, CHANNELS, {}):
            with self.assertRaises(lease.LeaseBusy):
                lease.acquire_bots(self.other, self.TUI, CHANNELS, {})
            with lease.acquire_bots(self.other, self.AGY, SECOND, {}):
                pass
        remote = lease.acquire_bots(self.other, self.TUI, CHANNELS, {})
        self.addCleanup(remote.close)
        with self.assertRaises(lease.LeaseBusy):
            lease.acquire_bots(self.shared, self.TUI, CHANNELS, {})
        self.assertTrue(remote.alive())
        remote.holder.kill()
        remote.holder.wait(timeout=10)
        self.assertFalse(remote.alive())
        deadline = time.monotonic() + 10
        while True:
            try:
                lease.acquire_bots(self.shared, self.TUI, CHANNELS, {}).close()
                break
            except lease.LeaseBusy:
                self.assertLess(time.monotonic(), deadline, "a dead link kept the shared lock")

    def test_an_unreachable_or_option_like_lease_host_never_falls_back_to_a_local_lock(self):
        for host in ("unreachable-host", "-oProxyCommand=true"):
            with self.subTest(host=host), self.assertRaises(InstanceError) as refused:
                lease.acquire_bots(self.other, self.TUI, CHANNELS, {lease.HOST_ENV: host})
            self.assertNotIsInstance(refused.exception, lease.LeaseBusy)
        self.assertEqual(list(self.other.glob(".gateway.*")), [])


class InstanceSupervisorTests(unittest.TestCase):
    def test_verified_sigterm_scope_is_temporary_and_legacy_is_untouched(self):
        original = signal.getsignal(signal.SIGTERM)
        with lifecycle._verified_sigterm(False) as stopped:
            self.assertIs(signal.getsignal(signal.SIGTERM), original)
            self.assertFalse(stopped.is_set())
        with lifecycle._verified_sigterm(True) as stopped:
            handler = signal.getsignal(signal.SIGTERM)
            self.assertIsNot(handler, original)
            handler(signal.SIGTERM, None)
            self.assertTrue(stopped.is_set())
        self.assertIs(signal.getsignal(signal.SIGTERM), original)

    def setUp(self):
        self.fixture = declarations.InstanceDeclarationTests(methodName="runTest")
        self.fixture.setUp()
        self.addCleanup(self.fixture.doCleanups)
        self.fixture.base.chmod(0o700)
        self.manifest = self.fixture.prepare()
        self.root = Path(self.manifest["root"])
        exclude = self.fixture.worktree / ".git/info/exclude"
        exclude.write_text(exclude.read_text() + "\ntarget/\n")
        self.binary = self.fixture.worktree / "target/debug/agentdesk"
        self.binary.parent.mkdir(parents=True)

    def test_occupied_declared_ports_refuse_after_lease_before_spawn(self):
        digest = self.binary_fixture()
        for section in ('api', 'postgres'):
            with self.subTest(endpoint=section), socket.socket(socket.AF_INET, socket.SOCK_STREAM) as occupied:
                occupied.bind(('127.0.0.1', self.manifest[section]['port']))
                occupied.listen(1)
                spawn = mock.Mock(side_effect=AssertionError('occupied declared port reached Gateway spawn'))
                with self.assertRaises(InstanceError):
                    self.supervise(digest, spawn=spawn)
                spawn.assert_not_called()
                self.assertFalse((self.root / 'child-capture.json').exists())
                self.assertTrue((self.fixture.base / lease.seat_file(lease.LEASE_NAME, declarations.profile()["channels"])).exists())
            with lease.acquire(self.root, self.fixture.instance_id, self.manifest["profile"]["channels"]):
                pass

    @contextlib.contextmanager
    def child_channel(self):
        with tempfile.TemporaryDirectory(prefix="adk-child-", dir="/tmp") as directory, \
                socket.socket(socket.AF_UNIX) as listener:
            path = str(Path(directory) / "ready")
            listener.bind(path)
            listener.listen(1)
            listener.settimeout(30)
            yield path, listener

    def binary_fixture(self, *, channel=None, ignore_term=False, exit_code=0):
        script = f'''#!{sys.executable}
import json,os,signal,socket,sys
from pathlib import Path
root=Path(os.environ["AGENTDESK_ROOT_DIR"])
witness=json.loads(os.environ["AGENTDESK_TEST_LEASE"])
fd=witness["fd"]
metadata=os.fstat(fd)
record=json.loads(os.pread(fd,4096,0))
if {ignore_term!r}: signal.signal(signal.SIGTERM,signal.SIG_IGN)
capture={{"pid":os.getpid(),"argv":sys.argv[1:],"environment":dict(os.environ),"cwd":os.getcwd(),"witness":witness,"record":record,"device":metadata.st_dev,"inode":metadata.st_ino,"inherited":os.get_inheritable(fd)}}
(root/"child-capture.json").write_text(json.dumps(capture))
if {channel!r}:
    with socket.socket(socket.AF_UNIX) as ready:
        ready.settimeout(30)
        ready.connect({channel!r})
        ready.sendall(b"R")
        ready.recv(1)
        os.close(fd)
sys.exit({exit_code})
'''
        self.binary.write_text(script)
        self.binary.chmod(0o700)
        return hashlib.sha256(self.binary.read_bytes()).hexdigest()

    def supervise(self, digest, **kwargs):
        arguments = {"head": self.manifest["head"], "binary_sha256": digest,
                     "wall_timeout": 5, "stop_grace": 0.1}
        arguments.update(kwargs)
        return lifecycle.supervise(self.fixture.base, self.fixture.instance_id,
                                   {"AGENTDESK_TOKEN": declarations.SENTINEL}, **arguments)

    def test_actual_exec_receives_declared_env_argv_and_same_lease_fd(self):
        digest = self.binary_fixture()
        result = self.supervise(digest)
        self.assertEqual(result["status"], "STOPPED")
        self.assertFalse(result["live_ready"])
        self.assertEqual(result["restarts"], 0)
        self.assertEqual(result["child_exit"], 0)
        capture = json.loads((self.root / "child-capture.json").read_text())
        self.assertEqual(capture["argv"], ["dcserver"])
        self.assertEqual(capture["pid"], result["child_pid"])
        self.assertEqual(capture["cwd"], str(self.root))
        self.assertEqual(capture["witness"], capture["record"])
        self.assertEqual((capture["device"], capture["inode"]),
                         (capture["witness"]["device"], capture["witness"]["inode"]))
        self.assertTrue(capture["inherited"])
        for name in ("HOME", "CLAUDE_CONFIG_DIR", "CODEX_HOME", "AGENTDESK_API_URL", "ADK_API_URL"):
            self.assertEqual(capture["environment"][name], declarations.child_environment(self.manifest, {})[name])
        self.assertNotIn(declarations.SENTINEL, json.dumps(capture))
        self.assertNotIn("TMUX", capture["environment"])
        self.assertNotIn("TMUX_PANE", capture["environment"])
        with lease.acquire(self.root, self.fixture.instance_id, self.manifest["profile"]["channels"]):
            pass

    def test_umask_0002_build_runs_from_an_owned_0755_copy_with_a_payload_accepted_image(self):
        digest = self.binary_fixture()
        self.binary.chmod(0o775)
        launched = []
        def spawn(argv, **kwargs):
            image = Path(argv[0])
            with image.open('rb') as source:
                launched.append((image, stat.S_IMODE(image.stat().st_mode),
                                 lifecycle.identity.run_payload(self.manifest, source, digest, [])))
            return subprocess.Popen(argv, **kwargs)
        self.assertEqual(self.supervise(digest, spawn=spawn)["status"], "STOPPED")
        [(image, mode, payload)] = launched
        self.assertEqual((image, mode), (self.root / "runtime/agentdesk", 0o755))
        self.assertEqual(payload["binary"]["sha256"], digest)
        self.assertEqual(stat.S_IMODE(self.binary.stat().st_mode), 0o775)

    @unittest.skipUnless(sys.platform.startswith("linux"), "Linux verified executable")
    def test_linux_verified_up_runs_umask_0002_copy_by_its_pinned_fd(self):
        from scripts.dev_instance import identity, keeper
        digest = self.binary_fixture()
        script = self.binary.read_bytes()
        self.binary.unlink()
        previous = os.umask(0o002)
        try:
            with os.fdopen(os.open(self.binary, os.O_CREAT | os.O_EXCL | os.O_WRONLY, 0o777), "wb") as output:
                output.write(script)
        finally:
            os.umask(previous)
        self.assertEqual(stat.S_IMODE(self.binary.stat().st_mode), 0o775)
        process = mock.Mock()
        process.wait.return_value = 0
        ready = {"state": "RUNNING", "sockets": {}}
        closed = {"state": "STOPPED", "known_resources_closed": True}

        def spawn(argv, **kwargs):
            run = json.loads(kwargs["env"][identity.RUN_ENV])["binary"]
            image = Path(argv[0])
            self.assertEqual(image, self.root / "runtime/agentdesk")
            self.assertIn(run["fd"], kwargs["pass_fds"])
            self.assertEqual(stat.S_IMODE(image.stat().st_mode), 0o755)
            self.assertTrue(os.path.samestat(image.stat(), os.fstat(run["fd"])))
            image.rename(image.with_suffix(".saved"))
            self.assertTrue(os.path.exists(kwargs.get("executable", argv[0])))
            with subprocess.Popen(argv, **kwargs) as child:
                child.wait(timeout=5)
            return child

        with (
            mock.patch.object(lifecycle, "initial_frame", return_value=({}, None)),
            mock.patch.object(identity, "probe", return_value=[]),
            mock.patch("scripts.dev_instance.lifecycle.resource_spec", return_value=({"startup_timeout": 1, "stop_grace": .1}, None)),
            mock.patch.object(keeper, "launch", return_value=(process, mock.Mock())),
            mock.patch.object(keeper, "receive", side_effect=[ready, closed]),
            mock.patch.object(keeper, "send"),
            mock.patch.object(identity, "wait_health", return_value={"live_ready": True}),
        ):
            result = self.supervise(digest, spawn=spawn, resources={})
        self.assertEqual((result["status"], result["verified"], result["child_exit"]), ("STOPPED", True, 0))
        self.assertEqual(json.loads((self.root / "child-capture.json").read_text())["argv"], ["dcserver"])
        self.assertEqual(stat.S_IMODE(self.binary.stat().st_mode), 0o775)

    def test_runtime_witness_refusal_reports_the_health_failure_reason(self):
        from scripts.dev_instance import identity, keeper
        digest = self.binary_fixture()
        child = mock.Mock(pid=313131, returncode=0)
        child.poll.return_value = child.wait.return_value = 0
        process = mock.Mock()
        process.wait.return_value = 0
        ready = {"state": "RUNNING", "sockets": {}}
        closed = {"state": "STOPPED", "known_resources_closed": True}
        reason = "runtime exited before health verification"
        with (
            mock.patch.object(lifecycle, "initial_frame", return_value=({}, None)),
            mock.patch.object(identity, "probe", return_value=[]),
            mock.patch.object(lifecycle, "resource_spec", return_value=({"startup_timeout": 1, "stop_grace": .1}, None)),
            mock.patch.object(keeper, "launch", return_value=(process, mock.Mock())),
            mock.patch.object(keeper, "receive", side_effect=[ready, closed]),
            mock.patch.object(keeper, "send"),
            mock.patch.object(identity, "wait_health", side_effect=InstanceError(reason)),
            self.assertRaises(InstanceError) as refused,
        ):
            self.supervise(digest, spawn=mock.Mock(return_value=child), resources={})
        self.assertEqual(str(refused.exception), f"runtime witness verification refused: {reason}")

    def test_bounds_and_source_mismatch_refuse_before_spawn_or_lease(self):
        digest = self.binary_fixture()
        variants = [{"max_gateway": 2}, {"max_gateway": True}, {"wall_timeout": 0},
                    {"wall_timeout": float("inf")}, {"wall_timeout": float("nan")},
                    {"wall_timeout": 601}, {"wall_timeout": 60, "stop_grace": 31}, {"stop_grace": 0},
                    {"wall_timeout": 0.05, "stop_grace": 0.1},
                    {"head": "0" * 40}, {"binary_sha256": "0" * 64}]
        for variant in variants:
            with self.subTest(variant=variant):
                spawn = mock.Mock()
                with self.assertRaises(InstanceError):
                    self.supervise(digest, spawn=spawn, **variant)
                spawn.assert_not_called()
                self.assertFalse((self.fixture.base / lease.seat_file(lease.LEASE_NAME, declarations.profile()["channels"])).exists())

        with mock.patch.object(lifecycle, 'validate', return_value={**self.manifest, 'codex_login': {}}):
            for kwargs, reason in [({}, 'owned runtime resources'),
                                   ({'resources': {}, 'measurement': {}}, 'measurement requires')]:
                with self.subTest(kwargs=kwargs), self.assertRaisesRegex(InstanceError, reason):
                    self.supervise(digest, spawn=spawn, **kwargs)
                spawn.assert_not_called()
                self.assertFalse((self.fixture.base / lease.seat_file(lease.LEASE_NAME, declarations.profile()["channels"])).exists())

    def test_multiple_gateway_children_refuse_without_spawning(self):
        digest = self.binary_fixture()
        spawn = mock.Mock()
        with self.assertRaises(InstanceError):
            self.supervise(digest, max_gateway=2, spawn=spawn)
        spawn.assert_not_called()
        self.assertFalse((self.fixture.base / lease.seat_file(lease.LEASE_NAME, declarations.profile()["channels"])).exists())

    def test_wall_timeout_stops_only_owned_child_and_releases_lease(self):
        with self.child_channel() as (path, listener), contextlib.ExitStack() as cleanup:
            digest = self.binary_fixture(channel=path, ignore_term=True)
            def ready_spawn(*args, **kwargs):
                child = subprocess.Popen(*args, **kwargs)
                cleanup.callback(child.wait, timeout=30)
                cleanup.callback(child.kill)
                connected, _ = listener.accept()
                cleanup.enter_context(connected)
                connected.settimeout(30)
                self.assertEqual(connected.recv(1), b"R")
                real_wait = child.wait

                def wait(*, timeout):
                    wait_budgets.append(timeout)
                    if len(wait_budgets) <= 2:
                        raise subprocess.TimeoutExpired(child.args, timeout)
                    return real_wait(timeout=30)

                # Dispatch both real signals but drive the two wait expirations on demand.
                child.wait = wait
                return child

            wait_budgets = []
            clock = mock.Mock(wraps=time, monotonic=lambda: 10)
            with mock.patch.object(lifecycle, "time", clock):
                result = self.supervise(digest, wall_timeout=2, stop_grace=0.1, spawn=ready_spawn)
            self.assertEqual(wait_budgets, [2, 0.1, 0.1])
        self.assertEqual(result["status"], "TIMEOUT")
        self.assertEqual(result["child_exit"], -9)
        with lease.acquire(self.root, self.fixture.instance_id, self.manifest["profile"]["channels"]):
            pass

    def test_nonzero_child_exit_is_failed_and_never_restarted(self):
        digest = self.binary_fixture(exit_code=23)
        result = self.supervise(digest)
        self.assertEqual(result["status"], "FAILED")
        self.assertEqual(result["child_exit"], 23)
        self.assertEqual(result["restarts"], 0)

    def test_cleanup_pending_retains_the_exclusive_child_handle(self):
        digest = self.binary_fixture()

        class Child:
            pid, returncode = 12345, None

            def __init__(self):
                self.signals = []

            def poll(self):
                return None

            def wait(self, timeout):
                raise subprocess.TimeoutExpired("owned fixture child", timeout)

            def terminate(self):
                self.signals.append("term")

            def kill(self):
                self.signals.append("kill")

        child = Child()
        with self.assertRaises(lifecycle.CleanupPending) as raised:
            self.supervise(digest, spawn=lambda *_args, **_kwargs: child)
        self.assertIs(raised.exception.child, child)
        self.assertEqual(child.signals, ["term", "kill"])

    def test_wrapper_sigkill_keeps_child_lock_until_cooperative_exit(self):
        with self.child_channel() as (path, listener):
            digest = self.binary_fixture(channel=path)
            command = [sys.executable, "-E", "-s", "-m", "scripts.dev_instance", "up",
                       "--instance", self.fixture.instance_id, "--head", self.manifest["head"],
                       "--binary-sha256", digest, "--wall-timeout", "60", "--stop-grace", "0.1"]
            with subprocess.Popen(command, cwd=declarations.REPOSITORY,
                                  env={"PATH": "/usr/bin:/bin", "HOME": str(self.fixture.home)},
                                  stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True) as wrapper:
                try:
                    connected, _ = listener.accept()
                    with connected:
                        connected.settimeout(30)
                        self.assertEqual(connected.recv(1), b"R")
                        capture = json.loads((self.root / "child-capture.json").read_text())
                        lease_path = self.fixture.base / lease.seat_file(lease.LEASE_NAME, declarations.profile()["channels"])
                        original_inode = lease_path.stat().st_ino
                        wrapper.kill()
                        wrapper.wait(timeout=30)
                        self.assertEqual(wrapper.returncode, -9)
                        with self.assertRaises(lease.LeaseBusy):
                            lease.acquire(self.root, self.fixture.instance_id, self.manifest["profile"]["channels"])
                        with self.assertRaises(lease.LeaseBusy):
                            lease.acquire_bots(self.fixture.base, self.manifest["profile"]["bots"],
                               self.manifest["profile"]["channels"], {})
                        self.assertEqual(lease_path.stat().st_ino, original_inode)
                        connected.shutdown(socket.SHUT_WR)
                        self.assertEqual(connected.recv(1), b"")
                    with lease.acquire(self.root, self.fixture.instance_id, self.manifest["profile"]["channels"]) as next_owner:
                        self.assertEqual(lease_path.stat().st_ino, original_inode)
                        self.assertNotEqual(next_owner.nonce, capture["witness"]["nonce"])
                    print("WRAPPER_REACQUIRE " + json.dumps({
                        "wrapper_pid": wrapper.pid, "child_pid": capture["pid"], "wrapper_exit": wrapper.returncode,
                        "child_alive_acquire": "EWOULDBLOCK", "child_exit": "cooperative socket EOF",
                        "inode_before": original_inode, "inode_after": lease_path.stat().st_ino,
                        "reacquired": True, "lease_unlink": False, "lease_ttl": False,
                        "release": "close-only after last inherited holder closes the lease"}), flush=True)
                finally:
                    if wrapper.poll() is None:
                        wrapper.kill()
                    wrapper.communicate(timeout=30)

    def test_cli_busy_is_nonzero_and_never_reports_ready(self):
        digest = self.binary_fixture()
        with lease.acquire(self.root, self.fixture.instance_id, self.manifest["profile"]["channels"]):
            result = self.fixture.cli("up", "--instance", self.fixture.instance_id,
                                      "--head", self.manifest["head"], "--binary-sha256", digest,
                                      "--wall-timeout", "1", "--stop-grace", "0.1")
        self.assertEqual(result.returncode, 5, result.stderr)
        self.assertEqual(json.loads(result.stdout), {"status": "DEFERRED_BUSY", "live_ready": False})

    def test_gateways_of_one_bot_start_five_seconds_apart_after_slow_preparation(self):
        digest, second, starts = self.binary_fixture(), str(uuid.uuid4()), []
        selected = declarations.profile()
        selected["channels"] = selected["features"]["env"]["ADK_BUSY_INJECT_DISCORD_CHANNELS"] = SECOND
        prepared, head = threading.Barrier(2), self.manifest["head"]
        spawn = lambda *args, **kwargs: starts.append(time.monotonic()) or subprocess.Popen(*args, **kwargs)
        with (mock.patch.object(lease.sys, "platform", "linux"), mock.patch.object(lifecycle, "admit_memory"),
              mock.patch.object(lifecycle, "worktree_identity", lambda _worktree: (prepared.wait(20), head)[1]),
              concurrent.futures.ThreadPoolExecutor(2) as pool):
            declarations.prepare(self.fixture.base, second, self.fixture.worktree, selected, {})
            runs = [pool.submit(lifecycle.supervise, self.fixture.base, instance, {}, head=head, binary_sha256=digest,
                                wall_timeout=30, stop_grace=.1, spawn=spawn) for instance in (self.fixture.instance_id, second)]
            self.assertEqual([run.result()["status"] for run in runs], ["STOPPED", "STOPPED"])
        self.assertGreaterEqual(abs(starts[1] - starts[0]), 5)

    def test_up_defers_before_spawn_while_another_host_uses_its_bots(self):
        digest, spawn = self.binary_fixture(), mock.Mock()
        with lease.acquire_bots(self.fixture.base, self.manifest["profile"]["bots"],
                               self.manifest["profile"]["channels"], {}):
            with self.assertRaises(lease.LeaseBusy):
                self.supervise(digest, spawn=spawn)
        spawn.assert_not_called()
        self.assertEqual(self.supervise(digest)["status"], "STOPPED")




"""Keeper authority is an original handle or a current nonce, never a disk PID."""

import importlib
import json
import os
from pathlib import Path
import socket
import subprocess
import sys
import tempfile
import unittest
import uuid


class KeeperAdmissionTests(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory(prefix="keeper-")
        self.addCleanup(self.temporary.cleanup)
        self.base = Path(self.temporary.name).resolve()
        self.base.chmod(0o700)
        self.root = self.base / str(uuid.uuid4())
        self.root.mkdir(mode=0o700)
        try:
            self.keeper = importlib.import_module("scripts.dev_instance.keeper")
        except ModuleNotFoundError:
            self.keeper = None

    def api(self):
        self.assertIsNotNone(self.keeper, "normal keeper admission is not implemented")
        return self.keeper

    def test_fixed_resource_lock_is_held_until_confirmed_exit(self):
        keeper = self.api()
        owner = keeper.ResourceLock(self.root, str(uuid.uuid4()), CHANNELS)
        original = (self.base / lease.seat_file(keeper.LOCK_NAME, CHANNELS)).stat()
        try:
            self.assertFalse(os.get_inheritable(owner.fd))
            # An independent open, not the O_EXCL marker, proves the flock contract.
            import fcntl
            fd = os.open(self.base / lease.seat_file(keeper.LOCK_NAME, CHANNELS), os.O_RDWR)
            try:
                with self.assertRaises(BlockingIOError):
                    fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
            finally:
                os.close(fd)
            with self.assertRaises((ValueError, OSError)):
                keeper.ResourceLock(self.root, str(uuid.uuid4()), CHANNELS)
            owner.finish()
        finally:
            owner.close()
        again = keeper.ResourceLock(self.root, str(uuid.uuid4()), CHANNELS)
        try:
            self.assertEqual((self.base / lease.seat_file(keeper.LOCK_NAME, CHANNELS)).stat().st_ino, original.st_ino)
            again.finish()
        finally:
            again.close()

    def test_lost_keeper_marker_refuses_without_pid_adoption(self):
        keeper = self.api()
        owner = keeper.ResourceLock(self.root, str(uuid.uuid4()), CHANNELS)
        marker = (self.base / lease.seat_file(keeper.MARKER_NAME, CHANNELS)).read_bytes()
        owner.close()  # Simulates kernel FD loss with unconfirmed resources.
        from unittest import mock
        with mock.patch.object(os, "kill", side_effect=AssertionError("foreign PID signal")):
            with self.assertRaises(ValueError):
                keeper.ResourceLock(self.root, str(uuid.uuid4()), CHANNELS)
        self.assertEqual((self.base / lease.seat_file(keeper.MARKER_NAME, CHANNELS)).read_bytes(), marker)

    def test_replaced_owner_or_lock_is_not_unlinked(self):
        keeper = self.api()
        owner = keeper.ResourceLock(self.root, str(uuid.uuid4()), CHANNELS)
        marker = self.base / lease.seat_file(keeper.MARKER_NAME, CHANNELS)
        try:
            marker.rename(self.base / "owned-old")
            marker.write_text("foreign replacement")
            marker.chmod(0o600)
            with self.assertRaises(ValueError):
                owner.finish()
            self.assertEqual(marker.read_text(), "foreign replacement")
        finally:
            owner.close()

    def test_private_pool_and_fixed_lock_reject_foreign_paths(self):
        keeper = self.api()
        foreign = self.base / "foreign"
        foreign.write_text("unchanged")
        (self.base / lease.seat_file(keeper.LOCK_NAME, CHANNELS)).symlink_to(foreign)
        with self.assertRaises((ValueError, OSError)):
            keeper.ResourceLock(self.root, str(uuid.uuid4()), CHANNELS)
        self.assertEqual(foreign.read_text(), "unchanged")

    def test_protocol_binds_exact_root_nonce_and_action(self):
        keeper = self.api()
        nonce = str(uuid.uuid4())
        valid = {"root": str(self.root), "nonce": nonce, "action": "down"}
        self.assertTrue(keeper.valid_request(valid, self.root, nonce))
        for field, wrong in [("root", str(self.base / str(uuid.uuid4()))),
                             ("nonce", str(uuid.uuid4())), ("action", "kill-pid")]:
            value = valid | {field: wrong}
            self.assertFalse(keeper.valid_request(value, self.root, nonce))
        self.assertFalse(keeper.valid_request(valid | {"pid": os.getpid()}, self.root, nonce))
        for value in (None, [], {}, True):
            self.assertFalse(keeper.valid_request(valid | {"action": value}, self.root, nonce))

    def test_slow_partial_frame_has_one_total_deadline(self):
        keeper = self.api()
        elapsed = 0
        def receive_byte(_size):
            nonlocal elapsed
            elapsed += 1
            return b"{"
        channel = mock.Mock(gettimeout=lambda: 2, recv=mock.Mock(side_effect=receive_byte))
        clock = mock.Mock(monotonic=lambda: elapsed)
        with mock.patch.object(keeper, "time", clock), self.assertRaisesRegex(TimeoutError, "frame deadline"):
            keeper.receive(channel)
        self.assertEqual(channel.settimeout.call_args_list, [mock.call(2), mock.call(1)])
        self.assertEqual(channel.recv.call_count, 2)




"""Resource authority and failure contracts without installed services."""

import json
import os
from pathlib import Path
import subprocess
import tempfile
import time
import unittest
import uuid
from unittest import mock

from scripts.dev_instance import resources
from scripts.dev_instance.files import InstanceError
from scripts.dev_instance.manifest import child_environment, prepare, resource_plan
from tests.test_dev_instance import profile


class ResourceFixture(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory(prefix="b1r-", dir="/tmp")
        self.addCleanup(self.temporary.cleanup)
        self.scratch = Path(self.temporary.name).resolve()
        self.scratch.chmod(0o700)
        self.base, self.worktree = self.scratch / "i", self.scratch / "w"
        self.base.mkdir(mode=0o700)
        self.worktree.mkdir()
        environment = {"PATH": "/usr/bin:/bin", "HOME": str(self.scratch), "LC_ALL": "C"}
        def git(*arguments):
            subprocess.run(["git", "-C", str(self.worktree), "-c", "user.name=Resource Fixture",
                            "-c", "user.email=resource@example.invalid", "-c", "commit.gpgsign=false", *arguments],
                           env=environment, check=True, stdout=subprocess.DEVNULL, stderr=subprocess.PIPE)
        git("init", "-q")
        (self.worktree / "fixture").write_text("synthetic resource declaration\n")
        git("add", "fixture")
        git("commit", "-qm", "resource fixture")
        self.instance_id = str(uuid.uuid4())
        self.manifest = prepare(self.base, self.instance_id, self.worktree, profile(), {})
        self.root = Path(self.manifest["root"])
        config = self.root / "herdr-home/.config/herdr/config.toml"
        os.utime(config, (time.time() - 3, time.time() - 3))
        fake = self.scratch / "fake-resource"
        fake.write_text("#!/bin/sh\nexit 71\n")
        fake.chmod(0o700)
        self.spec = dict(postgres_bin=str(fake), initdb_bin=str(fake), psql_bin=str(fake),
                         herdr_bin=str(fake), startup_timeout=20, stop_grace=5,
                         max_aux=resource_plan(child_environment(self.manifest, {}))[0], pg_pool=4, pg_reserve=1)

    def owner(self, **kwargs):
        return resources.ResourceOwner(self.manifest, self.spec, time.monotonic() + 40, **kwargs)

    def real_spec(self):
        result = dict(self.spec)
        for field in ["postgres_bin", "initdb_bin", "psql_bin", "herdr_bin"]:
            value = os.environ.get("ADK_TEST_" + field.upper())
            self.assertIsNotNone(value, "explicit installed binary required: " + field)
            path = Path(value)
            self.assertTrue(path.is_absolute() and path.is_file() and os.access(path, os.X_OK))
            result[field] = str(path)
        return result


class ResourceAuthorityTests(ResourceFixture):
    def test_postgres_server_capacity_covers_both_pools_and_dedicated_leases(self):
        fixture = ResourceFixture()
        self.addCleanup(fixture.doCleanups)
        commands, original = [], prepare

        def measured_prepare(*args):
            prefix = ["git", "-C", str(fixture.worktree)]
            commands.extend(call.args[0] for call in run.call_args_list if call.args[0][:3] == prefix)
            return original(*args)

        with mock.patch.object(subprocess, "run", wraps=subprocess.run) as run, \
                mock.patch(f"{__name__}.prepare", side_effect=measured_prepare):
            fixture.setUp()
        self.assertEqual(len(commands), 3)
        self.assertFalse(any("config" in command for command in commands))
        head = subprocess.check_output(
            ["git", "-C", str(fixture.worktree), "log", "-1", "--format=%H%n%an <%ae>"],
            env={"PATH": "/usr/bin:/bin", "HOME": str(fixture.scratch), "LC_ALL": "C"}, text=True)
        self.assertEqual(head.splitlines(), [fixture.manifest["head"], "Resource Fixture <resource@example.invalid>"])
        from scripts.dev_instance.config import build_config
        config=build_config(self.root,self.manifest['profile'],self.manifest['api']['port'],
                            self.manifest['postgres']['port'],self.root.name)
        from scripts.dev_instance import config as config_module
        method=getattr(config_module,'postgres_connections',None)
        self.assertTrue(callable(method),'server capacity must reflect native connection consumers')
        self.assertEqual(method(config,self.spec['pg_reserve']),14)
        captured=[]
        def spawn(kind,args,**kwargs):
            captured.append(args)
            raise ValueError('capture complete')
        owner=self.owner()
        with mock.patch.object(owner,'_run',return_value=''),mock.patch.object(owner,'_spawn',side_effect=spawn):
            with self.assertRaisesRegex(ValueError,'capture complete'):owner.start()
        self.assertEqual(int(captured[0][captured[0].index('-N')+1]),method(config,self.spec['pg_reserve']))

    def test_python_connection_formula_matches_the_native_source(self):
        import re
        from scripts.dev_instance import config as config_module
        method=getattr(config_module,'postgres_connections',None)
        self.assertTrue(callable(method))
        source=re.sub(r'/\*.*?\*/|//[^\n]*', '', RUST_POSTGRES_SOURCE, flags=re.S)
        def body(name):
            starts=list(re.finditer(r'\bfn\s+'+name+r'\s*\(',source))
            self.assertEqual(len(starts),1,'native function boundary changed: '+name)
            start=source.index('{',starts[0].end());depth=0
            for end in range(start,len(source)):
                depth += (source[end]=='{')-(source[end]=='}')
                if depth==0:return source[start+1:end]
            self.fail('unterminated native function: '+name)
        def expression(function):
            fields=re.findall(r'\bmax_connections\s*:\s*([^,]+),',function)
            self.assertEqual(len(fields),1,'native max_connections field boundary changed')
            return re.sub(r'\s+','',fields[0])
        startup=body('startup_pool_settings')
        floors=re.findall(r'\blet\s+steady_max\s*=\s*([^;]+);',startup)
        self.assertEqual(len(floors),1)
        floor=re.fullmatch(r'config\.database\.pool_max\.max\((\d+)\)',re.sub(r'\s+','',floors[0]))
        formula=re.fullmatch(r'steady_max\.saturating_mul\((\d+)\)\.div_ceil\((\d+)\)\.max\((\d+)\)',expression(startup))
        runtime_floor=re.fullmatch(r'config\.database\.pool_max\.max\((\d+)\)',expression(body('runtime_pool_settings')))
        self.assertIsNotNone(floor,'native warmup floor changed; update the capacity contract')
        self.assertIsNotNone(formula,'native warmup expression changed; update the capacity contract')
        self.assertIsNotNone(runtime_floor,'native runtime expression changed; update the capacity contract')
        lower=int(floor.group(1));mul,den,minimum=map(int,formula.groups())
        for pool in [1,2,3,4,7,15]:
            for cluster in [False,True]:
                config={'database':{'pool_max':pool},'discord':{'bots':{'claude':{},'codex':{}}},
                        'cluster':{'enabled':cluster,'role':'hub'}}
                steady=max(pool,lower)
                warmup=max((steady*mul+den-1)//den,minimum)
                expected=max(pool,int(runtime_floor.group(1)))+warmup+len(config['discord']['bots'])+int(cluster)+1
                self.assertEqual(method(config,1),expected,(pool,cluster))

    def test_native_capacity_contract_refuses_suffixes_and_commented_old_expressions(self):
        warmup = 'max_connections: steady_max.saturating_mul(3).div_ceil(2).max(2)'
        runtime = 'max_connections: config.database.pool_max.max(1)'
        variants = [RUST_POSTGRES_SOURCE.replace(warmup, warmup+'.saturating_add(2)', 1),
                    RUST_POSTGRES_SOURCE.replace(runtime, runtime+'.saturating_add(2)', 1),
                    RUST_POSTGRES_SOURCE.replace(warmup, '// '+warmup+'\n        max_connections: 99', 1)]
        module = sys.modules[self.__class__.__module__]
        for source in variants:
            with self.subTest(source=variants.index(source)), mock.patch.object(module, 'RUST_POSTGRES_SOURCE', source):
                with self.assertRaises(AssertionError):
                    self.test_python_connection_formula_matches_the_native_source()

    def test_ambient_database_or_foreign_binary_rejects_before_spawn(self):
        with mock.patch.object(subprocess, "Popen") as spawn:
            with self.assertRaises(InstanceError):
                self.owner(ambient={"DATABASE_URL": "postgresql://synthetic.invalid/foreign"}).start()
            self.spec["postgres_bin"] = "/synthetic/nonexistent/postgres"
            with self.assertRaises(InstanceError):
                self.owner().start()
        spawn.assert_not_called()

    def test_existing_data_is_rejected_before_keeper_takes_the_lock(self):
        from scripts.dev_instance import keeper
        marker = self.root / "postgres/data/foreign"
        marker.write_text("untouched")
        with mock.patch.object(keeper, "ResourceLock", side_effect=AssertionError("lock taken")) as lock:
            with self.assertRaisesRegex(InstanceError, "existing resources"):
                keeper.serve(mock.Mock(), self.manifest, self.spec, str(uuid.uuid4()))
        lock.assert_not_called()
        self.assertEqual(marker.read_text(), "untouched")

    def test_disk_pid_is_never_adopted_or_signalled(self):
        marker = self.root / "postgres/data/postmaster.pid"
        marker.write_text("424242\nforeign sentinel remains\n")
        original = marker.read_bytes()
        owner = self.owner()
        with mock.patch.object(subprocess, "Popen") as spawn, mock.patch.object(os, "kill") as signal:
            with self.assertRaises(InstanceError):
                owner.start()
            with self.assertRaises(resources.CleanupPending):
                owner.close(time.monotonic() + 1)
        spawn.assert_not_called()
        signal.assert_not_called()
        self.assertEqual(marker.read_bytes(), original)
        self.assertFalse(owner.witness()["known_resources_closed"])

    def test_expired_startup_budget_performs_no_spawn(self):
        owner = resources.ResourceOwner(self.manifest, self.spec, time.monotonic() - 1)
        with mock.patch.object(subprocess, "Popen") as spawn:
            with self.assertRaises(InstanceError):
                owner.start()
        spawn.assert_not_called()

    def test_instance_without_tmux_on_its_path_owns_no_tmux_server(self):
        with mock.patch("scripts.dev_instance.manifest.provider_runtime_path", return_value=str(self.scratch)):
            self.spec["max_aux"] = 2
            owner = self.owner()
            owner._start_tmux()
            self.assertEqual(owner.witness()["resources"], [])
            self.spec["max_aux"] = 3
            with self.assertRaisesRegex(InstanceError, "resource capacity"):
                self.owner()

    def test_unreaped_handle_is_retained_as_pending(self):
        owner = self.owner()
        child = mock.Mock()
        child.pid = 313131
        child.returncode = None
        child.poll.return_value = None
        child.wait.side_effect = subprocess.TimeoutExpired("owned fake", 0)
        owner.items.append(child)
        owner._kinds.append("postgres")
        with self.assertRaises(resources.CleanupPending) as raised:
            owner.close(time.monotonic() + 0.01)
        self.assertIs(raised.exception.owner, owner)
        self.assertIs(owner.items[0], child)
        child.kill.assert_not_called()
        self.assertFalse(owner.witness()["known_resources_closed"])




    def test_authority_peer_probe_error_holds_before_any_signal(self):
        import socket
        owner = self.owner()
        path = self.root / "postgres/socket/.s.PGSQL.25432"
        with socket.socket(socket.AF_UNIX) as listener:
            listener.bind(str(path))
            listener.listen(1)
            child = mock.Mock()
            child.pid, child.poll.return_value = 313131, None
            owner.items.append(child)
            owner._kinds.append("postgres")
            owner._startup = time.monotonic()+1
            with mock.patch.object(resources, "_peer_pid", side_effect=PermissionError("synthetic authority failure")):
                with self.assertRaises(PermissionError):
                    owner._listener(path, child)
            with self.assertRaises(resources.CleanupPending):
                owner.close(time.monotonic()+1)
            child.send_signal.assert_not_called()
            child.kill.assert_not_called()
            self.assertFalse(owner.witness()["known_resources_closed"])

    def test_keeper_lifeline_eof_is_visible_hold_not_uncaught_eof(self):
        import socket
        from scripts.dev_instance import keeper
        fixture = InstanceSupervisorTests(methodName="runTest")
        fixture.setUp()
        self.addCleanup(fixture.doCleanups)
        digest = fixture.binary_fixture()
        fake = str(fixture.binary)
        spec = dict(postgres_bin=fake, initdb_bin=fake, psql_bin=fake, herdr_bin=fake,
                    startup_timeout=.1, stop_grace=.1, max_aux=self.spec["max_aux"], pg_pool=4, pg_reserve=1)
        parent, peer = socket.socketpair()
        peer.close()
        process = mock.Mock()
        process.wait.return_value = 1
        clock = mock.Mock(monotonic=lambda: 10)
        with mock.patch.object(keeper, "launch", return_value=(process, parent)), \
                mock.patch.object(lifecycle, "time", clock), \
                mock.patch.object(lifecycle, "check_port"):
            with self.assertRaises(lifecycle.CleanupPending):
                fixture.supervise(digest, resources=spec, wall_timeout=1, stop_grace=.1)


class VerifiedSupervisorWiringTests(unittest.TestCase):
    def run_verified_stop(self, refused, sockets=None, bots=None):
        from scripts.dev_instance import identity, keeper
        manifest = {'root':'/synthetic/verified-instance', 'head':'a'*40}
        nonce, digest, observed = str(uuid.uuid4()), 'b'*64, []
        events = []
        child = mock.Mock()
        child.pid, child.returncode = 313131, None
        child.poll.side_effect = lambda: child.returncode
        def wait(**_kwargs):
            events.append('gateway-wait')
            if child.returncode is None: child.returncode = 0
            return child.returncode
        def terminate():
            events.append('owned-force-stop')
            child.returncode = -signal.SIGTERM
        child.wait.side_effect, child.terminate.side_effect = wait, terminate
        process, control, owner = mock.Mock(), mock.Mock(), mock.Mock()
        process.wait.return_value = 0
        owner.nonce, owner.fd = nonce, 31
        spawn = mock.Mock(return_value=child)
        def cooperative(*args):
            events.append('cooperative-stop')
            self.assertIs(args[2], child)
            if refused: raise identity.ControlRefused('synthetic control refusal')
            child.returncode = 0
            return {'gateway_wait_ack':True, 'exit_code':0}
        def acknowledge(*args):
            events.append('keeper-exit-ack')
            self.assertEqual(args[1]['exit'], child.returncode)
        ready = {'state':'RUNNING', 'sockets':sockets or {}}
        stop = {'action':'stop', 'nonce':nonce, 'deadline':10.5}
        closed = {'state':'STOPPED', 'known_resources_closed':True, 'live_ready':False}
        with mock.patch('scripts.dev_instance.lifecycle.resource_spec',
                        return_value=({'startup_timeout':1, 'stop_grace':1}, None)), \
                mock.patch.object(keeper, 'launch', return_value=(process, control)), \
                mock.patch.object(keeper, 'receive', side_effect=[ready, closed] if bots else [ready, stop, closed]), \
                mock.patch.object(keeper, 'send', side_effect=acknowledge) as send, \
                mock.patch.object(identity, 'wait_health', return_value={'live_ready':True}) as health, \
                mock.patch.object(identity, 'cooperative_stop', side_effect=cooperative) as cooperate, \
                mock.patch.object(lifecycle, 'publish_runtime', return_value=(171, 181)) as publication, \
                mock.patch.object(lifecycle, 'time', mock.Mock(monotonic=lambda: 10)), \
                mock.patch.object(lifecycle, '_verified_sigterm',
                                  return_value=contextlib.nullcontext(threading.Event())), \
                mock.patch.object(lifecycle.select, 'select', return_value=([control], [], [])):
            result = lifecycle._supervise_resources(manifest, {}, Path('/synthetic/agentdesk'), {}, owner,
                                                    20, 1, spawn, None,
                                                    verification=(32, digest, observed), bots=bots)
        spawn.assert_called_once()
        self.assertEqual(spawn.call_args.kwargs['pass_fds'], (31, 33, 32) if bots else (31, 32))
        health.assert_called_once()
        self.assertEqual(publication.call_count, 2)
        ready, ended = publication.call_args_list
        self.assertEqual(ready.args[:2], (Path(manifest['root']), 'runtime/instance-run.json'))
        self.assertEqual(ended.args[:2], ready.args[:2])
        self.assertTrue(ready.args[2]['live_ready'])
        self.assertFalse(ended.args[2]['live_ready'])
        self.assertEqual(ended.args[2], {**ready.args[2], 'live_ready':False})
        self.assertEqual(ended.kwargs['expected_identity'], (171, 181))
        self.assertEqual(ended.kwargs['live_sockets'], {})
        cooperate.assert_called_once_with(manifest, nonce, child, digest, observed, 11 if bots else stop['deadline'])
        send.assert_called_once()
        self.assertLess(events.index('cooperative-stop'), events.index('gateway-wait'))
        self.assertLess(events.index('gateway-wait'), events.index('keeper-exit-ack'))
        self.assertTrue(process.wait.called)
        control.close.assert_called_once()
        self.assertTrue(result['verified'])
        self.assertTrue(result['gateway_wait_ack'])
        self.assertFalse(result['live_ready'])
        return result, child

    def test_refused_cooperative_stop_is_hold_after_owned_force_cleanup(self):
        result, child = self.run_verified_stop(refused=True)
        self.assertEqual(result['status'], 'HOLD')
        self.assertTrue(result['forced_cleanup'])
        self.assertFalse(result['cooperative_stop'])
        child.terminate.assert_called_once()
        child.kill.assert_not_called()

    def test_acknowledged_cooperative_stop_is_stopped_without_force_cleanup(self):
        result, child = self.run_verified_stop(refused=False)
        self.assertEqual(result['status'], 'STOPPED')
        self.assertTrue(result['cooperative_stop'])
        self.assertFalse(result['forced_cleanup'])
        child.terminate.assert_not_called()
        child.kill.assert_not_called()

    def test_a_lost_bot_lease_stops_the_gateway_and_never_reports_a_clean_stop(self):
        result, child = self.run_verified_stop(False, bots=mock.Mock(fd=33, alive=lambda: False))
        self.assertEqual((result['status'], child.returncode), ('HOLD', 0))

    def test_ready_withdrawal_drops_removed_owned_socket_witness(self):
        with mock.patch.object(lifecycle.os, 'stat', side_effect=FileNotFoundError()):
            result, _ = self.run_verified_stop(False, {'/synthetic/closed-owned.sock':(17, 18)})
        self.assertEqual(result['status'], 'STOPPED')

    def test_ready_withdrawal_probe_error_is_hold(self):
        with mock.patch.object(lifecycle.os, 'stat', side_effect=PermissionError('synthetic socket probe error')):
            with self.assertRaises(lifecycle.CleanupPending):
                self.run_verified_stop(False, {'/synthetic/unknown-owned.sock':(17, 18)})

    def run_home_cycle(self, changed=False):
        import io
        from scripts.dev_instance import identity, keeper

        root = "/synthetic/owned"
        manifest = {"root":root, "profile":{"name":"agy-acp","features":{"preferred_node":"test-home"}},
                    "head":"a"*40, "config_path":root+"/config/agentdesk.yaml", "postgres":{"data_dir":root+"/postgres/data"}}
        lease = mock.Mock(fd=11, nonce=str(uuid.uuid4()))
        db = {"data_directory":root+"/postgres/data","peer_pid":7654,"database":"synthetic"}
        witness = {"state":"RUNNING","sockets":{},"postgres":db,"resources":[{"kind":"postgres","pid":7654,"state":"LIVE"}],"purpose":"gateway","root":root,"nonce":lease.nonce}
        children = [mock.Mock(pid=n, returncode=None) for n in (21,22,23)]
        for child in children:
            child.poll.side_effect = lambda c=child: c.returncode
            child.wait.side_effect = lambda c=child, **kw: c.returncode
        frames = [(20,"agy-standby"),(21,"agy-home"),(21,"agy-standby"),(21,"agy-home"),(22,"agy-home")]
        stream = io.StringIO()
        threads = []
        def select_frame(*args):
            if not frames:
                return [control], [], []
            pid, action = frames.pop(0)
            stream.seek(0); stream.truncate()
            stream.write(json.dumps(dict(root=root,nonce=lease.nonce,pid=pid,action=action))+"\n"); stream.seek(0)
            threads[0]()
            return [], [], []
        def thread(*, target, daemon):
            threads.append(target)
            return mock.Mock()
        def stop(m,n,c,*args,**kw):
            c.returncode = 0
        def spawn(*args, **kw):
            calls.append(kw["env"]["AGENTDESK_CONFIG"])
            index = len(calls)-1
            if index:
                self.assertEqual(children[index-1].returncode, 0)
            return children[index]
        calls, control, process = [], mock.Mock(), mock.Mock()
        process.wait.return_value = 0
        with (
            mock.patch.object(lifecycle,"resource_spec",return_value=({"stop_grace":1,"startup_timeout":1},None)),
            mock.patch.object(keeper,"launch",return_value=(process,control)) as launch,
            mock.patch.object(keeper,"request",return_value=({**witness,"postgres":{**db,"peer_pid":999}} if changed else witness)),
            mock.patch.object(keeper,"receive",side_effect=[witness,{"action":"stop","nonce":lease.nonce,"deadline":10.5},
                                                             {"state":"STOPPED","known_resources_closed":True}]),
            mock.patch.object(keeper,"send"),
            mock.patch.object(identity,"cooperative_stop",side_effect=stop),
            mock.patch.object(identity,"wait_health",side_effect=lambda m,n,pid,*a,**k:dict(pid=pid,nonce=n)),
            mock.patch.object(lifecycle,"publish_runtime",return_value=(1,2)),
            mock.patch.object(lifecycle,"validate",return_value=manifest),
            mock.patch.object(lifecycle,"time",mock.Mock(monotonic=lambda:10)),
            mock.patch.object(lifecycle,"_verified_sigterm",return_value=contextlib.nullcontext(threading.Event())),
            mock.patch.object(lifecycle.threading,"Thread",side_effect=thread),
            mock.patch.object(lifecycle.select,"select",side_effect=select_frame),
        ):
            def supervise():
                return lifecycle._supervise_resources(manifest,{},Path("/synthetic/bin"),{"AGENTDESK_CONFIG":manifest["config_path"]},
                                                     lease,20,1,spawn,stream,verification=(3,"c"*64,[]))
            if changed:
                with self.assertRaisesRegex(lifecycle._VerificationRefused,"lost its owned database"):
                    supervise()
            else:
                self.assertEqual(supervise()["restarts"],2)
        launch.assert_called_once()
        return calls

    def test_home_cycle_reaps_each_gateway_but_keeps_one_owned_database(self):
        home = "/synthetic/owned/config/agentdesk.yaml"
        self.assertEqual(self.run_home_cycle(),[home,"/synthetic/owned/config/standby.yaml",home])

    def test_home_cycle_does_not_start_standby_on_changed_database(self):
        self.assertEqual(self.run_home_cycle(changed=True),["/synthetic/owned/config/agentdesk.yaml"])

    def test_opt_in_planned_restart_keeps_the_keeper_and_requires_exact_turn_after_old_exit(self):
        import io
        from scripts.dev_instance import identity, keeper, agy_acp_evidence
        manifest = {"root": "/synthetic/verified-agy", "head": "a"*40, "profile": {"name": "agy-acp"}}
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        tmux = Path(directory.name).resolve() / "tmux"
        tmux.touch(mode=0o700)
        spec = dict(postgres_bin=str(tmux), initdb_bin=str(tmux), psql_bin=str(tmux), herdr_bin=str(tmux),
                    startup_timeout=1, stop_grace=1, max_aux=3, pg_pool=4, pg_reserve=1)
        proof = {"id": 14, "nonce": str(uuid.uuid4()), "execution": str(uuid.uuid4())}
        lease = mock.Mock(nonce=str(uuid.uuid4()), fd=31)
        frame = {"root": manifest["root"], "nonce": lease.nonce, "pid": 9014, "turn": proof,
                 "action": "agy-acp-restart"}
        for enabled, valid_pid, custody, restarted in (
                (True, True, True, 1), (True, True, False, 1), (False, True, True, 0), (True, False, True, 0)):
            with self.subTest(enabled=enabled, valid_pid=valid_pid, custody=custody):
                journal = []
                old, new = mock.Mock(pid=9014, returncode=None), mock.Mock(pid=9015, returncode=None)
                for child in (old, new):
                    child.poll.side_effect = lambda process=child: process.returncode
                    child.wait.side_effect = lambda process=child, **kwargs: process.returncode
                stream = io.StringIO(json.dumps(frame if valid_pid else {**frame, "pid": 9013}) + "\n")
                spawn = mock.Mock(side_effect=lambda *a, **k: (journal.append("spawn"), old if old.returncode is None else new)[1])
                process, control = mock.Mock(), mock.Mock()
                process.wait.return_value = 0
                def cooperative(_manifest, _nonce, child, _digest, _observed, _end, **options):
                    self.assertEqual(options, {"prepare_restart": True} if child is old and restarted else {})
                    journal.append(f"reaped:{child.pid}")
                    child.returncode = 0

                def pending(*_, after_stop=False):
                    self.assertEqual(after_stop, old.returncode is not None)
                    if not after_stop:
                        return True
                    journal.append("custody-after-reap")
                    return custody

                def on_thread(*, target, daemon):
                    return mock.Mock(start=target)

                with (
                    mock.patch.object(keeper, "launch", return_value=(process, control)) as keep,
                    mock.patch.object(keeper, "receive", side_effect=[
                        {"state":"RUNNING", "sockets":{}},
                        {"action":"stop", "nonce":lease.nonce, "deadline":10.5},
                        {"state":"STOPPED", "known_resources_closed":True, "live_ready":False}]),
                    mock.patch.object(keeper, "send") as keeper_ack,
                    mock.patch.object(keeper, "request") as external_request,
                    mock.patch.object(agy_acp_evidence, "pending", side_effect=pending),
                    mock.patch.object(identity, "cooperative_stop", side_effect=cooperative),
                    mock.patch.object(identity, "wait_health", side_effect=lambda _m, _n, pid, *_a, **_k:
                                      {"live_ready":True, "pid":pid}),
                    mock.patch.object(lifecycle, "publish_runtime", return_value=(17, 18)) as publish,
                    mock.patch.object(lifecycle, "time", mock.Mock(monotonic=lambda: 10)),
                    mock.patch.object(lifecycle, "_verified_sigterm", return_value=contextlib.nullcontext(threading.Event())),
                    mock.patch.object(lifecycle.threading, "Thread", side_effect=on_thread),
                    mock.patch.object(lifecycle.select, "select", side_effect=[([], [], []), ([control], [], [])]),
                ):
                    result = lifecycle._supervise_resources(manifest, spec, Path("/synthetic/bin"), {"PATH": directory.name}, lease, 20, 1,
                         spawn, stream, verification=(32, "c"*64, []), agy_acp_restart_once=enabled)
                self.assertEqual((result["status"], result["restarts"], spawn.call_count), ("STOPPED", restarted, 1 + restarted))
                keep.assert_called_once()
                keeper_ack.assert_called_once()
                external_request.assert_not_called()
                if restarted:
                    self.assertEqual(journal, ["spawn", "reaped:9014", "custody-after-reap", "spawn", "reaped:9015"])
                    published = publish.call_args_list[1]
                    self.assertEqual(published.args[2]["restarted_from"], 9014)
                    self.assertEqual(published.args[2]["restart_custody"], proof if custody else None)
                    self.assertEqual(published.kwargs["expected_identity"], (17, 18))
                else:
                    self.assertEqual(journal, ["spawn", "reaped:9014"])


if __name__ == "__main__":
    unittest.main()

RUST_POSTGRES_SOURCE = (Path(__file__).resolve().parents[1] / 'src/db/postgres.rs').read_text()
