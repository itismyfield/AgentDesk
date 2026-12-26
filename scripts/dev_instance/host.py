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

from . import lifecycle
from .files import InstanceError, _open_parent, hc_socket, safe_absolute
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


def hc_endpoint(manifest):
    return manifest["hosts"]["herdr"] | {"socket": str(hc_socket(Path(manifest["root"])))}


def launchd_executable(pid):
    path = ctypes.create_string_buffer(4096)
    if ctypes.CDLL("/usr/lib/libproc.dylib").proc_pidpath(pid, path, len(path)) > 0:
        return Path(os.fsdecode(path.value))
    return None


def process_start(pid):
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


def stop_hc(root, daemon, deadline, child=None):
    if deadline is None:
        deadline = time.monotonic() + 5
    if hc_request(hc_socket(root), daemon, "server.stop", {}, deadline).get("stopped") is not True:
        raise InstanceError("hc shutdown not confirmed")
    if child is not None and child.pid == daemon["pid"]:
        child.wait(timeout=max(0, deadline - time.monotonic()))
    else:
        lifecycle.wait_gone(daemon["pid"], deadline)


class HcOwner:
    def __init__(self, root, child, identity, record):
        self.root = root
        self.child = child
        self.identity = identity
        self.record = record
        self.pid = record["daemon"]["pid"]

    def poll(self):
        if self.pid != self.child.pid and lifecycle._pid_alive(self.pid):
            return None
        return self.child.poll()

    def close(self, deadline=None):
        with _owner_lock(self.root):
            if read_json(self.root / OWNER_FILE) != self.record:
                raise InstanceError("daemon receipt changed; cleanup refused")
            if self.poll() is not None:
                return
            if self.identity(self.pid) != self.record["daemon"]["start_identity"]:
                raise InstanceError("daemon identity changed; cleanup refused")
            stop_hc(self.root, self.record["daemon"], deadline, self.child)


def start_hc(base, instance_id, binary, ambient, *, spawn,
             identity=process_start, deadline=None, live_sockets=None):
    manifest = validate(base, instance_id, ambient, check_ports=False, live_sockets=live_sockets)
    root = Path(manifest["root"])
    declared = hc_endpoint(manifest)
    binary = safe_absolute(binary)
    if not binary.is_file() or not os.access(binary, os.X_OK):
        raise InstanceError("explicit hc binary unavailable")
    home = Path(declared["home"])
    environment = child_environment(manifest, ambient)
    environment.update({
        "XDG_STATE_HOME": str(home / "state"), "XDG_DATA_HOME": str(home / "data"),
        "XDG_CACHE_HOME": str(home / "cache"), "XDG_RUNTIME_DIR": str(root / "runtime/herdr"),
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
        child, pid = spawn([str(binary), "serve"], env=environment, cwd=str(home),
                           stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL,
                           stderr=subprocess.DEVNULL, close_fds=True, start_new_session=True)
        try:
            daemon = {"pid": pid, "start_identity": identity(pid)}
        except BaseException:
            lifecycle._stop_child(child, 5, deadline)
            raise
        record = {
            "schema_version": 1, "instance_id": instance_id, "endpoint": declared,
            "binary_sha256": binary_hash, "daemon": daemon,
        }
        owner = HcOwner(root, child, identity, record)
        if owner.poll() is not None:
            raise InstanceError("owned hc exited before receipt publication")
        try:
            _publish_owner(root, record)
        except BaseException:
            stop_hc(root, daemon, deadline, child)
            raise
    return owner
