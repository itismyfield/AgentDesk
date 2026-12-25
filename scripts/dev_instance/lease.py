"""Close-only kernel leases: one fixed file per channel seat and one per channel, shared across hosts."""

import contextlib
import errno
import fcntl
import hashlib
import json
import os
from pathlib import Path
import re
import shlex
import socket
import stat
import subprocess
import sys
import time
import uuid

from .files import InstanceError, _open_dir, instance_root, read_regular_text

LEASE_NAME = ".gateway.lease"
LEASE_ENV = "AGENTDESK_TEST_LEASE"
HOST_ENV = "AGENTDESK_TEST_LEASE_HOST"
HOST_FILE = ".lease-host"
SHARED_POOL = "~/.adk/dev/instances"
HOLDER_READY_S = 20
SECOND_SEAT_FREE_BYTES = 8 << 30
MEMORY_INFO = Path("/proc/meminfo")
HOLDER = """
import fcntl, os, select, sys, time
pool = os.path.expanduser(sys.argv[1])
os.makedirs(pool, mode=0o700, exist_ok=True)
def opened(name):
    return os.open(os.path.join(pool, name), os.O_RDWR | os.O_CREAT | os.O_NOFOLLOW, 0o600)
try:
    for name in sys.argv[2].split(","):
        fcntl.flock(opened(name), fcntl.LOCK_EX | fcntl.LOCK_NB)
except BlockingIOError:
    os.write(1, b"BUSY\\n")
    sys.exit()
os.write(1, b"HELD\\n")
ready = lambda seconds: select.select([0], [], [], seconds)[0]
while True:
    if not ready(15):
        os.write(1, b".")
        continue
    request = os.read(0, 1)
    if not request:
        break
    if request != b"S":
        continue
    starts = [opened(name) for name in sys.argv[3].split(",")]
    for start in starts:
        fcntl.flock(start, fcntl.LOCK_EX)
    last = max(float(os.pread(start, 32, 0) or 0) for start in starts)
    if ready(min(5, max(0, last + 5 - time.time()))):
        break
    os.write(1, b"S")
    ready(5)
    for start in starts:
        os.pwrite(start, b"%.6f" % time.time(), 0)
        os.close(start)
"""


def seat_key(channels):
    return "" if sys.platform == "darwin" else hashlib.sha256(",".join(sorted(channels)).encode()).hexdigest()[:16]


def seat_file(name, channels):
    stem, kind = name.rsplit(".", 1)
    key = seat_key(channels)
    return f"{stem}.seat-{key}.{kind}" if key else name


class LeaseBusy(InstanceError):
    def __init__(self, number):
        super().__init__("instance pool is busy")
        self.errno = number


def _private_file(metadata):
    return (stat.S_ISREG(metadata.st_mode) and stat.S_IMODE(metadata.st_mode) == 0o600
            and metadata.st_uid == os.geteuid() and metadata.st_nlink == 1)


