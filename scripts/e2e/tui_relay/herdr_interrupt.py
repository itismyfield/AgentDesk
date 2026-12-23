from __future__ import annotations

from contextlib import contextmanager
import ctypes
from dataclasses import dataclass
import datetime as dt
import json
import os
from pathlib import Path
import re
import signal
import socket
import stat
import struct
import subprocess
import sys
import time
import urllib.parse
import uuid

from scripts.dev_instance.files import _open_parent, safe_absolute
from scripts.dev_instance.manifest import API_PORTS, read_json
from scripts.dev_instance.resources import _peer_pid

from . import assertions, cli_cell_context, http_auth, interrupted_tool_result, lease, source_compare


class Refused(assertions.AssertionError):
    pass


class NotRunningYet(Refused):
    pass


@dataclass(frozen=True)
class Context:
    cell: cli_cell_context.Context
    scenario: dict
    boot_incarnation: str
    server_pid: int
    socket_path: Path
    socket_identity: tuple
    herdr_pid: int
    herdr_started: str
    provider_image: Path
    provider_image_identity: tuple

    @property
    def root(self):
        return self.cell.root

    @property
    def channel_id(self):
        return self.cell.channel_id

    @property
    def provider_bot_id(self):
        return self.cell.provider_bot_id

    @property
    def discord(self):
        return self.cell.discord

    def get(self, path):
        return self.cell.get(path)

    def verify(self):
        self.cell.verify()
        if _image_identity(self.provider_image) != self.provider_image_identity:
            raise Refused("declared Claude image changed")
        if self.get("/api/health/detail").get("boot_incarnation") != self.boot_incarnation:
            raise Refused("isolated dcserver incarnation changed")


def _authorize(args, scenario, run_id):
    if (scenario.get("id") != "E-8322" or scenario.get("isolation") != "required"
            or scenario.get("destructive") is not True or args.cell != "claude-herdr"
            or getattr(args, "herdr_isolated_server", False) is not True
            or getattr(args, "allow_destructive", False) is not True
            or os.environ.get("AGENTDESK_E2E_ALLOW_DESTRUCTIVE") != "1"
            or getattr(args, "filter", None) != "E-8322"
            or getattr(args, "reset_before_each", True) is not False
            or getattr(args, "hard_reset_session_each", False) or getattr(args, "thread_channel_id", None)
            or not http_auth.loopback_origin(args.base_url)):
        raise Refused("E-8322 requires its explicit destructive isolated claude-herdr cell without reset or thread")
    if not re.fullmatch(r"[A-Za-z0-9_-]{1,100}", run_id):
        raise Refused("E-8322 run identifier is invalid")


def _lease(args, run_id):
    path = lease.lease_path_for(args.cell.replace("-herdr", "-tui"))
    info = path.lstat()
    if not stat.S_ISREG(info.st_mode) or info.st_uid != os.geteuid() or info.st_mode & 0o022:
        raise Refused("E-8322 cell lease is not an owned regular file")
    observed = lease._read_lease(path)
    later = path.lstat()
    identity = (info.st_dev, info.st_ino, info.st_mtime_ns, info.st_ctime_ns)
    if (identity != (later.st_dev, later.st_ino, later.st_mtime_ns, later.st_ctime_ns)
            or not observed or observed.get("run_id") != f"{args.cell}-{run_id}"
            or not 0 <= time.time() - observed["acquired_at"] < 3600):
        raise Refused("E-8322 current run does not hold the cell lease")
    return identity


