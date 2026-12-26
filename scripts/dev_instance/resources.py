"""Foreground resources whose original handles remain in one keeper."""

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

from .config import build_config, postgres_connections
from . import host
from .files import InstanceError, _open_parent, safe_absolute
from .manifest import child_environment, read_json, resource_spec, validate


PANE_SOCKETS = "tmp/cc-socks"


def _lstat(path, missing):
    try:
        return path.lstat().st_mode
    except FileNotFoundError:
        return missing


def _alive(pid):
    try:
        os.kill(pid, 0)
        return True
    except ProcessLookupError:
        return False
    except PermissionError:
        return True


def _descendants(pid):
    found, pending = set(), [pid]
    while pending:
        result = subprocess.run(["/usr/bin/pgrep", "-P", str(pending.pop())], stdin=subprocess.DEVNULL,
                                capture_output=True, text=True, timeout=5)
        if result.returncode not in (0, 1):
            raise InstanceError("instance pane processes cannot be listed")
        children = {int(value) for value in result.stdout.split()} - found
        found |= children
        pending.extend(children)
    return found


class CleanupPending(InstanceError):
    def __init__(self, owner):
        super().__init__("owned resources cleanup pending")
        self.owner = owner


def _peer_pid(stream):
    if sys.platform == "darwin":
        return struct.unpack("i", stream.getsockopt(0, 2, 4))[0]
    if sys.platform.startswith("linux"):
        return struct.unpack("3i", stream.getsockopt(socket.SOL_SOCKET, socket.SO_PEERCRED, 12))[0]
    raise InstanceError("owned socket peer identity unavailable")


def live_terminals(manifest, labels, deadline):
    root = Path(manifest["root"])
    endpoint = manifest["hosts"]["herdr"]
    owner = read_json(root / host.OWNER_FILE)
    if owner["instance_id"] != root.name or owner["endpoint"] != endpoint:
        raise InstanceError("hc owner differs from declaration")
    with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as stream:
        stream.settimeout(max(.001, min(2, deadline - time.monotonic())))
        stream.connect(str(safe_absolute(endpoint["socket"])))
        pid = _peer_pid(stream)
        if owner["daemon"] != {"pid": pid, "start_identity": host.process_start(pid)}:
            raise InstanceError("hc socket owner changed")
        query = dict(jsonrpc="2.0", id=1, method="terminal.list", params={"labels": labels})
        stream.sendall((json.dumps(query) + "\n").encode())
        with stream.makefile("rb") as reader:
            line = reader.readline(2 * 1024 * 1024)
        reply = json.loads(line)
        if not line.endswith(b"\n") or reply.get("id") != 1 or "error" in reply:
            raise InstanceError("invalid hc terminal list")
        return reply["result"]["terminals"]


def existing_resources(manifest):
    root, pg, hosts = Path(manifest["root"]), manifest["postgres"], manifest["hosts"]
    return (any(Path(pg["data_dir"]).iterdir()) or any(os.path.lexists(path) for path in
            (root / (".s.PGSQL." + str(pg["port"])), hosts["herdr"]["socket"], hosts["tmux"]["socket"], root / host.OWNER_FILE)))


