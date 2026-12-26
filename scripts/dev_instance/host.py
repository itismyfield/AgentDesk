"""Manual dedicated hc ownership; no discovery or adoption of another daemon."""

import ctypes
from contextlib import contextmanager
import fcntl
import hashlib
import json
import os
from pathlib import Path
import socket
import stat
import struct
import subprocess
import sys
import time

from .files import InstanceError, _open_parent, safe_absolute
from .manifest import child_environment, read_json, validate

OWNER_FILE = "runtime/hc-owner.json"
OWNER_LOCK = "runtime/hc-owner.lock"


@contextmanager
def _owner_lock(root):
    parent, name = _open_parent(root, OWNER_LOCK)
    descriptor = None
    try:
        descriptor = os.open(name, os.O_RDWR | os.O_CREAT | os.O_NOFOLLOW | os.O_NONBLOCK,
                             0o600, dir_fd=parent)
        meta = os.fstat(descriptor)
        if not stat.S_ISREG(meta.st_mode) or meta.st_nlink != 1 or meta.st_uid != os.geteuid():
            raise InstanceError("invalid hc owner lock")
        os.fchmod(descriptor, 0o600)
        try:
            fcntl.flock(descriptor, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError:
            raise InstanceError("hc owner is busy") from None
        yield
    finally:
        if descriptor is not None:
            os.close(descriptor)
        os.close(parent)


def _publish_owner(root, record):
    parent, name = _open_parent(root, OWNER_FILE)
    descriptor = None
    try:
        descriptor = os.open(name, os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW,
                             0o600, dir_fd=parent)
        os.fchmod(descriptor, 0o600)
        with os.fdopen(descriptor, "w", closefd=False) as output:
            json.dump(record, output, sort_keys=True)
            output.flush()
            os.fsync(descriptor)
        os.fsync(parent)
    finally:
        if descriptor is not None:
            os.close(descriptor)
        os.close(parent)


class HcCleanupPending(InstanceError):
    def __init__(self, child):
        super().__init__("owned daemon cleanup pending")
        self.child = child


def _stop_owned(child, deadline=None):
    remaining = lambda: 5 if deadline is None else max(0, deadline - time.monotonic())
    if child.poll() is not None:
        return
    child.terminate()
    try:
        child.wait(timeout=remaining())
    except subprocess.TimeoutExpired:
        child.kill()
        try:
            child.wait(timeout=remaining())
        except subprocess.TimeoutExpired:
            raise HcCleanupPending(child) from None


def process_start(pid):
    """Read only the child PID returned by this wrapper's spawn handle."""
    if sys.platform == "darwin":
        buffer = ctypes.create_string_buffer(136)
        libproc = ctypes.CDLL("/usr/lib/libproc.dylib", use_errno=True)
        size = libproc.proc_pidinfo(pid, 3, 0, buffer, len(buffer))
        if size != len(buffer):
            raise InstanceError("owned daemon start identity unavailable")
        seconds = int.from_bytes(buffer.raw[120:128], sys.byteorder)
        micros = int.from_bytes(buffer.raw[128:136], sys.byteorder)
        identity = {"platform": "darwin", "seconds": seconds, "micros": micros}
        if seconds and micros < 1_000_000:
            return identity
    elif sys.platform.startswith("linux"):
        fields = Path(f"/proc/{pid}/stat").read_text().rsplit(")", 1)[1].split()
        ticks = int(fields[19])
        if ticks:
            return {"platform": "linux", "ticks": ticks}
    raise InstanceError("owned daemon start identity unavailable")


def _peer_pid(stream):
    if sys.platform == "darwin":
        return struct.unpack("i", stream.getsockopt(0, 2, 4))[0]
    if sys.platform.startswith("linux"):
        return struct.unpack("3i", stream.getsockopt(socket.SOL_SOCKET, socket.SO_PEERCRED, 12))[0]
    raise InstanceError("owned socket peer identity unavailable")


def hc_request(path, daemon, method, params, deadline):
    with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as stream:
        stream.settimeout(max(.001, min(2, deadline - time.monotonic())))
        stream.connect(str(safe_absolute(path)))
        pid = _peer_pid(stream)
        if daemon != {"pid": pid, "start_identity": process_start(pid)}:
            raise InstanceError("hc socket owner changed")
        query = dict(jsonrpc="2.0", id=1, method=method, params=params)
        stream.sendall((json.dumps(query) + "\n").encode())
        with stream.makefile("rb") as reader:
            line = reader.readline(2 * 1024 * 1024)
    try:
        reply = json.loads(line)
    except ValueError as error:
        raise InstanceError("invalid hc response") from error
    if (not line.endswith(b"\n") or not isinstance(reply, dict) or reply.get("id") != 1
            or "error" in reply or not isinstance(reply.get("result"), dict)):
        raise InstanceError("invalid hc response")
    return reply["result"]


def stop_hc(path, daemon, deadline):
    if hc_request(path, daemon, "server.stop", {}, deadline).get("stopped") is not True:
        raise InstanceError("hc shutdown not confirmed")


class HcOwner:
    """Keep the original child handle; a receipt alone never authorizes a signal."""

    def __init__(self, manifest, child, identity, record):
        self.manifest = manifest
        self.child = child
        self.identity = identity
        self.record = record

    def close(self, deadline=None):
        root = Path(self.manifest["root"])
        with _owner_lock(root):
            if read_json(root / OWNER_FILE) != self.record:
                raise InstanceError("daemon receipt changed; cleanup refused")
            if self.child.poll() is not None:
                return
            if self.identity(self.child.pid) != self.record["daemon"]["start_identity"]:
                raise InstanceError("daemon identity changed; cleanup refused")
            if deadline is None:
                deadline = time.monotonic() + 5
            stop_hc(self.record["endpoint"]["socket"], self.record["daemon"], deadline)
            self.child.wait(timeout=max(0, deadline - time.monotonic()))


def start_hc(base, instance_id, binary, ambient, *, spawn=subprocess.Popen,
             identity=process_start, deadline=None, live_sockets=None):
    manifest = validate(base, instance_id, ambient, check_ports=False, live_sockets=live_sockets)
    root = Path(manifest["root"])
    declared = manifest["hosts"]["herdr"]
    binary = safe_absolute(binary)
    if not binary.is_file() or not os.access(binary, os.X_OK):
        raise InstanceError("explicit hc binary unavailable")
    home = Path(declared["home"])
    environment = child_environment(manifest, ambient)
    environment.update({
        "XDG_STATE_HOME": str(home / "state"), "XDG_DATA_HOME": str(home / "data"),
        "XDG_CACHE_HOME": str(home / "cache"), "XDG_RUNTIME_DIR": str(Path(declared["socket"]).parent),
        "HC_SOCKET": declared["socket"],
        "SHELL": "/bin/sh", "TERM": "xterm-256color",
    })
    binary_hash = hashlib.sha256(binary.read_bytes()).hexdigest()
    with _owner_lock(root):
        for path in (root / OWNER_FILE, Path(declared["socket"])):
            if path.exists() or path.is_symlink():
                raise InstanceError("existing hc resource cannot be adopted")
        if deadline is not None and time.monotonic() >= deadline:
            raise InstanceError("hc startup deadline expired")
        child = spawn([str(binary), "serve"], env=environment, cwd=str(home),
                      stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL,
                      stderr=subprocess.DEVNULL, close_fds=True, start_new_session=True)
        try:
            record = {
                "schema_version": 1, "instance_id": instance_id, "endpoint": declared,
                "binary_sha256": binary_hash,
                "daemon": {"pid": child.pid, "start_identity": identity(child.pid)},
            }
            if child.poll() is not None:
                raise InstanceError("owned hc exited before receipt publication")
            _publish_owner(root, record)
        except BaseException:
            # Only this spawn handle is available; a disk PID never authorizes cleanup.
            if child.poll() is None:
                _stop_owned(child, deadline)
            raise
    return HcOwner(manifest, child, identity, record)