def admit(driver, args, scenario, run_id):
    _authorize(args, scenario, run_id)
    _lease(args, run_id)
    if args.base_url not in {f"http://127.0.0.1:{port}" for port in API_PORTS}:
        raise Refused("E-8322 requires a dedicated dev-instance API port")
    if (getattr(args, "dev_instance_id", None) is None
            or getattr(args, "herdr_endpoint", None) != f"test-{args.dev_instance_id}"):
        raise Refused("E-8322 endpoint must name the declared dev instance")
    if not (sys.platform == "darwin" or (hasattr(os, "pidfd_open") and hasattr(signal, "pidfd_send_signal"))):
        raise Refused("stable single-process signaling unsupported by this platform")
    cell = cli_cell_context.admit_cli_cell(args, provider="claude", kind="cc", require_herdr_claude=True)
    provider_image, provider_image_identity = _declared_image(cell.environment.get("AGENTDESK_CLAUDE_PATH"))
    transcript_home = safe_absolute(cell.environment["CLAUDE_CONFIG_DIR"])
    if not transcript_home.is_relative_to(cell.root):
        raise Refused("Claude transcript must stay inside the admitted instance")
    if getattr(args, "transcript_root", None) and safe_absolute(args.transcript_root) != transcript_home / "projects":
        raise Refused("transcript override differs from the private Claude profile")
    if getattr(args, "herdr_status_bin", "agentdesk") not in ("agentdesk", str(cell.binary)):
        raise Refused("unverified herdr status executable")
    if sys.platform == "darwin" and not hasattr(ctypes.CDLL("/usr/lib/libproc.dylib"), "proc_signal_with_audittoken"):
        raise Refused("Darwin audit-token signaling unavailable")
    owner = read_json(cell.root / "runtime/resources-owner.json")
    health = cell.get("/api/health/detail")
    witness = cell.get("/api/health").get("test_instance") or {}
    boot = health.get("boot_incarnation")
    pid = witness.get("pid")
    block = (health.get("herdr") or {})
    endpoints = block.get("endpoints")
    if (not isinstance(boot, str) or not boot or type(pid) is not int or pid <= 1
            or not isinstance(endpoints, dict) or set(endpoints) != {args.herdr_endpoint}
            or endpoints[args.herdr_endpoint].get("local") is not True
            or block.get("admission") != "open" or block.get("restart_required") is not False
            or str(cell.channel_id) not in block.get("configured_channels", [])):
        raise Refused("isolated dcserver/Herdr channel readiness cannot be established")
    path = cell.root / "runtime/herdr/socket"
    socket_identity = tuple(owner.get("sockets", {}).get(str(path), []))
    herdr = owner.get("herdr") or {}
    peer = herdr.get("peer_pid")
    if (len(socket_identity) != 2 or type(peer) is not int or peer <= 1 or peer == pid
            or not any(isinstance(row, dict) and row.get("kind") == "herdr" and row.get("pid") == peer
                       and row.get("state") == "LIVE" for row in owner.get("resources", []))):
        raise Refused("private Herdr daemon or socket receipt not established")
    start = _process(peer)
    if start["started"] != _start_text(herdr.get("start_identity") or {}):
        raise Refused("private Herdr daemon differs from its receipt")
    context = Context(cell, scenario, boot, pid, path, socket_identity, peer, start["started"],
                      provider_image, provider_image_identity)
    _herdr_read(context, "session.snapshot", {}, "session_snapshot")
    context.verify()
    return context


def _start_text(identity):
    if identity.get("platform") == "darwin":
        return f"darwin:{identity['seconds']}.{identity['micros']:06d}"
    if identity.get("platform") == "linux":
        return f"linux-ticks:{identity['ticks']}"
    raise Refused("process start identity unavailable")


def _process(pid):
    if type(pid) is not int or pid <= 1:
        raise Refused("invalid local process identity")
    if sys.platform == "darwin":
        proc = ctypes.CDLL("/usr/lib/libproc.dylib", use_errno=True)
        proc.proc_pidinfo.argtypes = (ctypes.c_int, ctypes.c_int, ctypes.c_uint64, ctypes.c_void_p, ctypes.c_int)
        proc.proc_pidinfo.restype = ctypes.c_int
        info = ctypes.create_string_buffer(192)
        if proc.proc_pidinfo(pid, 18, 0, info, len(info)) != len(info):
            raise Refused("Darwin BSD/unique process identity unreadable")
        status, observed, parent, uid = (struct.unpack_from("=I", info, i)[0] for i in (4, 12, 16, 20))
        seconds, micros = struct.unpack_from("=QQ", info, 120)
        version = struct.unpack_from("=I", info, 168)[0]
        if observed != pid or uid != os.geteuid() or status not in (1, 2, 3, 4) or not seconds or micros >= 1_000_000:
            raise Refused("Darwin process not live and owned")
        identity = {"platform": "darwin", "seconds": seconds, "micros": micros, "version": version}
    elif sys.platform.startswith("linux"):
        directory = Path(f"/proc/{pid}")
        metadata = directory.stat()
        raw = (directory / "stat").read_text()
        fields = raw.rsplit(") ", 1)[1].split()
        parent, ticks = int(fields[1]), int(fields[19])
        if (raw.split(" ", 1)[0] != str(pid) or not ticks or fields[0] in ("Z", "X", "x")
                or metadata.st_uid != os.geteuid() or directory.stat().st_ino != metadata.st_ino):
            raise Refused("Linux process not live and owned")
        identity = {"platform": "linux", "ticks": ticks, "inode": metadata.st_ino}
    else:
        raise Refused("process identity unsupported on this platform")
    return {"pid": pid, "ppid": parent, "started": _start_text(identity), "_start_identity": identity}


