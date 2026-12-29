"""Supervise bounded test instances and reclaim their recorded, scoped orphan."""

import hashlib
from contextlib import ExitStack, contextmanager, suppress
import json
import math
import threading
import os
from pathlib import Path
import re
import select
import shutil
import signal
import socket
import subprocess
import sys
import time

from .files import InstanceError, _open_parent, open_attempt_text, safe_absolute, publish_runtime, instance_root, read_regular_text
from . import discord_rest, identity, keeper
from .lease import LEASE_ENV, LeaseBusy, acquire, acquire_bots, admit_memory, open_candidate
from .manifest import API_PORTS, PG_PORTS, check_port, child_environment, read_json, resource_spec, validate, worktree_identity
from .profile import same_json

MAX_STOP_GRACE_SECONDS = 30
STDERR_LIMIT = 256 * 1024


@contextmanager
def _gateway_stderr(root, nonce, tail):
    with open_attempt_text(root, f"logs/gateway-{nonce}.stderr.log") as log:
        os.fchmod(log.fileno(), 0o600)
        reader, writer = socket.socketpair()
        with reader, writer:
            def capture():
                while chunk := reader.recv(65536):
                    tail.extend(chunk)
                    if len(tail) >= 2 * STDERR_LIMIT:
                        del tail[:-STDERR_LIMIT]
                    with suppress(OSError):
                        if log.buffer.tell() + len(chunk) > STDERR_LIMIT:
                            log.buffer.seek(0)
                            log.buffer.truncate()
                        log.buffer.write(chunk)
                        log.buffer.flush()
                if len(tail) >= STDERR_LIMIT:
                    with suppress(OSError):
                        log.buffer.seek(0)
                        log.buffer.write(tail[-STDERR_LIMIT:])
                        log.buffer.flush()

            worker = threading.Thread(target=capture)
            worker.start()
            try:
                yield writer
            finally:
                try:
                    writer.shutdown(socket.SHUT_WR)
                except OSError:
                    writer.close()
                    with suppress(OSError):
                        reader.shutdown(socket.SHUT_RD)
                finally:
                    worker.join()


class CleanupPending(InstanceError):
    def __init__(self, child):
        super().__init__("owned child cleanup pending")
        self.child = child


class _VerificationRefused(Exception):
    pass


class _RestartCancelled(Exception):
    pass


@contextmanager
def _verified_sigterm(enabled):
    stopped = threading.Event()
    previous = None
    if enabled:
        if threading.current_thread() is not threading.main_thread():
            raise InstanceError('verified supervisor requires its original main thread')
        def requested(signum, frame):
            if not stopped.is_set():
                stopped.received_at = time.monotonic()
                stopped.set()
        previous = signal.signal(signal.SIGTERM, requested)
    try:
        yield stopped
    finally:
        if enabled:
            signal.signal(signal.SIGTERM, previous)


def _bounds(wall_timeout, stop_grace, max_gateway, purpose):
    valid = lambda value: type(value) in (int, float) and math.isfinite(value) and value > 0
    if (type(max_gateway) is not int or max_gateway != 1 or not valid(wall_timeout)
            or not valid(stop_grace) or wall_timeout > keeper.MAX_WALL_SECONDS[purpose]
            or stop_grace > min(wall_timeout, MAX_STOP_GRACE_SECONDS)):
        raise InstanceError("unsupported lifecycle resource bounds")


def _stop_child(child, grace, deadline=None):
    # This function receives only this supervisor's sole, unreaped Popen handle.
    if child.poll() is not None:
        return
    remaining = lambda: grace if deadline is None else max(0, deadline-time.monotonic())
    child.terminate()
    try:
        child.wait(timeout=remaining())
    except subprocess.TimeoutExpired:
        child.kill()
        try:
            child.wait(timeout=remaining())
        except subprocess.TimeoutExpired:
            raise CleanupPending(child) from None


def _pid_alive(pid):
    try:
        os.kill(pid, 0)
        return True
    except ProcessLookupError:
        return False
    except OSError:
        raise CleanupPending(None) from None


def wait_gone(pid, deadline):
    if type(pid) is not int or pid <= 1 or pid == os.getpid():
        raise CleanupPending(None)
    while _pid_alive(pid):
        if time.monotonic() >= deadline:
            raise CleanupPending(None)
        time.sleep(.02)