class LeaseHandle:
    def __init__(self, root, instance_id, name, parent_fd, fd):
        self.root, self.instance_id, self.name = root, instance_id, name
        self.parent_fd, self.fd = parent_fd, fd
        self.parent_identity = os.fstat(parent_fd)
        self.identity = os.fstat(fd)
        self.nonce = str(uuid.uuid4())
        self.held = False

    def witness(self):
        return {"schema_version": 1, "fd": self.fd, "device": self.identity.st_dev,
                "inode": self.identity.st_ino, "instance_id": self.instance_id,
                "root": str(self.root), "nonce": self.nonce}

    def _verify_path(self):
        if self.fd is None or self.parent_fd is None:
            raise InstanceError("lease is closed")
        parent = os.stat(self.root.parent, follow_symlinks=False)
        descriptor = os.fstat(self.fd)
        leaf = os.stat(self.name, dir_fd=self.parent_fd, follow_symlinks=False)
        if (not stat.S_ISDIR(parent.st_mode) or stat.S_IMODE(parent.st_mode) != 0o700
                or parent.st_uid != os.geteuid()
                or (parent.st_dev, parent.st_ino) != (self.parent_identity.st_dev, self.parent_identity.st_ino)
                or not _private_file(descriptor) or not _private_file(leaf)
                or (descriptor.st_dev, descriptor.st_ino) != (self.identity.st_dev, self.identity.st_ino)
                or (leaf.st_dev, leaf.st_ino) != (self.identity.st_dev, self.identity.st_ino)):
            raise InstanceError("fixed lease identity changed")

    def verify(self):
        self._verify_path()
        if not self.held or os.pread(self.fd, 4097, 0) != self._record():
            raise InstanceError("lease witness changed")

    def _record(self):
        return (json.dumps(self.witness(), sort_keys=True, separators=(",", ":")) + "\n").encode()

    def lock(self):
        self._verify_path()
        try:
            fcntl.flock(self.fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError as error:
            raise LeaseBusy(error.errno) from None
        self._verify_path()
        record = self._record()
        if len(record) > 4096:
            raise InstanceError("lease witness is too large")
        os.ftruncate(self.fd, 0)
        written = os.pwrite(self.fd, record, 0)
        if written != len(record):
            raise InstanceError("lease witness publication is incomplete")
        os.fsync(self.fd)
        self.held = True
        self.verify()
        return self

    def close(self):
        fd, parent_fd = self.fd, self.parent_fd
        self.fd = self.parent_fd = None
        try:
            if fd is not None:
                os.close(fd)
        finally:
            if parent_fd is not None:
                os.close(parent_fd)

    def __enter__(self):
        self.verify()
        return self

    def __exit__(self, *_error):
        self.close()


def open_candidate(root, instance_id, channels):
    root, name = Path(root), seat_file(LEASE_NAME, channels)
    if root != instance_root(root.parent, instance_id):
        raise InstanceError("lease instance root mismatch")
    parent_fd = _open_dir(root.parent)
    fd = None
    try:
        parent = os.fstat(parent_fd)
        if stat.S_IMODE(parent.st_mode) != 0o700 or parent.st_uid != os.geteuid():
            raise InstanceError("instance pool must be private")
        fd = os.open(name, os.O_RDWR | os.O_CREAT | os.O_NOFOLLOW | os.O_NONBLOCK,
                     0o600, dir_fd=parent_fd)
        if fd < 3 or not _private_file(os.fstat(fd)):
            raise InstanceError("invalid fixed lease file")
        handle = LeaseHandle(root, instance_id, name, parent_fd, fd)
        handle._verify_path()
        return handle
    except BaseException:
        if fd is not None:
            os.close(fd)
        os.close(parent_fd)
        raise


def acquire(root, instance_id, channels):
    handle = open_candidate(root, instance_id, channels)
    try:
        return handle.lock()
    except BaseException:
        handle.close()
        raise


def _held(path):
    with open(path, "rb") as other:
        try:
            fcntl.flock(other, fcntl.LOCK_SH | fcntl.LOCK_NB)
        except BlockingIOError:
            return True
    return False


def holds_seat(pool, instance_id):
    for name in os.listdir(pool):
        if re.fullmatch(r"\.gateway(\.seat-[0-9a-f]{16})?\.lease", name):
            path = Path(pool) / name
            try:
                owner = json.loads(path.read_bytes())["instance_id"]
            except (ValueError, KeyError, TypeError):
                owner = instance_id
            if owner == instance_id and _held(path):
                return True
    return False


def admit_memory(owner):
    if not sys.platform.startswith("linux"):
        return
    available = re.search(r"^MemAvailable:\s+(\d+) kB$", MEMORY_INFO.read_text(), re.M)
    if available and int(available[1]) << 10 > SECOND_SEAT_FREE_BYTES:
        return
    for path in owner.root.parent.glob(".gateway.seat-*.lease"):
        if path.name != owner.name and _held(path):
            raise LeaseBusy(errno.ENOMEM)


def lease_host(pool, ambient):
    host = ambient.get(HOST_ENV)
    if not host:
        try:
            host = read_regular_text(Path(pool) / HOST_FILE).strip()
        except FileNotFoundError:
            return None
    if not re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9._@-]*", host):
        raise InstanceError("test bot lease host is invalid")
    return host


class BotLease:
    def __init__(self, link, holder):
        self.link, self.holder, self.fd = link, holder, link.fileno()

    def alive(self):
        try:
            while self.link.recv(4096):
                pass
        except BlockingIOError:
            return True
        except OSError:
            pass
        return False

    def staggered(self, spawn, deadline):
        def start(*args, **kwargs):
            self.link.settimeout(max(.01, min(HOLDER_READY_S, deadline - time.monotonic())))
            try:
                self.link.sendall(b"S")
                while (answer := self.link.recv(1)) == b".":
                    pass
            except OSError:
                answer = b""
            self.link.setblocking(False)
            if answer != b"S":
                raise InstanceError("test bot start was not granted")
            child = spawn(*args, **kwargs)
            with contextlib.suppress(OSError):
                self.link.sendall(b"D")
            return child
        return start

    def close(self):
        self.link.close()
        try:
            self.holder.wait(timeout=5)
        except subprocess.TimeoutExpired:
            pass

    def __enter__(self):
        return self

    def __exit__(self, *_error):
        self.close()


def acquire_bots(pool, bots, channels, ambient):
    names = (",".join(f".gateway.channel-{channel}.lease" for channel in sorted(channels)),
             ",".join(f".gateway.bot-{bot}.start" for bot in sorted(id for role, id in bots.items() if role != "driver")))
    host = lease_host(pool, ambient)
    if host is None:
        command = [sys.executable, "-I", "-c", HOLDER, str(pool), *names]
    else:
        command = ["ssh", "-T", "-o", "BatchMode=yes", "-o", "ConnectTimeout=10", "-o", "ControlPath=none",
                   "-o", "ServerAliveInterval=15", host,
                   shlex.join(["python3", "-I", "-c", HOLDER, SHARED_POOL, *names])]
    link, remote = socket.socketpair()
    with remote:
        try:
            holder = subprocess.Popen(command, stdin=remote, stdout=remote, stderr=subprocess.DEVNULL,
                                      start_new_session=True)
        except BaseException:
            link.close()
            raise
    lease = BotLease(link, holder)
    try:
        link.settimeout(HOLDER_READY_S)
        answer = b""
        while not answer.endswith(b"\n") and len(answer) < 64 and (byte := link.recv(1)):
            answer += byte
        if answer == b"BUSY\n":
            raise LeaseBusy(errno.EWOULDBLOCK)
        if answer != b"HELD\n":
            raise InstanceError("test bot lease host is unavailable")
        link.setblocking(False)
        return lease
    except TimeoutError:
        lease.close()
        raise InstanceError("test bot lease host did not answer") from None
    except BaseException:
        lease.close()
        raise