def _image_identity(path):
    return cli_cell_context._identity(safe_absolute(path).lstat())


def _declared_image(value):
    if not value:
        raise Refused("explicit native Claude test executable declaration is required")
    image = safe_absolute(value)
    darwin_magic = {bytes.fromhex(code) for code in (
        "feedface", "cefaedfe", "feedfacf", "cffaedfe", "cafebabe", "bebafeca", "cafebabf", "bfbafeca"
    )}
    accepted = darwin_magic if sys.platform == "darwin" else {b"\x7fELF"}
    with os.fdopen(os.open(image, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK), "rb") as stream:
        info = os.fstat(stream.fileno())
        if (not stat.S_ISREG(info.st_mode) or info.st_uid != os.geteuid() or info.st_mode & 0o022
                or not info.st_mode & stat.S_IXUSR or stream.read(4) not in accepted):
            raise Refused("declared Claude executable is not a private native image")
        identity = cli_cell_context._identity(info)
    if _image_identity(image) != identity:
        raise Refused("declared Claude executable changed during admission")
    return image, identity


def _running_image_identity(pid):
    if sys.platform == "darwin":
        proc = ctypes.CDLL("/usr/lib/libproc.dylib", use_errno=True)
        read = proc.proc_pidpath
        read.argtypes = (ctypes.c_int, ctypes.c_void_p, ctypes.c_uint32)
        read.restype = ctypes.c_int
        path = ctypes.create_string_buffer(4096)
        if not 0 < read(pid, path, len(path)) < len(path) or not path.value:
            raise Refused("kernel could not resolve the running Claude image")
        return _image_identity(Path(os.fsdecode(path.value)))
    if sys.platform.startswith("linux"):
        return cli_cell_context._identity(Path(f"/proc/{pid}/exe").stat())
    raise Refused("kernel image verification unavailable on this platform")


def _process_args(pid):
    if sys.platform == "darwin":
        libc = ctypes.CDLL(None, use_errno=True)
        mib = (ctypes.c_int * 3)(1, 49, pid)
        size = ctypes.c_size_t()
        if libc.sysctl(mib, 3, None, ctypes.byref(size), None, 0) or not 4 < size.value <= 4 * 1024 * 1024:
            raise Refused("Darwin command identity unreadable")
        data = ctypes.create_string_buffer(size.value)
        if libc.sysctl(mib, 3, data, ctypes.byref(size), None, 0):
            raise Refused("Darwin command identity unreadable")
        argc = struct.unpack_from("=i", data)[0]
        executable, rest = data.raw[4:size.value].split(b"\0", 1)
        fields = rest.lstrip(b"\0").split(b"\0")
        if not executable or not 0 < argc < len(fields):
            raise Refused("Darwin command identity incomplete")
        argv, env = fields[:argc], fields[argc:]
        env = env[:env.index(b"")] if b"" in env else env
    else:
        directory = Path(f"/proc/{pid}")
        argv = (directory / "cmdline").read_bytes().rstrip(b"\0").split(b"\0")
        env = (directory / "environ").read_bytes().rstrip(b"\0").split(b"\0")
    if not argv[0]:
        raise Refused("local command identity incomplete")
    return argv, env


@contextmanager
def _bound_signal(proof):
    pid, expected = proof["pid"], proof["_start_identity"]
    if expected.get("platform") == "darwin":
        proc = ctypes.CDLL("/usr/lib/libproc.dylib", use_errno=True)
        send = proc.proc_signal_with_audittoken
        send.argtypes = (ctypes.POINTER(ctypes.c_uint32), ctypes.c_int)
        send.restype = ctypes.c_int
        token = (ctypes.c_uint32 * 8)(0, 0, 0, 0, 0, pid, 0, expected["version"])

        def send_one():
            error = send(token, signal.SIGKILL)
            if error:
                raise Refused(f"Darwin rejected the exact process token (errno {error})")

        yield send_one
    elif expected.get("platform") == "linux":
        with contextmanager_fd(os.pidfd_open(pid)) as descriptor:
            if _process(pid)["_start_identity"] != expected:
                raise Refused("Linux process changed before the PID handle was bound")
            yield lambda: signal.pidfd_send_signal(descriptor, signal.SIGKILL)
    else:
        raise Refused("stable single-process signaling unavailable")