def _process_root(pid):
    try:
        if sys.platform.startswith('linux'):
            return os.readlink(f'/proc/{pid}/cwd')
        if sys.platform == 'darwin':
            result = subprocess.run(['/usr/sbin/lsof', '-a', '-p', str(pid), '-d', 'cwd', '-Fn'],
                                    capture_output=True, text=True, timeout=3)
            paths = [line[1:] for line in result.stdout.splitlines() if line.startswith('n')]
            if result.returncode == 0 and len(paths) == 1:
                return paths[0]
    except (OSError, subprocess.TimeoutExpired):
        pass
    raise CleanupPending(None)


def cleanup_orphan(manifest, record, grace):
    """Only a recorded instance PID whose cwd is its private root can be signalled."""
    if (type(record) is not dict or record.get('instance_id') != manifest['instance_id']
            or any(type(record.get(field)) is not int or record[field] <= 1 for field in ('pid', 'supervisor_pid'))
            or not isinstance(record.get('nonce'), str) or not record['nonce']
            or type(grace) not in (int, float) or not math.isfinite(grace) or not 0 < grace <= MAX_STOP_GRACE_SECONDS):
        raise InstanceError('recorded orphan identity is invalid')
    if _pid_alive(record['supervisor_pid']):
        raise InstanceError('a live supervisor cannot be treated as an orphan')
    terminate_owned_pid(manifest['root'], record['pid'], grace)


def terminate_owned_pid(root, pid, grace, signals=(signal.SIGTERM, signal.SIGKILL)):
    if type(pid) is not int or pid <= 1 or pid == os.getpid():
        raise CleanupPending(None)
    if not _pid_alive(pid):
        return
    if not Path(_process_root(pid)).is_relative_to(root):
        raise InstanceError('recorded PID belongs to a different instance')
    for requested in signals:
        try:
            os.kill(pid, requested)
        except ProcessLookupError:
            return
        except OSError:
            raise CleanupPending(None) from None
        end = time.monotonic() + grace
        while _pid_alive(pid):
            if time.monotonic() >= end:
                break
            time.sleep(min(.02, max(0, end-time.monotonic())))
        else:
            return
    raise CleanupPending(None)


def _acquire_instance(manifest, grace):
    root = Path(manifest['root'])
    seat = root, manifest['instance_id'], manifest['profile']['channels']
    try:
        return acquire(*seat)
    except LeaseBusy as busy:
        try:
            candidate = open_candidate(*seat)
            try:
                previous = json.loads(os.pread(candidate.fd, 4097, 0))
            finally:
                candidate.close()
            old_root = instance_root(root.parent, previous['instance_id'])
            old_manifest = json.loads(read_regular_text(old_root/'manifest.json'))
            record = json.loads(read_regular_text(old_root/'runtime/instance-run.json'))
            if (previous['root'] != str(old_root) or old_manifest['root'] != str(old_root)
                    or old_manifest['instance_id'] != previous['instance_id']
                    or old_manifest['worktree'] != manifest['worktree'] or record['nonce'] != previous['nonce']):
                raise busy
            cleanup_orphan(old_manifest, record, grace)
        except CleanupPending:
            raise
        except (InstanceError, KeyError, TypeError, ValueError, OSError):
            raise busy from None
        return acquire(*seat)


class _PrefixedControl:
    def __init__(self, prefix, stream):
        self.prefix, self.stream = prefix, stream

    def readline(self, limit=-1):
        prefix, self.prefix = self.prefix, ''
        return prefix if prefix.endswith('\n') else prefix+self.stream.readline(
            limit if limit < 0 else max(0, limit-len(prefix)))


def initial_frame(stream):
    """Only a complete pre-filled typed frame opts in; legacy stdin never waits."""
    try:
        descriptor = stream.fileno()
    except (AttributeError, OSError, ValueError):
        return None, stream
    data = bytearray()
    while len(data) <= 4096 and select.select([descriptor], [], [], 0)[0]:
        byte = os.read(descriptor, 1)
        if not byte:
            break
        data.extend(byte)
        if byte == b'\n':
            break
    if len(data) > 4096:
        raise InstanceError('initial control frame exceeds its bound')
    text = data.decode('utf-8')
    if text.endswith('\n'):
        try:
            frame = json.loads(text)
        except ValueError:
            frame = None
        if type(frame) is dict and frame.get('kind') == 'admission':
            identity.parse_admission(frame)
            return frame, stream
        if type(frame) is dict and frame.get('kind') == 'orphan-control':
            raise InstanceError('cooperative orphan control is not available')
    return None, _PrefixedControl(text, stream) if text else stream


