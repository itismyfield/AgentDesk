"""Foreground resources whose original handles remain in one keeper."""

import json
import os
from pathlib import Path
import re
import signal
import socket
import stat
import subprocess
import sys
import time

from .config import build_config, postgres_connections
from . import host, lifecycle
from .host import _peer_pid
from .files import InstanceError, _open_parent, hc_holder_socket, hc_socket, safe_absolute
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


def live_terminals(manifest, labels, deadline):
    root = Path(manifest["root"])
    endpoint = host.hc_endpoint(manifest)
    owner = read_json(root / host.OWNER_FILE)
    if owner["instance_id"] != root.name or owner["endpoint"] != endpoint:
        raise InstanceError("hc owner differs from declaration")
    result = host.hc_request(endpoint["socket"], owner["daemon"], "terminal.list", {"labels": labels}, deadline)
    return result["terminals"]


def witness_holders(root, daemon, sockets):
    hc = hc_socket(root)
    paths = [path for path in safe_absolute(hc.parent).iterdir() if hc_holder_socket(path, hc)]
    if not paths:
        return
    status = host.hc_request(hc, daemon, "server.status", {}, time.monotonic() + 2)
    holders = {holder["pid"] for holder in status["holders"]}
    for path in paths:
        before = path.lstat()
        with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as stream:
            stream.settimeout(.2)
            stream.connect(str(safe_absolute(path)))
            if _peer_pid(stream) not in holders or not os.path.samestat(before, path.lstat()):
                raise InstanceError("hc holder socket owner changed")
        sockets.setdefault(str(path), (before.st_dev, before.st_ino))


def existing_resources(manifest):
    root, pg, hosts = Path(manifest["root"]), manifest["postgres"], manifest["hosts"]
    return (any(Path(pg["data_dir"]).iterdir()) or any(os.path.lexists(path) for path in
            (root / (".s.PGSQL." + str(pg["port"])), hc_socket(root), hosts["tmux"]["socket"], root / host.OWNER_FILE)))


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
        self._pending_panes = {"hc": set(), "tmux": set()}
        self._commands, self._close_order, self._cleanup_pending = [], [], []
        self._blocked = False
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
        remaining = max(0, deadline - time.monotonic())
        reserve = 0 if request == self.pg_shutdown else min(1, remaining / 2)
        try:
            child.wait(timeout=remaining - reserve)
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

    def _listener(self, path, child, hc_binary=None):
        launchd = hc_binary is not None and sys.platform == "darwin"
        while True:
            remaining = self._remaining()
            if child.poll() is not None and (not launchd or child.returncode != 0):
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
                    pid = _peer_pid(stream)
                    if pid != child.pid and (not launchd or pid <= 1 or pid == os.getpid()
                                             or host.launchd_executable(pid) != hc_binary
                                             or child.wait(timeout=self._remaining()) != 0):
                        raise InstanceError("resource socket belongs to a foreign process")
                after = path.lstat()
                if (not stat.S_ISSOCK(after.st_mode) or after.st_uid != os.geteuid()
                        or (before.st_dev, before.st_ino) != (after.st_dev, after.st_ino)):
                    self._blocked = True
                    raise InstanceError("resource socket identity changed")
                self.sockets[str(path)] = (after.st_dev, after.st_ino)
                return pid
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
        def create_hc(argv, **options):
            child = self._spawn("hc", argv, **options)
            return child, self._listener(hc_socket(self.root), child, Path(argv[0]))

        self._hc = host.start_hc(
            self.root.parent, self.manifest["instance_id"], self.spec["hc_bin"], {},
            deadline=self._startup, live_sockets=self.sockets, spawn=create_hc)
        self.items[-1] = self._hc
        self.hc = dict(peer_pid=self._hc.pid, start_identity=self._hc.record["daemon"]["start_identity"])

    def _start_tmux(self):
        if self.tmux_bin is None:
            return
        path = self.manifest["hosts"]["tmux"]["socket"]
        child = self._spawn("tmux", [self.tmux_bin, "-D", "-f", "/dev/null", "-S", path])
        self.tmux["peer_pid"] = self._listener(Path(path), child)

    def _check_sockets(self, remove=False):
        pg = self.manifest["postgres"]
        owned = {str(self.root / (".s.PGSQL." + str(pg["port"]))),
                 str(Path(pg["socket_dir"]) / (".s.PGSQL." + str(pg["port"]))), str(hc_socket(self.root)),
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

    def _close_child(self, kind, child, deadline):
        panes = self._pending_panes.get(kind)
        if panes is not None and child.poll() is None:
            current = _descendants(child.pid)
            panes.update(current)
            self._adopt_pane_sockets(current)
        if kind == "hc" and self._hc is not None:
            self._hc.close(deadline=deadline)
        else:
            self._stop(child, deadline, self.pg_shutdown if kind == "postgres" else signal.SIGTERM)
        if panes is not None:
            for pid in tuple(panes):
                lifecycle.wait_gone(pid, deadline)
                panes.remove(pid)
            self._adopt_pane_sockets(panes)
        if child.poll() is None or (kind == "postgres" and child.returncode != 0):
            raise CleanupPending(self)
        if kind == "helper":
            self._helper = None
        else:
            self._close_order.append(kind)

    def close(self, deadline):
        if self._blocked:
            raise CleanupPending(self)
        self._closed = False
        self._cleanup_pending.clear()
        try:
            self._check_sockets()
            remaining = [(kind, child) for kind, child in zip(self._kinds, self.items)
                         if kind not in self._close_order]
            if self._helper is not None:
                remaining.append(("helper", self._helper))
            failure = None
            while remaining:
                now = time.monotonic()
                child_deadline = now + (deadline - now) / len(remaining)
                kind, child = remaining.pop()
                try:
                    self._close_child(kind, child, child_deadline)
                except (CleanupPending, lifecycle.CleanupPending, OSError, subprocess.TimeoutExpired) as error:
                    self._cleanup_pending.append(kind)
                    failure = failure or error
            if failure is not None:
                raise failure
            self._check_sockets(remove=True)
        except CleanupPending:
            raise
        except (InstanceError, OSError, subprocess.TimeoutExpired) as error:
            raise CleanupPending(self) from error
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
                if kind == "hc" and self._hc:
                    witness_holders(self.root, self._hc.record["daemon"], self.sockets)
        sockets = {}
        for path, identity in self.sockets.items():
            try:
                metadata = Path(path).lstat()
            except FileNotFoundError:
                continue
            if (metadata.st_dev, metadata.st_ino) == identity and stat.S_ISSOCK(metadata.st_mode):
                sockets[path] = list(identity)
        entries = [{"kind": kind, "pid": child.pid, "exitcode": (code := child.poll()),
                    "state": "STOPPED" if code is not None else "LIVE"}
                   for kind, child in zip(self._kinds, self.items)]
        if self._helper is not None:
            entries.append({"kind": "helper", "pid": self._helper.pid, "exitcode": self._helper.poll()})
        return {"sockets": sockets, "resources": entries, "close_order": list(self._close_order),
                "cleanup_pending": list(self._cleanup_pending),
                "known_resources_closed": self._closed and not self._blocked,
                "postgres": self.pg, "hc": self.hc, "tmux": self.tmux, "commands": list(self._commands)}