@contextmanager
def contextmanager_fd(descriptor):
    try:
        yield descriptor
    finally:
        os.close(descriptor)


def _socket_state(context):
    info = context.socket_path.lstat()
    if (not stat.S_ISSOCK(info.st_mode) or info.st_uid != os.geteuid()
            or (info.st_dev, info.st_ino) != context.socket_identity):
        raise Refused("private Herdr socket changed")


def _herdr_read(context, method, params, kind):
    _socket_state(context)
    request_id = uuid.uuid4().hex
    relative = context.socket_path.relative_to(context.root)
    parent, leaf = _open_parent(context.root, relative, private=True)
    with contextmanager_fd(parent), contextmanager_fd(os.open(".", os.O_RDONLY | os.O_DIRECTORY)) as before:
        with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as client:
            client.settimeout(5)
            try:
                os.fchdir(parent)
                client.connect(leaf)
            finally:
                os.fchdir(before)
            if (_peer_pid(client) != context.herdr_pid
                    or _process(context.herdr_pid)["started"] != context.herdr_started):
                raise Refused("private Herdr socket peer changed")
            _socket_state(context)
            wire = {"id": request_id, "method": method, "params": params}
            client.sendall((json.dumps(wire) + "\n").encode())
            with client.makefile("rb") as stream:
                packet = stream.readline(1024 * 1024 + 1)
    reply = json.loads(packet) if packet.endswith(b"\n") and len(packet) <= 1024 * 1024 else {}
    result = reply.get("result")
    if reply.get("id") != request_id or reply.get("error") is not None or not isinstance(result, dict) or result.get("type") != kind:
        raise Refused("private Herdr read returned no correlated result")
    return result


def _pane_process(context, nonce):
    snapshot = _herdr_read(context, "session.snapshot", {}, "session_snapshot")["snapshot"]
    workspace = str(context.root / "home/workspaces/claude")
    panes = [row for row in snapshot.get("panes", []) if row.get("cwd") == workspace]
    if snapshot.get("protocol") != 22 or len(panes) != 1:
        raise NotRunningYet("private Claude workspace does not have one pane")
    pane_id = panes[0]["pane_id"]
    result = _herdr_read(context, "pane.process_info", {"pane_id": pane_id}, "pane_process_info")
    info = result["process_info"]
    root = info.get("shell_pid")
    foreground = info.get("foreground_processes")
    if info.get("pane_id") != pane_id or type(root) is not int or root <= 1 or not isinstance(foreground, list):
        raise Refused("private Claude pane has no foreground process proof")
    children = [proc for row in foreground if row["pid"] != root
                if (proc := _process(row["pid"]))["ppid"] == root]
    if len(children) != 1:
        raise NotRunningYet("private Claude pane lacks one foreground provider")
    process = children[0]
    pid = process["pid"]
    if pid in {os.getpid(), os.getppid(), context.server_pid, context.herdr_pid}:
        raise Refused("provider PID names a protected process")
    if _running_image_identity(pid) != context.provider_image_identity:
        raise Refused("provider PID is not the admitted native Claude image")
    binding_path = context.root / "runtime/binding_contexts/claude" / f"{nonce}.json"
    _, env = _process_args(pid)
    values = [entry.partition(b"=")[2] for entry in env if entry.startswith(b"AGENTDESK_BINDING_CONTEXT=")]
    if values != [os.fsencode(binding_path)]:
        raise Refused("provider process does not name the current binding context")
    pane_values = [entry.partition(b"=")[2] for entry in env if entry.startswith(b"HERDR_PANE_ID=")]
    if pane_values not in ([], [os.fsencode(pane_id)]):
        raise Refused("provider process names another pane")
    binding = read_json(binding_path)
    if (binding.get("schema") != 1 or binding.get("provider") != "claude" or binding.get("execution_nonce") != nonce
            or str(binding.get("channel_id")) != context.channel_id or binding.get("owner_runtime_root") != str(context.root)):
        raise Refused("provider binding context names a different test execution")
    if _process(pid) != process:
        raise Refused("provider changed during pane observation")
    return process, pane_id, _process(root), binding


def _tool_script(run_id):
    return f"import time; time.sleep(90); print('E8322_{run_id}_DONE')"