def _runnable_image(root, binary, source, digest, held):
    """Run a group- or other-writable build output (umask 0002) from an owned 0755 copy."""
    if not os.fstat(source.fileno()).st_mode & 0o022:
        return binary, source
    parent, leaf = _open_parent(root, 'runtime/agentdesk', private=True)
    try:
        try:
            os.unlink(leaf, dir_fd=parent)
        except FileNotFoundError:
            pass
        source.seek(0)
        flags = os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW
        with os.fdopen(os.open(leaf, flags, 0o700, dir_fd=parent), 'wb') as target:
            shutil.copyfileobj(source, target, 1 << 20)
            os.fchmod(target.fileno(), 0o755)
            target.flush()
            os.fsync(target.fileno())
        copy = held.enter_context(os.fdopen(os.open(leaf, os.O_RDONLY | os.O_NOFOLLOW, dir_fd=parent), 'rb'))
    finally:
        os.close(parent)
    if hashlib.file_digest(copy, 'sha256').hexdigest() != digest:
        raise InstanceError('owned executable copy differs from the build artifact')
    return root / 'runtime/agentdesk', copy


def supervise(base, instance_id, ambient, *, binary_sha256, head, wall_timeout,
              stop_grace, max_gateway=1, spawn=subprocess.Popen, resources=None, control_stream=None,
              measurement=None):
    _bounds(wall_timeout, stop_grace, max_gateway, "measure" if measurement is not None else "gateway")
    started = time.monotonic()
    manifest = validate(base, instance_id, ambient, check_ports=False)
    if measurement is not None:
        root = Path(manifest["root"])
        host_dirs = {Path(h["socket"]).parent.name for h in manifest["hosts"].values()}
        if (resources is None or control_stream is not None
                or {"claude_login", "codex_login"}.intersection(manifest) or any((root / "credential").iterdir())
                or {item.name for item in (root / "runtime").iterdir()} != host_dirs):
            raise InstanceError("measurement requires fresh dedicated resources")
    if "codex_login" in manifest and resources is None:
        raise InstanceError('a Codex login requires owned runtime resources')
    if "claude_login" in manifest and resources is None:
        raise InstanceError('a Claude login requires owned runtime resources')
    admission, control_stream = initial_frame(control_stream)
    if admission is not None and resources is None:
        raise InstanceError('verified admission requires owned runtime resources')
    if (not isinstance(head, str) or manifest["head"] != head
            or not isinstance(binary_sha256, str) or not re.fullmatch(r"[0-9a-f]{64}", binary_sha256)):
        raise InstanceError("explicit lifecycle source identity mismatch")
    binary = safe_absolute(Path(manifest["worktree"]) / "target/debug/agentdesk")
    if not binary.is_file() or not os.access(binary, os.X_OK):
        raise InstanceError("declared lane binary is unavailable")
    descriptor = os.open(binary, os.O_RDONLY | os.O_NOFOLLOW)
    with os.fdopen(descriptor, "rb") as source:
        if hashlib.file_digest(source, "sha256").hexdigest() != binary_sha256:
            raise InstanceError("declared lane binary SHA mismatch")
        if measurement is not None:
            from scripts import release_source
            proof = read_json(release_source.sidecar(binary))
            if not same_json(proof, release_source.measurement_record(head, binary_sha256)):
                raise InstanceError("measurement build source mismatch")
        root = Path(manifest["root"])
        observed = identity.probe(root, admission, started+wall_timeout,
                                  declared_roles=manifest["profile"]["bots"]) if admission is not None else None
        environment = child_environment(manifest, ambient)
        channels = manifest["profile"]["channels"]
        authority = (acquire(root, instance_id, channels) if measurement is not None
                     else _acquire_instance(manifest, stop_grace))
        with authority as owner, ExitStack() as held:
            admit_memory(owner)
            short_limit = keeper.MAX_WALL_SECONDS["measure"]
            bots = (held.enter_context(acquire_bots(root.parent, manifest["profile"]["bots"], channels, ambient,
                                                    long_run=wall_timeout > short_limit))
                    if measurement is None else None)
            if bots is not None and bots.shortened:
                wall_timeout = short_limit
                print(f"다른 자리에서 장시간 시험 중입니다. 합치기 전 검증을 위해 이번 기동을 {short_limit}초로 제한합니다.",
                      file=sys.stderr, flush=True)
            if bots is not None and resources is None:
                spawn = bots.staggered(spawn, started + wall_timeout)
            check_port(manifest["api"]["port"], API_PORTS)
            check_port(manifest["postgres"]["port"], PG_PORTS)
            owner.verify()
            if worktree_identity(manifest["worktree"]) != head:
                raise InstanceError("lifecycle source HEAD changed")
            binary, source = _runnable_image(root, binary, source, binary_sha256, held)
            remaining = wall_timeout - (time.monotonic() - started)
            if remaining <= 0:
                raise InstanceError("lifecycle startup budget exhausted")
            environment[LEASE_ENV] = json.dumps(owner.witness(), sort_keys=True, separators=(",", ":"))
            verification = None
            if observed is not None:
                run = identity.run_payload(manifest, source, binary_sha256, observed)
                environment[identity.RUN_ENV] = json.dumps(run, separators=(",", ":"))
                verification = (source.fileno(), binary_sha256, observed)
            stderr = None
            tail = bytearray()
            if measurement is None:
                logs = held.enter_context(ExitStack())
                start = spawn

                def spawn(*args, **kwargs):
                    nonlocal stderr
                    if stderr is None:
                        stderr = logs.enter_context(_gateway_stderr(root, owner.nonce, tail))
                    return start(*args, stderr=stderr, **kwargs)
            if resources is not None:
                result = {}
                try:
                    result = _supervise_resources(manifest, resources, binary, environment, owner,
                                                  started + wall_timeout, stop_grace, spawn, control_stream,
                                                  verification, (measurement, source) if measurement is not None else None,
                                                  bots=bots)
                    if stderr is not None:
                        result["gateway_stderr"] = True
                    return result
                except _VerificationRefused as error:
                    logs.close()
                    refused = InstanceError(f"runtime witness verification refused: {error}" if str(error)
                                            else "runtime witness verification refused")
                    refused.gateway_log_tail = identity.gateway_log_tail(root, observed, tail)
                    raise refused from None
                finally:
                    if observed is not None and result.get("status") != "STOPPED":
                        discord_rest.archive_created_threads(manifest, observed)
            child = spawn([str(binary), "dcserver"], cwd=str(root), env=environment,
                          stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL,
                          close_fds=True, pass_fds=(owner.fd, bots.fd))
            status = "STOPPED"
            try:
                owner.verify()
                remaining = max(0, wall_timeout - (time.monotonic() - started))
                child.wait(timeout=remaining)
            except subprocess.TimeoutExpired:
                status = "TIMEOUT"
                _stop_child(child, stop_grace)
            except BaseException:
                _stop_child(child, stop_grace)
                raise
            if status == "STOPPED" and child.returncode != 0:
                status = "FAILED"
            return {"status": status, "live_ready": False, "instance_id": instance_id,
                    "head": head, "binary_sha256": binary_sha256, "child_pid": child.pid,
                    "child_exit": child.returncode, "nonce": owner.nonce,
                    "max_gateway": 1, "restarts": 0, "gateway_stderr": True}