class ResourceOwner:
    def __init__(self, manifest, spec, deadline, ambient=None, *, live_sockets=None, disposable_pg=False):
        self.environment = child_environment(manifest, ambient or {})
        self.spec, self.tmux_bin = resource_spec(spec, self.environment)
        self.pg_listen = "" if disposable_pg else "127.0.0.1"
        self.pg_shutdown = signal.SIGQUIT if disposable_pg else signal.SIGINT
        self.root = Path(manifest["root"])
        self.sockets = {str(path): tuple(identity) for path, identity in (live_sockets or {}).items()}
        self.manifest = validate(self.root.parent, manifest["instance_id"], ambient or {},
                                 check_ports=False, live_sockets=self.sockets)
        if self.manifest != manifest:
            raise InstanceError("resource declaration changed")
        self.deadline, self.items, self._kinds = deadline, [], []
        self._hc, self._helper = None, None
        self._commands, self._close_order, self._blocked = [], [], False
        self._closed, self._started, self.pg, self.hc, self.tmux = False, False, {}, {}, {}

    def _remaining(self):
        remaining = self._startup - time.monotonic()
        if remaining <= 0:
            raise InstanceError("resource startup deadline expired")
        return remaining

    def _launch(self, arguments, **options):
        self._remaining()
        if sum(child.poll() is None for child in self.items) >= self.spec["max_aux"]:
            raise InstanceError("resource child bound exceeded")
        return subprocess.Popen(arguments, **options)

    def _spawn(self, kind, arguments, **options):
        defaults = dict(env=self.environment, cwd=str(self.root), stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL,
                        stderr=subprocess.DEVNULL, close_fds=True, start_new_session=True)
        child = self._launch(arguments, **(defaults | options))
        self.items.append(child)
        self._kinds.append(kind)
        return child

    def _stop(self, child, deadline, request=signal.SIGTERM):
        if child.poll() is not None:
            return
        child.send_signal(request)
        try:
            child.wait(timeout=max(0, deadline - time.monotonic()))
        except subprocess.TimeoutExpired:
            if request == self.pg_shutdown:
                raise CleanupPending(self) from None
            child.kill()
            try:
                child.wait(timeout=max(0, deadline - time.monotonic()))
            except subprocess.TimeoutExpired:
                raise CleanupPending(self) from None

    def _run(self, kind, arguments):
        child = self._launch(arguments, env=self.environment, cwd=str(self.root), stdin=subprocess.DEVNULL,
                             stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True, close_fds=True)
        self._helper = child
        try:
            output, error = child.communicate(timeout=self._remaining())
        except BaseException:
            self._stop(child, min(self.deadline, time.monotonic() + self.spec["stop_grace"]))
            raise
        finally:
            if child.poll() is not None:
                self._helper = None
        self._commands.append({"kind": kind, "pid": child.pid, "exitcode": child.returncode, "argv": arguments,
                               "stdout": output[-1024:], "stderr": error[-512:]})
        self._commands = self._commands[-8:]
        if child.returncode:
            raise InstanceError("owned resource command failed: " + kind)
        return output.strip()

    def _listener(self, path, child):
        while True:
            remaining = self._remaining()
            if child.poll() is not None:
                raise InstanceError("owned resource exited before readiness")
            try:
                before = path.lstat()
                with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as stream:
                    stream.settimeout(min(remaining, 0.2))
                    parent, leaf = _open_parent(self.root, path.relative_to(self.root), private=True)
                    previous = os.open(".", os.O_RDONLY | os.O_DIRECTORY)
                    try:
                        # The keeper is single-threaded; relative socket addresses avoid sun_path truncation.
                        os.fchdir(parent)
                        stream.connect(leaf)
                    finally:
                        os.fchdir(previous)
                        os.close(previous)
                        os.close(parent)
                    if _peer_pid(stream) != child.pid:
                        self._blocked = True
                        raise InstanceError("resource socket belongs to a foreign process")
                after = path.lstat()
                if (not stat.S_ISSOCK(after.st_mode) or after.st_uid != os.geteuid()
                        or (before.st_dev, before.st_ino) != (after.st_dev, after.st_ino)):
                    self._blocked = True
                    raise InstanceError("resource socket identity changed")
                self.sockets[str(path)] = (after.st_dev, after.st_ino)
                return child.pid
            except (FileNotFoundError, ConnectionRefusedError):
                time.sleep(min(0.05, self._remaining()))
            except (OSError, InstanceError):
                self._blocked = True
                raise

    def _sql(self, database, sql, kind):
        pg = self.manifest["postgres"]
        path = Path(pg["socket_dir"]) / (".s.PGSQL." + str(pg["port"]))
        metadata = path.lstat()
        alias = self.root / path.name
        alias_metadata = alias.lstat()
        if ((metadata.st_dev, metadata.st_ino) != self.sockets.get(str(path))
                or (alias_metadata.st_dev, alias_metadata.st_ino) != self.sockets.get(str(alias))
                or self.sockets.get(str(alias)) != self.sockets.get(str(path))):
            self._blocked = True
            raise InstanceError("owned PostgreSQL socket changed before SQL")
        output = self._run(kind, [self.spec["psql_bin"], "-X", "--no-password", "-v", "ON_ERROR_STOP=1",
                               "-h", str(self.root), "-p", str(pg["port"]), "-U", pg["role"],
                               "-d", database, "-At", "-c", sql])
        after = alias.lstat()
        if (after.st_dev, after.st_ino) != self.sockets[str(alias)]:
            self._blocked = True
            raise InstanceError("PostgreSQL alias changed during SQL")
        return output

    def start(self):
        if self._started:
            raise InstanceError("resources already started")
        self._startup = min(self.deadline, time.monotonic() + self.spec["startup_timeout"])
        self._remaining()
        pg = self.manifest["postgres"]
        if existing_resources(self.manifest):
            self._blocked = True
            raise InstanceError("existing resources cannot be adopted")
        self._started = True
        try:
            self._run("initdb", [self.spec["initdb_bin"], "-D", pg["data_dir"], "-U", pg["role"],
                                 "--auth-local=trust", "--auth-host=trust", "--no-locale"])
            config = build_config(self.root, self.manifest['profile'], self.manifest['api']['port'],
                                  pg['port'], self.manifest['instance_id'])
            connections = postgres_connections(config, self.spec['pg_reserve'])
            child = self._spawn("postgres", [self.spec["postgres_bin"], "-D", pg["data_dir"],
                                "-h", self.pg_listen, "-p", str(pg["port"]), "-k", "../socket",
                                "-N", str(connections), "-c", "superuser_reserved_connections=0",
                                "-c", "max_wal_senders=0"])
            path = Path(pg["socket_dir"]) / (".s.PGSQL." + str(pg["port"]))
            peer = self._listener(path, child)
            # A private same-inode alias gives libpq a short absolute Unix address.
            alias = self.root / path.name
            os.link(path, alias, follow_symlinks=False)
            metadata = alias.lstat()
            if (not stat.S_ISSOCK(metadata.st_mode) or metadata.st_uid != os.geteuid()
                    or (metadata.st_dev, metadata.st_ino) != self.sockets[str(path)]):
                self._blocked = True
                raise InstanceError("PostgreSQL alias identity changed")
            self._listener(alias, child)
            query = ("SELECT json_build_object('data_directory',current_setting('data_directory'),"
                     "'port',current_setting('port')::int,'user',current_user,"
                     "'max_connections',current_setting('max_connections')::int)::text")
            while True:
                try:
                    observed = json.loads(self._sql("postgres", query, "pg-readiness"))
                    break
                except InstanceError:
                    time.sleep(min(0.05, self._remaining()))
            if observed != dict(data_directory=pg["data_dir"], port=pg["port"], user=pg["role"], max_connections=connections):
                raise InstanceError("actual PostgreSQL target differs from declaration")
            self._sql("postgres", 'CREATE DATABASE "' + pg["database"] + '"', "create-database")
            database = self._sql(pg["database"], "SELECT current_database()", "database-readback")
            if database != pg["database"]:
                raise InstanceError("actual PostgreSQL database differs from declaration")
            self.pg = dict(observed, database=database, peer_pid=peer)
            self._start_tmux()
            self._start_hc()
            return self
        except BaseException:
            self.close(time.monotonic() + self.spec["stop_grace"])
            raise

    def _start_hc(self):
        def create_hc(*args, **kwargs):
            child = self._spawn("hc", *args, **kwargs)
            path = Path(self.manifest["hosts"]["herdr"]["socket"])
            self.hc["peer_pid"] = self._listener(path, child)
            return child

        self._hc = host.start_hc(
            self.root.parent, self.manifest["instance_id"], self.spec["hc_bin"], {},
            deadline=self._startup, live_sockets=self.sockets, spawn=create_hc)
        self.hc["start_identity"] = self._hc.record["daemon"]["start_identity"]

    def _start_tmux(self):
        if self.tmux_bin is None:
            return
        path = self.manifest["hosts"]["tmux"]["socket"]
        child = self._spawn("tmux", [self.tmux_bin, "-D", "-f", "/dev/null", "-S", path])
        self.tmux["peer_pid"] = self._listener(Path(path), child)

    def _check_sockets(self, remove=False):
        pg = self.manifest["postgres"]
        owned = {str(self.root / (".s.PGSQL." + str(pg["port"]))),
                 str(Path(pg["socket_dir"]) / (".s.PGSQL." + str(pg["port"]))), self.manifest["hosts"]["herdr"]["socket"],
                 self.manifest["hosts"]["tmux"]["socket"]}
        for path, identity in self.sockets.items():
            parent, leaf = _open_parent(self.root, Path(path).relative_to(self.root))
            try:
                try:
                    metadata = os.stat(leaf, dir_fd=parent, follow_symlinks=False)
                except FileNotFoundError:
                    continue
                if (not stat.S_ISSOCK(metadata.st_mode) or metadata.st_uid != os.geteuid()
                        or (metadata.st_dev, metadata.st_ino) != identity):
                    raise CleanupPending(self)
                if remove and (path in owned or Path(path).parent == self.root / PANE_SOCKETS):
                    os.unlink(leaf, dir_fd=parent)
            finally:
                os.close(parent)

    def close(self, deadline):
        if self._blocked:
            raise CleanupPending(self)
        try:
            self._check_sockets()
            if self._helper is not None:
                self._stop(self._helper, deadline)
                self._helper = None
            for kind, child in reversed(list(zip(self._kinds, self.items))):
                if kind in self._close_order:
                    continue
                if kind in ("tmux", "hc"):
                    panes = _descendants(child.pid) if child.poll() is None else set()
                    self._adopt_pane_sockets(panes)
                    if kind == "hc" and self._hc is not None:
                        self._hc.close(deadline=deadline)
                    else:
                        self._stop(child, deadline)
                    for pid in panes:
                        while _alive(pid):
                            if time.monotonic() >= deadline:
                                raise CleanupPending(self)
                            time.sleep(.02)
                    self._adopt_pane_sockets(panes)
                else:
                    self._stop(child, deadline, self.pg_shutdown if kind == "postgres" else signal.SIGTERM)
                if child.poll() is None:
                    raise CleanupPending(self)
                if kind == "postgres" and child.returncode != 0:
                    raise CleanupPending(self)
                self._close_order.append(kind)
            self._check_sockets(remove=True)
        except (InstanceError, OSError, subprocess.TimeoutExpired):
            raise CleanupPending(self) from None
        self._closed = True
        return True

    def _adopt_pane_sockets(self, panes):
        directory = self.root / PANE_SOCKETS
        if not stat.S_ISDIR(_lstat(directory, stat.S_IFREG)):
            return
        for name in os.listdir(directory):
            match = re.fullmatch(r"([1-9][0-9]*)\.sock", name)
            try:
                metadata = (directory / name).lstat()
            except FileNotFoundError:
                continue
            if (match and (int(match[1]) in panes or not _alive(int(match[1])))
                    and stat.S_ISSOCK(metadata.st_mode) and metadata.st_uid == os.geteuid()):
                self.sockets[str(directory / name)] = (metadata.st_dev, metadata.st_ino)

    def witness(self):
        for kind, child in zip(self._kinds, self.items):
            if kind in ("tmux", "hc") and child.poll() is None:
                self._adopt_pane_sockets(_descendants(child.pid))
        sockets = {}
        for path, identity in self.sockets.items():
            try:
                metadata = Path(path).lstat()
            except FileNotFoundError:
                continue
            if (metadata.st_dev, metadata.st_ino) == identity and stat.S_ISSOCK(metadata.st_mode):
                sockets[path] = list(identity)
        entries = [{"kind": kind, "pid": child.pid, "exitcode": child.poll(),
                    "state": "STOPPED" if child.returncode is not None else "LIVE"}
                   for kind, child in zip(self._kinds, self.items)]
        if self._helper is not None:
            entries.append({"kind": "helper", "pid": self._helper.pid, "exitcode": self._helper.poll()})
        return {"sockets": sockets, "resources": entries, "close_order": list(self._close_order),
                "known_resources_closed": self._closed and not self._blocked,
                "postgres": self.pg, "hc": self.hc, "tmux": self.tmux, "commands": list(self._commands)}