def _running_bash(path, session_id, run_id):
    witness = interrupted_tool_result
    rows = [(line, row) for line, row in source_compare.transcript_rows(path, with_line_numbers=True)
            if row.get("sessionId") == session_id and not row.get("isSidechain")]
    prompts = [(line, text) for line, row in rows if (text := witness.prompt(row))]
    if not prompts:
        raise NotRunningYet("test transcript lacks a user prompt")
    start, text = prompts[-1]
    expected = [(name, "START") for name in (run_id, witness.marker_identity(run_id))]
    observed = witness.RUN_BOUNDARY.findall(text)
    if sum(item in expected for _, message in prompts for item in witness.RUN_BOUNDARY.findall(message)) > 1:
        raise Refused("test transcript has repeated START for the same run")
    if len(observed) != 1 or observed[0] not in expected:
        raise NotRunningYet("test transcript lacks this run's latest START")
    command = f'python3 -c "{_tool_script(run_id)}"'
    calls = [(line, row, tool) for line, row in rows if line > start and row.get("type") == "assistant"
             for tool in witness.blocks(row, "tool_use") if tool.get("name") == "Bash"]
    if not calls:
        raise NotRunningYet("matching Bash call not yet present")
    if len(calls) != 1:
        raise Refused("ambiguous Bash calls in the test turn")
    line, row, call = calls[0]
    tool = call.get("id")
    arguments = call.get("input")
    if (not isinstance(tool, str) or not tool or not isinstance(arguments, dict)
            or arguments.get("command") != command or arguments.get("run_in_background", False) is not False
            or not witness.descends_from(rows, start, line, row)):
        raise Refused("Bash call is not the current run's exact hold command")
    if sum(block.get("id") == tool for _, entry in rows for block in witness.blocks(entry, "tool_use")) != 1:
        raise Refused("test Bash tool ID has more than one source")
    if any(result.get("tool_use_id") == tool for _, entry in rows for result in witness.blocks(entry, "tool_result")):
        raise Refused("test Bash call has already returned")
    return tool, line


def _running_child(provider_pid, run_id):
    pending, seen, matches = [(provider_pid, 0)], {provider_pid}, []
    while pending and len(seen) <= 64:
        parent, depth = pending.pop()
        listed = subprocess.run(["/usr/bin/pgrep", "-P", str(parent)], capture_output=True, text=True, timeout=3)
        if listed.returncode not in (0, 1):
            raise Refused("cannot read provider child processes")
        for value in listed.stdout.split():
            pid = int(value)
            if pid in seen or depth >= 6:
                raise Refused("provider child process lineage is ambiguous")
            seen.add(pid)
            try:
                proc = _process(pid)
                argv, _ = _process_args(pid)
                if proc["ppid"] != parent or _process(pid) != proc:
                    raise NotRunningYet("provider child changed during inspection")
            except (FileNotFoundError, ProcessLookupError, Refused) as error:
                raise NotRunningYet("provider child exited during inspection") from error
            python = (re.fullmatch(rb"python3(?:\.\d+)?", os.path.basename(argv[0])) or sys.platform == "darwin"
                      and argv[0].endswith(b"/Resources/Python.app/Contents/MacOS/Python"))
            if python and argv[1:] == [b"-c", _tool_script(run_id).encode()]:
                matches.append(proc)
            pending.append((pid, depth + 1))
    if len(matches) != 1 or pending:
        raise NotRunningYet("this run's Bash command does not have one live provider descendant")
    return matches[0]


def _transcript(context):
    state = context.get(f"/api/agents/{urllib.parse.quote(context.channel_id, safe='')}/session-evidence")
    session_id, session_key = state.get("raw_provider_session_id"), state.get("session_key")
    if (state.get("provider") != "claude" or state.get("agent_id") != "claude"
            or str(state.get("channel_id")) != context.channel_id):
        raise Refused("test channel has no matching Claude session binding")
    if not isinstance(session_id, str) or not re.fullmatch(r"[A-Za-z0-9_-]+", session_id) or not session_key:
        raise NotRunningYet("test channel has no bound raw Claude session yet")
    root = safe_absolute(context.cell.environment["CLAUDE_CONFIG_DIR"]) / "projects"
    if not root.is_relative_to(context.root):
        raise Refused("Claude transcript must stay inside the admitted instance")
    matches = list(root.glob(f"*/{session_id}.jsonl"))
    if len(matches) != 1:
        raise NotRunningYet("test session does not name one native transcript")
    path = safe_absolute(matches[0])
    info = path.lstat()
    if not stat.S_ISREG(info.st_mode) or info.st_uid != os.geteuid() or info.st_size > 16 * 1024 * 1024:
        raise Refused("test transcript is not an owned regular file within the inspection budget")
    return session_id, session_key, path, (info.st_dev, info.st_ino)