def _retire_ack(root, verified):
    try:
        parent, name = _open_parent(root, identity.CONTROL_ACK, private=True)
        try:
            current = os.stat(name, dir_fd=parent, follow_symlinks=False)
            if (not os.path.samestat(current, verified) or current.st_ctime_ns != verified.st_ctime_ns
                    or current.st_nlink != 1):
                raise identity.ControlRefused("verified stop acknowledgement changed")
            os.unlink(name, dir_fd=parent)
        finally:
            os.close(parent)
    except (InstanceError, OSError):
        raise identity.ControlRefused("cannot retire verified stop acknowledgement") from None


def _supervise_resources(manifest, specification, binary, environment, lease, deadline, grace, spawn, control_stream,
                         verification=None, measurement=None, *, bots=None):
    specification, _ = resource_spec(specification, environment)
    if specification["stop_grace"] != grace or specification["startup_timeout"] > deadline-time.monotonic():
        raise InstanceError("resource bounds exceed supervisor admission")
    purpose = "measure" if measurement is not None else "gateway"
    process, control = keeper.launch(manifest, specification, lease.nonce, purpose)
    child, requested, timed_out, stop_end = None, False, False, None
    cooperative, forced, signal_forwarded = False, False, False
    signal_scope, stop_requested = ExitStack(), None
    forward_failed = threading.Event()
    signal_deadline = None
    publication, run_record, runtime_sockets = None, None, None
    restarts = 0

    def command():
        frame = keeper.receive(control)
        end = frame.get("deadline")
        if (set(frame) != {"action", "nonce", "deadline"} or frame["action"] not in ("stop", "restart")
                or frame["nonce"] != lease.nonce or type(end) not in (int, float)
                or not math.isfinite(end) or end > time.monotonic()+grace
                or (frame["action"] == "restart" and verification is None)):
            raise InstanceError("keeper control authority changed")
        return frame["action"], end

    def check_restart():
        nonlocal stop_end, timed_out, forced
        if select.select([control], [], [], 0)[0]:
            action, stop_end = command()
            if action != "stop":
                raise InstanceError("unexpected concurrent Gateway restart")
        elif stop_requested.is_set():
            stop_end = stop_requested.received_at + grace
        elif time.monotonic() >= deadline:
            timed_out = True
        elif bots is not None and not bots.alive():
            forced = True
        else:
            return
        raise _RestartCancelled

    def stop_gateway(end, restarting=False):
        nonlocal cooperative, forced
        if verification is not None:
            try:
                args = manifest, lease.nonce, child, verification[1], verification[2], end
                if restarting:
                    _retire_ack(Path(manifest["root"]), identity.cooperative_stop(*args, restarting=True))
                else:
                    identity.cooperative_stop(*args)
                cooperative = True
                return
            except identity.ControlRefused:
                forced = True
        # A failed private control keeps its attribution even after known-own cleanup.
        _stop_child(child, grace, end)

    def launch_gateway():
        if child is not None:
            check_restart()
        lease.verify()
        if time.monotonic() >= deadline:
            raise InstanceError("resource startup exhausted wall budget")
        options = {}
        if verification is not None and sys.platform.startswith("linux"):
            options["executable"] = f"/proc/self/fd/{verification[0]}"
        return spawn([str(binary), "dcserver"], cwd=manifest["root"], env=environment,
                     stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL,
                     close_fds=True, pass_fds=(lease.fd,) + ((bots.fd,) if bots else ()) + ((verification[0],) if verification else ()),
                     **options)

    launch = bots.staggered(launch_gateway, deadline) if bots else launch_gateway

    def start_gateway(ready=None):
        nonlocal child, publication, run_record, runtime_sockets, stop_requested, cooperative, restarts
        def alive():
            if ready is None:
                check_restart()
            return child.poll() is None

        child = launch()
        if ready is None:
            restarts += 1
        cooperative = False
        if verification is not None:
            try:
                witness = identity.wait_health(manifest, lease.nonce, child.pid, verification[1],
                                               verification[2], deadline, alive=alive)
                if ready is None:
                    check_restart()
                    ready = keeper.request(manifest["root"], lease.nonce, "witness", timeout=grace)
                    check_restart()
                    if (ready.get("state") != "RUNNING" or ready.get("root") != manifest["root"]
                            or ready.get("nonce") != lease.nonce or ready.get("purpose") != "gateway"):
                        raise InstanceError("Gateway resource witness changed")
                if time.monotonic() >= deadline:
                    raise InstanceError('verification exhausted startup budget')
                # Startup keeps its default signal behavior; intercept only after verification.
                if stop_requested is None:
                    stop_requested = signal_scope.enter_context(_verified_sigterm(True))
                run_record = {**witness, 'verified': True, 'supervisor_pid': os.getpid()}
                runtime_sockets = {path: tuple(value) for path, value in ready['sockets'].items()}
                publication = publish_runtime(Path(manifest['root']), 'runtime/instance-run.json',
                                              run_record, expected_identity=publication,
                                              live_sockets=runtime_sockets)
            except (InstanceError, OSError) as error:
                raise _VerificationRefused(str(error)) from None

    def request_signal_stop():
        try:
            keeper.request(manifest['root'], lease.nonce, 'down', timeout=grace+1)
        except (EOFError, OSError, ValueError):
            forward_failed.set()
    try:
        ready = keeper.receive(control)
        if measurement is None and ready.get("state") != "RUNNING":
            return {**ready, "status": "HOLD", "live_ready": False,
                    "max_gateway": 1, "restarts": 0}
        if measurement is not None:
            if ready.get("state") not in ("RUNNING", "STOPPED"):
                raise CleanupPending(process)
            from .state_copy import Measurement
            args, image = measurement
            run = Measurement(args, image, manifest, binary, environment, specification, lease, deadline, spawn)
            return run.execute(process, control, ready)
        start_gateway(ready)
        if control_stream is not None:
            def controls():
                try:
                    for line in iter(lambda: control_stream.readline(32770), ""):
                        frame = json.loads(line)
                        if len(line) > 32769:
                            return
                        if keeper.valid_request(frame, Path(manifest["root"]), lease.nonce):
                            keeper.request(manifest["root"], lease.nonce, frame["action"], timeout=grace+1)
                except (EOFError, OSError, ValueError):
                    return
            threading.Thread(target=controls, daemon=True).start()
        while child.poll() is None:
            if stop_requested is not None and stop_requested.is_set() and not signal_forwarded:
                signal_forwarded = True
                signal_deadline = stop_requested.received_at + grace
                threading.Thread(target=request_signal_stop, daemon=True).start()
            if signal_forwarded and (forward_failed.is_set() or time.monotonic() >= signal_deadline):
                requested, forced = True, True
                stop_end = time.monotonic() + grace
                _stop_child(child, grace, stop_end)
                break
            if bots is not None and not bots.alive():
                requested, forced = True, True
                stop_end = time.monotonic() + grace
                stop_gateway(stop_end)
                break
            remaining = deadline-time.monotonic()
            if remaining <= 0:
                requested, timed_out = True, True
                stop_end = time.monotonic() + grace
                stop_gateway(stop_end)
                break
            if select.select([control], [], [], min(remaining, .05))[0]:
                action, end = command()
                if action == "restart":
                    if child.poll() is not None:
                        break
                    stop_gateway(end, restarting=True)
                    if forced:
                        stop_end = end
                        break
                    try:
                        check_restart()
                        start_gateway()
                    except _RestartCancelled:
                        requested = True
                        stop_end = stop_end or time.monotonic()+grace
                        if child.poll() is None:
                            stop_gateway(stop_end)
                        break
                    continue
                requested = True
                stop_end = end
                if signal_deadline is not None:
                    stop_end = min(stop_end, signal_deadline)
                stop_gateway(stop_end)
                break
        stop_end = stop_end or time.monotonic()+grace
        keeper.send(control, {"nonce": lease.nonce, "exit": child.wait(timeout=max(0, stop_end-time.monotonic())),
                              "deadline": stop_end})
        control.settimeout(grace + 1)
        result = keeper.receive(control)
        if result.get("state") != "STOPPED" or not result.get("known_resources_closed"):
            raise CleanupPending(process)
        if process.wait(timeout=grace) != 0:
            raise CleanupPending(process)
        return {**result, "status": "HOLD" if forced else "TIMEOUT" if timed_out else
                "STOPPED" if requested or child.returncode == 0 else "FAILED",
                "child_pid": child.pid, "child_exit": child.returncode,
                "max_gateway": 1, "restarts": restarts, "head": manifest["head"],
                **({"verified": True, "cooperative_stop": cooperative, "forced_cleanup": forced,
                    "gateway_wait_ack": child.returncode is not None} if verification else {})}
    except (EOFError, OSError, ValueError) as error:
        if child is not None:
            _stop_child(child, grace, stop_end or time.monotonic()+grace)
        raise CleanupPending(process) from error
    except BaseException:
        if child is not None:
            stop_end = stop_end or time.monotonic()+grace
            _stop_child(child, grace, stop_end)
            try:
                keeper.send(control, {"nonce": lease.nonce, "exit": child.returncode, "deadline": stop_end})
            except OSError:
                pass
        raise
    finally:
        signal_scope.close()
        control.close()
        try:
            process.wait(timeout=grace + 1)
        except subprocess.TimeoutExpired:
            # The keeper retains pending original handles; killing it would orphan them.
            raise CleanupPending(process) from None
        finally:
            if publication is not None:
                try:
                    # Resource shutdown can remove sockets before readiness is withdrawn.
                    remaining = {}
                    for path, token in runtime_sockets.items():
                        try:
                            os.stat(path, follow_symlinks=False)
                        except FileNotFoundError:
                            continue
                        remaining[path] = token
                    publish_runtime(Path(manifest['root']), 'runtime/instance-run.json',
                                    {**run_record, 'live_ready':False}, expected_identity=publication,
                                    live_sockets=remaining)
                except (InstanceError, OSError):
                    raise CleanupPending(process) from None
