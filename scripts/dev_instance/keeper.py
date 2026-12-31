"""Keep original resource handles; uncertain ownership remains a visible HOLD."""

from contextlib import suppress
import fcntl
import json
import math
import os
from pathlib import Path
import select
import socket
import stat
import subprocess
import sys
import time

from .files import InstanceError, _open_dir, instance_root, read_regular_text
from .lease import seat_file

LOCK_NAME = ".resources.lease"
MARKER_NAME = ".resources.owner"
OWNER_FILE = "runtime/resources-owner.json"
SOCKET_FILE = "runtime/keeper.sock"
MAX_WALL_SECONDS = {"gateway": 5400, "measure": 600}


def _identity(metadata):
    return metadata.st_dev, metadata.st_ino


def _private(metadata):
    return (stat.S_ISREG(metadata.st_mode) and stat.S_IMODE(metadata.st_mode) == 0o600
            and metadata.st_uid == os.geteuid() and metadata.st_nlink == 1)


class ResourceLock:
    def __init__(self, root, nonce, channels, *, retired=False):
        self.lock_name, self.marker_name = (seat_file(name, channels) for name in (LOCK_NAME, MARKER_NAME))
        self.root = instance_root(Path(root).parent, Path(root).name)
        self.parent = _open_dir(self.root.parent)
        self.fd = self.marker = None
        self.finished = False
        try:
            metadata = os.fstat(self.parent)
            if stat.S_IMODE(metadata.st_mode) != 0o700 or metadata.st_uid != os.geteuid():
                raise InstanceError("resource pool must be private")
            self.parent_identity = _identity(metadata)
            self.fd = os.open(self.lock_name, os.O_RDWR | os.O_CREAT | os.O_NOFOLLOW | os.O_NONBLOCK,
                              0o600, dir_fd=self.parent)
            if not _private(os.fstat(self.fd)):
                raise InstanceError("invalid fixed resource lock")
            self.lock_identity = _identity(os.fstat(self.fd))
            fcntl.flock(self.fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
            self.verify()
            flags = os.O_RDONLY | os.O_NONBLOCK if retired else os.O_RDWR | os.O_CREAT | os.O_EXCL
            self.marker = os.open(self.marker_name, flags | os.O_NOFOLLOW, 0o600, dir_fd=self.parent)
            self.marker_identity = _identity(os.fstat(self.marker))
            self.record = json.dumps({"root": str(self.root), "nonce": nonce}).encode()
            if retired:
                return
            if os.write(self.marker, self.record) != len(self.record):
                raise InstanceError("resource marker publication incomplete")
            os.fsync(self.marker)
            os.fsync(self.parent)
        except OSError:
            self.close()
            raise InstanceError("resource authority unavailable; HOLD") from None
        except BaseException:
            self.close()
            raise

    def verify(self):
        parent = os.stat(self.root.parent, follow_symlinks=False)
        leaf = os.stat(self.lock_name, dir_fd=self.parent, follow_symlinks=False)
        if (_identity(parent) != self.parent_identity or not stat.S_ISDIR(parent.st_mode)
                or stat.S_IMODE(parent.st_mode) != 0o700 or parent.st_uid != os.geteuid()
                or not _private(leaf) or _identity(leaf) != self.lock_identity):
            raise InstanceError("fixed resource lock changed")

    def verify_marker(self):
        self.verify()
        leaf = os.stat(self.marker_name, dir_fd=self.parent, follow_symlinks=False)
        if (not _private(leaf) or _identity(leaf) != self.marker_identity
                or os.pread(self.marker, 4097, 0) != self.record):
            raise InstanceError("resource marker changed; cleanup held")

    def finish(self):
        if self.finished:
            return
        self.verify_marker()
        os.unlink(self.marker_name, dir_fd=self.parent)
        self.finished = True
        os.fsync(self.parent)

    def close(self):
        for key in ("marker", "fd", "parent"):
            descriptor = getattr(self, key, None)
            setattr(self, key, None)
            if descriptor is not None:
                os.close(descriptor)


def send(channel, value):
    channel.sendall(json.dumps(value, separators=(",", ":")).encode() + b"\n")


def receive(channel):
    packet = bytearray()
    deadline = time.monotonic() + (channel.gettimeout() or 5)
    while len(packet) <= 32768:
        remaining = deadline-time.monotonic()
        if remaining <= 0:
            raise TimeoutError("keeper frame deadline expired")
        channel.settimeout(remaining)
        byte = channel.recv(1)
        if not byte:
            raise EOFError("keeper lifeline closed")
        if byte == b"\n":
            value = json.loads(packet)
            if not isinstance(value, dict):
                raise InstanceError("invalid keeper frame")
            return value
        packet.extend(byte)
    raise InstanceError("keeper frame too large")


def valid_request(value, root, nonce):
    return (isinstance(value, dict) and set(value) == {"root", "nonce", "action"}
            and value["root"] == str(root) and value["nonce"] == nonce
            and isinstance(value["action"], str) and value["action"] in {"down", "reap", "witness", "restart"})


def launch(manifest, spec, nonce, purpose="gateway"):
    parent, child = socket.socketpair()
    root = Path(manifest["root"])
    environment = {"PATH": "/usr/bin:/bin", "HOME": str(root / "home"),
                   "TMPDIR": str(root / "tmp"), "LANG": "C.UTF-8", "LC_ALL": "C.UTF-8"}
    try:
        parent.settimeout(spec["startup_timeout"] + spec["stop_grace"])
        send(parent, {"manifest": manifest, "spec": spec, "nonce": nonce, "purpose": purpose})
        process = subprocess.Popen([sys.executable, "-E", "-s", "-m", __name__, str(child.fileno())],
            cwd=str(Path(__file__).resolve().parents[2]), env=environment, close_fds=True,
            pass_fds=(child.fileno(),), stdin=subprocess.DEVNULL, start_new_session=purpose == "measure",
            stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        return process, parent
    except BaseException:
        parent.close()
        raise
    finally:
        child.close()


def request(root, nonce, action="down", timeout=30):
    root = instance_root(Path(root).parent, Path(root).name)
    record = json.loads(read_regular_text(root / OWNER_FILE))
    frame = {"root": str(root), "nonce": nonce, "action": action}
    if not valid_request(frame, root, record.get("nonce")):
        raise InstanceError("keeper request identity mismatch")
    path = root / SOCKET_FILE
    metadata = path.lstat()
    if (not stat.S_ISSOCK(metadata.st_mode) or metadata.st_uid != os.geteuid()
            or list(_identity(metadata)) != record.get("sockets", {}).get(str(path))):
        raise InstanceError("keeper endpoint changed")
    with socket.socket(socket.AF_UNIX) as channel:
        channel.settimeout(timeout)
        channel.connect(str(path))
        send(channel, frame)
        return receive(channel)


def _gateway_run(root):
    run = json.loads(read_regular_text(root / "runtime/instance-run.json", private=True))
    if (type(run) is not dict or run.get("instance_id") != root.name or run.get("verified") is not True
            or not isinstance(run.get("nonce"), str) or not run["nonce"]
            or any(type(run.get(key)) is not int or run[key] <= 1 for key in ("pid", "supervisor_pid"))):
        raise InstanceError("invalid Gateway runtime identity")
    return run


def restart(root):
    previous = _gateway_run(root)
    if previous.get("live_ready") is not True:
        raise InstanceError("Gateway is not ready for restart")
    deadline = time.monotonic() + 180
    reply = request(root, previous["nonce"], "restart")
    if reply.get("state") != "ACCEPTED" or reply.get("old_pid") != previous["pid"]:
        raise InstanceError("Gateway restart was refused")
    while time.monotonic() < deadline:
        try:
            current = _gateway_run(root)
        except json.JSONDecodeError:
            pass
        else:
            if any(current[key] != previous[key] for key in ("nonce", "supervisor_pid")):
                raise InstanceError("Gateway supervisor changed during restart")
            if current.get("live_ready") is True and current["pid"] != previous["pid"]:
                return {"status": "RESTARTED", "old_pid": previous["pid"], "new_pid": current["pid"]}
            if current.get("live_ready") is False and not (root / SOCKET_FILE).exists():
                raise InstanceError("Gateway stopped during restart")
        time.sleep(min(.1, max(0, deadline-time.monotonic())))
    raise InstanceError("Gateway restart timed out")


def serve(lifeline, manifest, spec, nonce, purpose="gateway"):
    from .files import _open_parent, publish_runtime
    from .manifest import child_environment, resource_spec, validate
    from .profile import same_json
    from .resources import ResourceOwner, existing_resources
    root = Path(manifest["root"])
    spec = resource_spec(spec, child_environment(manifest, {}))
    if validate(root.parent, root.name, {}, check_ports=True) != manifest or existing_resources(manifest):
        raise InstanceError("existing resources or changed declaration cannot be adopted")
    if purpose not in MAX_WALL_SECONDS:
        raise InstanceError("invalid keeper purpose")
    probe = None
    lock = ResourceLock(root, nonce, manifest["profile"]["channels"])
    listener, owner, endpoint_parent = socket.socket(socket.AF_UNIX), None, None
    endpoint_identity, publication = None, None
    state, gateway_done, waiter = "STARTING", False, None
    stop_end = restart_pid = None

    def publish():
        nonlocal publication
        value = {"root": str(root), "nonce": nonce, "state": state, "live_ready": False,
                 "keeper_pid": os.getpid(), "gateway_exit_confirmed": gateway_done,
                 "purpose": purpose, "probe": probe, **owner.witness()}
        publication = publish_runtime(root, OWNER_FILE, value, expected_identity=publication,
                                      live_sockets={path: tuple(identity) for path, identity in value["sockets"].items()})
        return value

    def request_stop(deadline):
        if not lifeline or gateway_done:
            return False
        send(lifeline, {"action": "stop", "nonce": nonce, "deadline": deadline})
        return True

    def cleanup():
        nonlocal state
        try:
            owner.close(stop_end or time.monotonic() + spec["stop_grace"])
            state = "STOPPED" if gateway_done or probe is not None else "HOLD"
            return True
        except (InstanceError, OSError):
            state = "HOLD"
            return False

    def finalize():
        nonlocal endpoint_identity
        if endpoint_identity is not None:
            leaf = SOCKET_FILE.rsplit("/", 1)[1]
            metadata = os.stat(leaf, dir_fd=endpoint_parent, follow_symlinks=False)
            if (not stat.S_ISSOCK(metadata.st_mode) or metadata.st_uid != os.geteuid()
                    or _identity(metadata) != endpoint_identity):
                raise InstanceError("keeper endpoint changed; finalization held")
            os.unlink(leaf, dir_fd=endpoint_parent)
            endpoint_identity = None
        listener.close()
        lock.finish()

    try:
        endpoint_parent, name = _open_parent(root, SOCKET_FILE)
        os.fchdir(endpoint_parent)
        listener.bind(name)
        os.chmod(name, 0o600, dir_fd=endpoint_parent, follow_symlinks=False)
        endpoint_identity = _identity(os.stat(name, dir_fd=endpoint_parent, follow_symlinks=False))
        listener.listen(4)
        live = {str(root / SOCKET_FILE): endpoint_identity}
        owner = ResourceOwner(manifest, spec, time.monotonic() + spec["startup_timeout"],
                              live_sockets=live, disposable_pg=purpose == "measure")
        try:
            owner.start()
            state = "RUNNING"
        except (InstanceError, OSError, subprocess.SubprocessError):
            if purpose == "measure":
                probe = "not_started"
            if cleanup():
                finalize()
                result = publish()
                send(lifeline, result)
                return
        send(lifeline, publish())
        lifeline.settimeout(spec["stop_grace"])
        end = time.monotonic() + MAX_WALL_SECONDS[purpose]
        while True:
            ready, _, _ = select.select([listener, *([lifeline] if lifeline else [])], [], [], max(0, end-time.monotonic()))
            if not ready:
                state = "HOLD"
                end = time.monotonic() + spec["stop_grace"]
                request_stop(stop_end or end)
                continue
            if lifeline in ready:
                try:
                    message = receive(lifeline)
                    if message.get("nonce") != nonce:
                        raise InstanceError("lifeline nonce mismatch")
                    candidate = message.get("deadline")
                    if (type(candidate) not in (int, float) or not math.isfinite(candidate)
                            or candidate > time.monotonic()+spec["stop_grace"]):
                        raise InstanceError("invalid stop deadline")
                    if (purpose == "gateway" and set(message) == {"nonce", "exit", "deadline"}
                            and type(message["exit"]) is int):
                        gateway_done = True
                    elif (purpose == "measure" and set(message) == {"nonce", "probe_exit", "deadline"}
                          and (message["probe_exit"] is None or type(message["probe_exit"]) is int)):
                        probe = "not_started" if message["probe_exit"] is None else "reaped"
                    else:
                        raise InstanceError("invalid child acknowledgement")
                    stop_end = candidate
                except (EOFError, ValueError, OSError):
                    lifeline.close()
                    lifeline = None
                    stop_end = None
            else:
                channel, _ = listener.accept()
                channel.settimeout(spec["stop_grace"])
                try:
                    frame = receive(channel)
                    if not valid_request(frame, root, nonce) or waiter:
                        raise InstanceError("foreign or concurrent keeper request")
                    if frame["action"] == "witness":
                        if purpose == "measure":
                            lock.verify_marker()
                        send(channel, publish())
                        channel.close()
                        continue
                    if frame["action"] == "restart":
                        if purpose != "gateway" or not lifeline or state != "RUNNING" or stop_end is not None:
                            raise InstanceError("Gateway restart unavailable")
                        run = _gateway_run(root)
                        if run["nonce"] != nonce or run.get("live_ready") is not True or run["pid"] == restart_pid:
                            raise InstanceError("Gateway restart unavailable")
                        sockets = {path: tuple(identity) for path, identity in owner.witness()["sockets"].items()}
                        if not same_json(validate(root.parent, root.name, {}, check_ports=False,
                                                  live_sockets=sockets), manifest):
                            raise InstanceError("Gateway restart declaration changed")
                        send(lifeline, {"action": "restart", "nonce": nonce,
                                        "deadline": time.monotonic()+spec["stop_grace"]})
                        restart_pid = run["pid"]
                        send(channel, {"state": "ACCEPTED", "old_pid": restart_pid})
                        channel.close()
                        continue
                    if purpose == "measure" and lifeline:
                        raise InstanceError("measurement belongs to its supervisor")
                    stop_end = time.monotonic()+spec["stop_grace"]
                    requested = request_stop(stop_end)
                    waiter = channel
                    if requested:
                        continue
                except (ValueError, OSError, EOFError):
                    with channel, suppress(OSError):
                        send(channel, {"state": "HOLD", "live_ready": False})
                    continue
            complete = cleanup()
            if complete:
                finalize()
            result = publish()
            if waiter:
                with waiter, suppress(OSError):
                    send(waiter, result)
                waiter = None
            if complete:
                if lifeline:
                    with suppress(OSError):
                        send(lifeline, result)
                return
    except BaseException:
        if owner is None:
            finalize()  # No resource constructor has returned, so no child was spawned.
        else:
            complete = cleanup()
            state = "HOLD"
            try:
                result = publish()
                if lifeline:
                    send(lifeline, result)
            except (OSError, ValueError):
                pass
            while not complete:
                # Preserve sole handles and the crash marker while cleanup is uncertain.
                time.sleep(.1)
                complete = cleanup()
            finalize()
        raise
    finally:
        if waiter:
            waiter.close()
        listener.close()
        if endpoint_parent is not None:
            os.close(endpoint_parent)
        lock.close()


if __name__ == "__main__":
    with socket.socket(fileno=int(sys.argv[1])) as lifeline:
        try:
            packet = receive(lifeline)
            serve(lifeline, packet["manifest"], packet["spec"], packet["nonce"], packet["purpose"])
        except (InstanceError, OSError, ValueError, KeyError):
            send(lifeline, {"state": "HOLD", "live_ready": False})