def _collect(driver, args, context, run_id, start_message_id):
    from . import herdr

    context.verify()
    lease_identity = _lease(args, run_id)
    proc = subprocess.run([str(context.cell.binary), "herdr", "status"], cwd=context.root,
                          env=context.cell.environment, stdin=subprocess.DEVNULL, capture_output=True,
                          text=True, timeout=8)
    if proc.returncode != 0:
        raise Refused("private agentdesk herdr status failed")
    status = json.loads(proc.stdout)
    executions = status.get("executions")
    if (isinstance(executions, list) and all(isinstance(row, dict) and row.get("input_hold") is None for row in executions)
            and not status.get("other_input_holds")):
        live = [row for row in executions if str(row.get("channel")) == context.channel_id and row.get("state") != "retired"]
        if len(live) == 1 and live[0].get("provider") == "claude" and live[0].get("state") == "pending":
            raise NotRunningYet("the private Claude provider is still launching")
    row = herdr.current_row(status, channel=context.channel_id, provider="claude", cold=True)
    if row is None:
        raise NotRunningYet("no current execution row for the test channel")
    nonce = row["nonce"]
    if not re.fullmatch(r"[0-9A-Fa-f]{32}", nonce):
        raise Refused("invalid execution nonce")
    provider, pane, shell, binding = _pane_process(context, nonce)
    session, key, path, transcript_identity = _transcript(context)
    projects = str(Path(context.cell.environment["CLAUDE_CONFIG_DIR"]) / "projects")
    if binding.get("expected_native_session_id") != session or binding.get("provider_root") != projects:
        raise Refused("provider launch names a different native session or transcript root")
    tool, line = _running_bash(path, session, run_id)
    child = _running_child(provider["pid"], run_id)
    driver._assert_target_turn_active(context.get("/api/health/detail"), channel_id=context.channel_id,
                                      cell=args.cell, allowed_ids={start_message_id})
    if (_process(provider["pid"]) != provider
            or _running_image_identity(provider["pid"]) != context.provider_image_identity
            or _process(child["pid"]) != child
            or _lease(args, run_id) != lease_identity):
        raise Refused("provider, Bash process or cell lease changed during observation")
    return dict(provider, channel_id=context.channel_id, session_id=session, session_key=key,
                execution_nonce=nonce, transcript_path=str(path), tool_use_id=tool, tool_use_line=line,
                pane_id=pane, boot_incarnation=context.boot_incarnation, transcript_identity=transcript_identity,
                lease_identity=lease_identity, root_shell=shell, bash_process=child)


def kill_tui_process(driver, args, *, context, run_id, options, snapshot, start_message_id):
    _authorize(args, context.scenario, run_id)
    if (str(args.channel_id) != context.channel_id or set(options) - {"timeout_s"}
            or not re.fullmatch(r"[1-9][0-9]*", str(start_message_id))):
        raise Refused("kill operation differs from the admitted E-8322 cell")
    timeout = float(options.get("timeout_s", 60))
    if not 0 < timeout <= 90:
        raise Refused("E-8322 Bash observation timeout must be within 90s")
    deadline = time.monotonic() + timeout
    while True:
        try:
            before = _collect(driver, args, context, run_id, str(start_message_id))
            break
        except NotRunningYet as error:
            if time.monotonic() >= deadline:
                raise Refused(str(error)) from error
            time.sleep(1)
    report = {key: before[key] for key in ("channel_id", "session_id", "session_key", "execution_nonce", "pid",
                                          "started", "transcript_path", "tool_use_id", "tool_use_line", "pane_id",
                                          "boot_incarnation")}
    with _bound_signal(before) as send:
        snapshot(dict(report))
        if _collect(driver, args, context, run_id, str(start_message_id)) != before:
            raise Refused("cell execution or active tool changed before signaling")
        send()
    return dict(report, start_message_id=str(start_message_id), requested_signal="SIGKILL", signaled_at=dt.datetime.now(dt.timezone.utc).isoformat())
