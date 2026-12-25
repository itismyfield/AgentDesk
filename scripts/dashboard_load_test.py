#!/usr/bin/env python3
"""Check live events, shared reads and load limits of two dashboard test nodes.

Both nodes must share one throwaway database whose name starts with "adktest"
and must configure the workspace and tool named by --workspace and --tool.
The database needs pg_stat_statements in shared_preload_libraries.
DASHBOARD_LOAD_TOKEN holds the server token and DATABASE_URL the database.
Neither is printed. Every run seeds its own project, so runs can be repeated.
"""

import argparse
import asyncio
import base64
import contextlib
import json
import math
import os
import random
import re
import secrets
import socket
import sys
import time
import uuid
from collections import Counter, defaultdict
from pathlib import Path
from urllib.parse import unquote, urlsplit

EVENT_LIMIT = 2.0
P95_LIMIT_MS = 500
DASHBOARD_CONNECTIONS = 4
SEAT_WAIT = 2.0
MESSAGE_LIMIT = 5.0
FRAME_WAIT = 20.0
EVENT_FIELDS = {"topic", "id", "project_id", "op", "revision", "hint"}
HINT_FIELDS = {"board_stage", "working"}
DASHBOARD_SQL = (
    "(dashboard_users|decision_requests|decision_input_events|project_items|project_pipeline_revisions"
    "|FROM projects|INTO projects|UPDATE projects|calendar_entries|release_notes"
    "|REPEATABLE READ READ ONLY)"
)
SHARED_QUERIES = {
    "projects": "%COUNT(waiting) FROM listed%",
    "items": "%ORDER BY i.item_seq DESC LIMIT%",
    "decisions": "SELECT COUNT(*) FROM decision_requests r%",
    "users": "%FROM dashboard_users%",
}


class Failed(Exception):
    pass


class Reply:
    def __init__(self, status, headers, body, seconds):
        self.status, self.headers, self.body = status, headers, body
        self.seconds = seconds

    def json(self):
        return json.loads(self.body) if self.body else None


class Node:
    def __init__(self, name, url, pid, token):
        parts = urlsplit(url)
        self.name, self.pid, self.token = name, pid, token
        self.host, self.port = parts.hostname, parts.port or 80
        self.authority = f"{self.host}:{self.port}"

    def head(self, method, path, extra):
        fields = {"Host": self.authority, "Origin": f"http://{self.authority}", **extra}
        if self.token:
            fields["Authorization"] = f"Bearer {self.token}"
        lines = [f"{method} {path} HTTP/1.1", *(f"{k}: {v}" for k, v in fields.items())]
        return ("\r\n".join(lines) + "\r\n\r\n").encode()

    def cpu_seconds(self):
        if not self.pid:
            return None
        fields = Path(f"/proc/{self.pid}/stat").read_text().rpartition(")")[2].split()
        return (int(fields[11]) + int(fields[12])) / os.sysconf("SC_CLK_TCK")

    def local_ports(self):
        sockets = set()
        for entry in Path(f"/proc/{self.pid}/fd").iterdir():
            with contextlib.suppress(OSError):
                sockets.update(re.findall(r"^socket:\[(\d+)]$", os.readlink(entry)))
        ports = set()
        for table in ("tcp", "tcp6"):
            for line in Path(f"/proc/{self.pid}/net/{table}").read_text().splitlines()[1:]:
                fields = line.split()
                if fields[9] in sockets:
                    ports.add(int(fields[1].rpartition(":")[2], 16))
        return ports


async def read_head(reader):
    lines = (await reader.readuntil(b"\r\n\r\n")).decode("latin-1").split("\r\n")
    fields = (line.partition(":") for line in lines[1:] if line)
    return int(lines[0].split()[1]), {k.lower(): v.strip() for k, _, v in fields}


class Http:
    def __init__(self, node):
        self.node, self.reader, self.writer = node, None, None

    async def send(self, method, path, body=None, **extra):
        started = time.monotonic()
        for attempt in (0, 1):
            fresh = self.writer is None
            if fresh:
                opened = asyncio.open_connection(self.node.host, self.node.port)
                self.reader, self.writer = await opened
            try:
                return await self.exchange(method, path, body, extra, started)
            except (ConnectionError, asyncio.IncompleteReadError):
                self.close()
                if fresh or attempt or method != "GET":
                    raise

    async def exchange(self, method, path, body, extra, started):
        data = b"" if body is None else json.dumps(body).encode()
        fields = {name.replace("_", "-"): value for name, value in extra.items()}
        fields["Content-Length"] = str(len(data))
        if data:
            fields["Content-Type"] = "application/json"
        self.writer.write(self.node.head(method, path, fields) + data)
        await self.writer.drain()
        status, headers = await read_head(self.reader)
        if headers.get("transfer-encoding") == "chunked":
            parts = []
            while size := int((await self.reader.readline()).strip(), 16):
                parts.append((await self.reader.readexactly(size + 2))[:-2])
            await self.reader.readline()
            content = b"".join(parts)
        else:
            content = await self.reader.readexactly(int(headers.get("content-length", 0)))
        return Reply(status, headers, content, time.monotonic() - started)

    def close(self):
        if self.writer:
            self.writer.close()
        self.reader = self.writer = None


class Socket:
    def __init__(self, node):
        self.node, self.frames, self.last_id = node, asyncio.Queue(), None
        self.on_frame = None
        self.reading = None

    @classmethod
    async def open(cls, node, since=None, slow=False):
        self = cls(node)
        raw = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
        raw.setblocking(False)
        if slow:
            raw.setsockopt(socket.SOL_SOCKET, socket.SO_RCVBUF, 4096)
        await asyncio.get_running_loop().sock_connect(raw, (node.host, node.port))
        self.reader, self.writer = await asyncio.open_connection(sock=raw, limit=16384)
        key = base64.b64encode(secrets.token_bytes(16)).decode()
        upgrade = {
            "Connection": "Upgrade",
            "Upgrade": "websocket",
            "Sec-WebSocket-Version": "13",
            "Sec-WebSocket-Key": key,
        }
        path = f"/ws?since={since}" if since else "/ws"
        self.writer.write(node.head("GET", path, upgrade))
        status, _ = await asyncio.wait_for(read_head(self.reader), FRAME_WAIT)
        if status != 101:
            raise Failed(f"node {node.name} refused the socket: {status}")
        if not slow:
            self.resume()
            await self.until(lambda frame: frame["type"] == "connected")
        return self

    def resume(self):
        self.reading = asyncio.create_task(self.read())

    async def read(self):
        with contextlib.suppress(ConnectionError, asyncio.IncompleteReadError):
            while True:
                first, length = await self.reader.readexactly(2)
                if length == 126:
                    length = int.from_bytes(await self.reader.readexactly(2))
                elif length == 127:
                    length = int.from_bytes(await self.reader.readexactly(8))
                payload = await self.reader.readexactly(length)
                if first & 0x0F == 8:
                    return
                if first & 0x0F == 9:
                    mask = secrets.token_bytes(4)
                    masked = bytes(b ^ mask[n % 4] for n, b in enumerate(payload))
                    self.writer.write(bytes([0x8A, 0x80 | len(payload)]) + mask + masked)
                if first & 0x0F == 1:
                    frame = json.loads(payload)
                    self.last_id = frame.get("id") or self.last_id
                    if self.on_frame:
                        self.on_frame(frame)
                    else:
                        self.frames.put_nowait((time.monotonic(), payload, frame))

    async def until(self, wanted, wait=FRAME_WAIT):
        seen = []
        try:
            async with asyncio.timeout(wait):
                while True:
                    at, payload, frame = await self.frames.get()
                    if wanted(frame):
                        return at, payload, frame
                    seen.append(frame.get("type"))
        except TimeoutError:
            raise Failed(f"node {self.node.name}: no expected frame, saw {Counter(seen)}") from None

    def drain(self):
        frames = []
        while not self.frames.empty():
            frames.append(self.frames.get_nowait())
        return frames

    def close(self):
        if self.reading:
            self.reading.cancel()
        self.writer.close()


class Sql:
    def __init__(self, url):
        self.url = url

    async def __aenter__(self):
        pipe = asyncio.subprocess.PIPE
        at = urlsplit(self.url)
        login = {
            "PGHOST": at.hostname,
            "PGPORT": str(at.port or 5432),
            "PGUSER": at.username,
            "PGPASSWORD": at.password and unquote(at.password),
            "PGDATABASE": at.path.lstrip("/"),
        }
        environment = {**os.environ, "PGAPPNAME": "dashboard-load-test"}
        environment.update({name: value for name, value in login.items() if value})
        command = ("psql", "-XqAt", "-F", "\t", "-v", "ON_ERROR_STOP=1")
        self.process = await asyncio.create_subprocess_exec(
            *command, stdin=pipe, stdout=pipe, stderr=asyncio.subprocess.STDOUT, env=environment
        )
        return self

    async def rows(self, query):
        end = f"end-{secrets.token_hex(8)}"
        self.process.stdin.write(f"{query};\n\\echo {end}\n".encode())
        await self.process.stdin.drain()
        rows = []
        while raw := await self.process.stdout.readline():
            line = raw.decode().rstrip("\n")
            if line == end:
                return rows
            rows.append(line.split("\t"))
        raise Failed(f"psql stopped: {rows[-1:]}")

    async def one(self, query):
        return (await self.rows(query))[0][0]

    async def __aexit__(self, *_):
        self.process.stdin.close()
        await self.process.wait()


def quoted(value):
    text = value if isinstance(value, str) else json.dumps(value, ensure_ascii=False)
    return "'" + text.replace("'", "''") + "'"


def p95(seconds):
    ordered = sorted(seconds)
    return round(ordered[math.ceil(len(ordered) * 0.95) - 1] * 1000, 1) if ordered else None


class Connections:
    def __init__(self, sql, nodes):
        self.sql, self.nodes, self.owner = sql, nodes, {}
        self.reset()

    def reset(self):
        self.open, self.busy, self.dashboard, self.total = Counter(), Counter(), Counter(), 0
        self.watching = True

    async def sample(self):
        rows = await self.sql.rows(
            "SELECT client_port, state <> 'idle',"
            f" state <> 'idle' AND query ~ {quoted(DASHBOARD_SQL)}"
            " FROM pg_stat_activity WHERE datname = current_database() AND client_port > 0"
        )
        if any(int(port) not in self.owner for port, *_ in rows):
            for node in self.nodes:
                if node.pid:
                    self.owner.update(dict.fromkeys(node.local_ports(), node.name))
        now = [Counter(), Counter(), Counter()]
        for port, *flags in rows:
            name = self.owner.get(int(port), "other")
            for count, found in zip(now, ("t", *flags), strict=True):
                count[name] += found == "t"
        self.open |= now[0]
        self.busy |= now[1]
        self.dashboard |= now[2]
        self.total = max(self.total, len(rows))

    async def watch(self):
        while self.watching:
            await self.sample()
            await asyncio.sleep(0.02)

    def report(self):
        names = ("open", "busy", "dashboard")
        return {"total": self.total, **{name: dict(getattr(self, name)) for name in names}}


class Load:
    def __init__(self, options, nodes, sql, watcher):
        self.options, self.nodes, self.sql = options, nodes, sql
        self.connections = Connections(watcher, nodes)
        self.checks, self.measured = [], {}
        self.run = secrets.token_hex(4)
        self.agent, self.project = f"load-{self.run}", f"load-{self.run}"
        self.marker = f"private-{self.run}"
        self.http = {node.name: Http(node) for node in nodes}
        self.capability = secrets.token_hex(32)

    def check(self, name, passed, **detail):
        self.checks.append({"name": name, "passed": bool(passed), **detail})
        shown = " ".join(f"{key}={value}" for key, value in detail.items())
        print(f"{'PASS' if passed else 'FAIL'} {name} {shown}", flush=True)

    async def call(self, node, method, path, body=None, expected=(200, 201, 202)):
        reply = await self.http[node.name].send(method, path, body, X_Agent_Id=self.agent)
        if reply.status not in expected:
            raise Failed(f"{method} {path}: {reply.status} {reply.body[:300]!r}")
        return reply.json()

    @contextlib.asynccontextmanager
    async def measuring(self, name):
        self.connections.reset()
        watching = asyncio.create_task(self.connections.watch())
        cpu = {node.name: node.cpu_seconds() for node in self.nodes}
        started, replies = time.monotonic(), []
        try:
            yield replies
        finally:
            seconds = time.monotonic() - started
            self.connections.watching = False
            await watching
        used = {
            node.name: round((node.cpu_seconds() - cpu[node.name]) / seconds * 100, 1)
            for node in self.nodes
            if node.pid
        }
        by_path = defaultdict(list)
        for path, reply in replies:
            by_path[path].append(reply.seconds)
        self.measured[name] = {
            "seconds": round(seconds, 2),
            "requests": len(replies),
            "codes": dict(Counter(reply.status for _, reply in replies)),
            "p95_ms": p95([reply.seconds for _, reply in replies]),
            "p95_ms_by_path": {path: p95(times) for path, times in sorted(by_path.items())},
            "cpu_percent_of_one_core": used,
            "connections": self.connections.report(),
        }

    def definition(self, name):
        run = {"tool": self.options.tool}
        stage = {"id": "make", "name": name, "run": run, "outputs": {"doc": "data"}}
        return {"pipeline": "load", "stages": [stage]}

    async def seed(self):
        project, definition = quoted(self.project), quoted(self.definition(self.marker))
        await self.sql.rows(
            f"""BEGIN;
            INSERT INTO agents (id, name, provider, discord_channel_id)
                VALUES ({quoted(self.agent)}, 'Load', 'claude', '{random.getrandbits(60)}');
            INSERT INTO projects (id, workspace_id, name, status, pipeline_revision)
                VALUES ({project}, {quoted(self.options.workspace)}, {project}, 'active', 1);
            INSERT INTO project_pipeline_revisions (id, project_id, revision, definition, actor, reason)
                VALUES (gen_random_uuid(), {project}, 1, {definition}, 'load', 'seed');
            CREATE EXTENSION IF NOT EXISTS pg_stat_statements;
            COMMIT"""
        )
        clients = [Http(self.nodes[n % 2]) for n in range(8)]

        async def add(client, numbers):
            for n in numbers:
                item = {"id": f"i{n}", "title": f"{self.marker} {n}"}
                item |= {"acceptance": [{"id": "done", "text": self.marker}], "priority": "1"}
                path = f"/api/projects/{self.project}/items"
                reply = await client.send("POST", path, item, X_Agent_Id=self.agent)
                if reply.status != 201:
                    raise Failed(f"seed item: {reply.status} {reply.body[:300]!r}")
                if n % 4 == 0:
                    await self.decide(client)

        count = self.options.items
        owner = {"owner": "coord", "reason": "load"}
        path = f"/api/projects/{self.project}/stages/make/owner"
        await self.call(self.nodes[0], "PUT", path, owner)
        await asyncio.gather(*(add(c, range(n, count, 8)) for n, c in enumerate(clients)))
        for client in clients:
            client.close()

    async def decide(self, client):
        label = {"detail": self.marker, "recommendation_percent": 50}
        body = {
            "agent_id": self.agent,
            "record_only": True,
            "ref": uuid.uuid4().hex,
            "title": self.marker,
            "options": [{"label": "a", **label}, {"label": "b", **label}],
        }
        owner = {"X_AgentDesk_Decision_Owner": self.capability}
        reply = await client.send("POST", "/api/decisions", body, **owner)
        if reply.status != 202:
            raise Failed(f"decision: {reply.status} {reply.body[:300]!r}")
        return reply.json()["request_id"]

    async def patch(self, node, item):
        path = f"/api/projects/{self.project}/items/{item}"
        before = (await self.call(node, "GET", path))["item"]["revision"]
        body = {"expected_revision": before, "title": f"{self.marker} {uuid.uuid4().hex}"}
        return (await self.call(node, "PATCH", path, body))["item"]["revision"]

    async def preflight(self):
        database = await self.sql.one("SELECT current_database()")
        if not database.startswith("adktest"):
            raise Failed("the database name must start with adktest")
        limit, reserved, used = map(
            int,
            (
                await self.sql.rows(
                    "SELECT current_setting('max_connections'),"
                    " current_setting('superuser_reserved_connections'), COUNT(*)"
                    " FROM pg_stat_activity WHERE backend_type = 'client backend'"
                )
            )[0],
        )
        pool = self.options.pool_max
        steady, boot = 2 * (pool + 1) + 3, math.ceil(2 * 2.5 * pool)
        self.measured["postgres"] = {
            "max_connections": limit,
            "reserved": reserved,
            "in_use_before": used,
            "steady_peak": steady,
            "two_node_boot_peak": boot,
        }
        room = limit - reserved
        self.check("postgres has room for both pools", steady <= room, needed=steady, room=room)
        if steady > room:
            raise Failed("not enough PostgreSQL connections for the load")
        if boot > room:
            print(f"NOTE two nodes booting together may need {boot} of {room}", flush=True)

    async def events(self):
        sockets = {node.name: await Socket.open(node) for node in self.nodes}
        slowest, leaked, extra, hidden, lagging = {}, 0, [], 0, 0
        stage_items = iter(range(self.options.items))
        items = f"/api/projects/{self.project}/items"
        pipeline = f"/api/projects/{self.project}/pipeline"

        async def decision(node, other):
            started = time.monotonic()
            made = await self.decide(self.http[node.name])
            return started, "decision", made, "created", "/api/decision-inbox", made

        async def item(node, other):
            started = time.monotonic()
            revision = await self.patch(node, "i1")
            return started, "project_item", "i1", revision, items + "/i1", revision

        async def board(node, other):
            name, started = f"i{next(stage_items)}", time.monotonic()
            await self.call(node, "POST", f"{items}/{name}/runs", {"stage": "make"})
            return started, "project_item", name, "make", f"{items}/{name}", "make"

        async def stages(node, other):
            now = (await self.call(node, "GET", pipeline))["pipeline"]["revision"]
            body = {
                "definition": self.definition(uuid.uuid4().hex),
                "expected_revision": now,
                "reason": "load",
                "dry_run": False,
            }
            started = time.monotonic()
            await self.call(node, "PUT", pipeline, body)
            return started, "project", self.project, "updated", pipeline, now + 1

        def shows(value, wanted):
            if isinstance(value, dict):
                return any(shows(by, wanted) for by in value.values())
            if isinstance(value, list):
                return any(shows(by, wanted) for by in value)
            return value == wanted and not isinstance(value, bool)

        writes = {"decision": decision, "pipeline": stages, "item": item, "board_stage": board}
        for _ in range(self.options.rounds):
            for node, other in (self.nodes, self.nodes[::-1]):
                for kind, write in writes.items():
                    started, topic, target, value, path, wanted = await write(node, other)
                    own = await self.call(node, "GET", path)
                    hidden += not shows(own, wanted)

                    def matches(frame, topic=topic, target=target, value=value):
                        data = frame.get("data") or {}
                        return (
                            frame["type"] == "dashboard_changed"
                            and (data["topic"], data["id"]) == (topic, target)
                            and value in (data["op"], data["revision"], (data["hint"] or {}).get("board_stage"))
                        )

                    at, payload, frame = await sockets[other.name].until(matches)
                    slowest[kind] = max(slowest.get(kind, 0), at - started)
                    lagging += not shows(await self.call(other, "GET", path), wanted)
                    leaked += self.marker.encode() in payload
                    data = frame["data"]
                    extra += (set(data) - EVENT_FIELDS) | (set(data["hint"] or {}) - HINT_FIELDS)
        shown = {kind: round(seconds * 1000) for kind, seconds in slowest.items()}
        in_time = max(slowest.values()) <= EVENT_LIMIT
        self.check("changes reach the other node within 2 s", in_time, slowest_ms=shown)
        private = not leaked and not extra
        self.check("events carry no title or body", private, leaked=leaked, extra=extra)
        self.check("the writer reads its own change at once", not hidden, stale=hidden)
        self.check("the other node reads the change after its event", not lagging, stale=lagging)
        await self.rollback(sockets)
        for each in sockets.values():
            each.close()

    async def rollback(self, sockets):
        await self.quiet(sockets.values())
        made = quoted(str(uuid.uuid4()))
        await self.sql.rows(
            f"""BEGIN;
            INSERT INTO decision_requests (request_id, requester_agent_id, logical_channel_id,
                target_channel_id, request_ref, idempotency_key, payload_sha256,
                capability_sha256, title, context, record_only)
            VALUES ({made}, 'load', '1', '1', {made}, {made}, '', '', 'title', 'body', TRUE);
            UPDATE project_items SET title = 'undone', revision = revision + 1
                WHERE project_id = {quoted(self.project)} AND id = 'i2';
            UPDATE projects SET pipeline_revision = pipeline_revision, revision = revision + 1
                WHERE id = {quoted(self.project)};
            ROLLBACK"""
        )
        revision = await self.patch(self.nodes[0], "i3")
        unwanted = []
        for each in sockets.values():
            while True:
                _, _, frame = await each.until(lambda frame: frame["type"] == "dashboard_changed")
                if (frame["data"]["id"], frame["data"]["revision"]) == ("i3", revision):
                    break
                unwanted.append(frame["data"])
        self.check("a rolled back change makes no event", not unwanted, events=unwanted)

    async def quiet(self, sockets, still=1.0):
        deadline = time.monotonic() + 60
        while time.monotonic() < deadline:
            for each in sockets:
                each.drain()
            await asyncio.sleep(still)
            if not any(
                frame["type"].startswith("dashboard_") for each in sockets for *_, frame in each.drain()
            ):
                return
        raise Failed("the test nodes never became quiet")

    async def notify(self, count, size, watching):
        for start in range(0, count, 100):
            last = f"n{uuid.uuid4().hex}"
            amount = min(100, count - start)
            await self.sql.rows(
                "SELECT COUNT(adk_notify_dashboard('source', CASE WHEN n = "
                f"{amount} THEN '{last}' ELSE n || repeat('x', {size}) END, NULL, 'updated',"
                f" NULL, NULL)) FROM generate_series(1, {amount}) n"
            )
            await watching.until(lambda frame, last=last: (frame.get("data") or {}).get("id") == last)

    async def resync(self):
        def told(reason):
            return lambda frame: (
                frame["type"] == "dashboard_resync" and frame["data"] == {"reason": reason}
            )

        for node in self.nodes:
            live = await Socket.open(node)
            await self.notify(1, 0, live)
            cursor = live.last_id
            await self.notify(300, 0, live)
            again = await Socket.open(node, since=cursor)
            _, _, first = await again.until(lambda frame: True)
            again.close()
            self.check(f"history gap is told on {node.name}", told("history_gap")(first))
            again = await Socket.open(node, since=live.last_id)
            await self.notify(1, 0, again)
            missed = [frame for *_, frame in again.drain() if frame["type"] == "dashboard_resync"]
            again.close()
            self.check(f"a current cursor needs no resync on {node.name}", not missed)

            slow = await Socket.open(node, slow=True)
            await self.notify(self.options.flood, 7000, live)
            slow.resume()
            await slow.until(told("client_lagged"))
            slow.close()
            live.close()
            self.check(f"a slow client is told on {node.name}", True)

        sockets = [await Socket.open(node) for node in self.nodes]
        await self.sql.rows(
            "SELECT pg_terminate_backend(pid) FROM pg_stat_activity"
            " WHERE datname = current_database() AND application_name = 'agentdesk-pg-wakeup'"
        )
        for each in sockets:
            await each.until(told("listener_reconnected"))
        await self.notify(1, 0, sockets[0])
        await sockets[1].until(lambda frame: frame["type"] == "dashboard_changed")
        self.check("a reconnected listener is told on both nodes and keeps relaying", True)
        if self.options.restart_b:
            node, live = self.nodes[1], sockets[1]
            restarted = await asyncio.create_subprocess_shell(self.options.restart_b)
            if await restarted.wait():
                raise Failed("the restart command failed")
            node.pid = read_pid(self.options.pid_b)
            self.connections.owner.clear()
            self.http[node.name].close()
            again = await Socket.open(node, since=live.last_id)
            _, _, first = await again.until(lambda frame: True)
            again.close()
            self.check("a restarted server is told", told("server_restarted")(first))
        for each in sockets:
            each.close()

    def paths(self):
        project = f"/api/projects/{self.project}"
        return {
            "projects": "/api/projects",
            "items": f"{project}/items?limit=100",
            "decisions": "/api/decision-inbox",
            "users": "/api/users",
            "workspaces": "/api/workspaces",
            "project": project,
            "pipeline": f"{project}/pipeline",
            "revisions": f"{project}/pipeline/revisions",
            "item": f"{project}/items/i1",
            "calendar": "/api/calendar/entries?from=2026-12-24&to=2026-12-31",
        }

    async def burst(self):
        crowd = self.options.connections
        clients = {node.name: [Http(node) for _ in range(crowd)] for node in self.nodes}
        warm = [client.send("GET", "/api/auth/session") for each in clients.values() for client in each]
        await asyncio.gather(*warm)
        counted = {}
        paths = self.paths()
        async with self.measuring("burst") as replies:
            for name, marker in SHARED_QUERIES.items():
                for group in ([self.nodes[0]], [self.nodes[1]], self.nodes):
                    await self.sql.rows(
                        "SELECT adk_notify_dashboard(topic, 'burst', NULL, 'updated', NULL, NULL)"
                        " FROM unnest(ARRAY['project', 'decision', 'user']) topic"
                    )
                    await asyncio.sleep(0.15)
                    calls = (
                        "SELECT COALESCE(SUM(calls), 0) FROM pg_stat_statements"
                        f" WHERE query LIKE {quoted(marker)}"
                    )
                    before = int(await self.sql.one(calls))
                    asked = [c.send("GET", paths[name]) for n in group for c in clients[n.name]]
                    replies += [(name, reply) for reply in await asyncio.gather(*asked)]
                    counted.setdefault(name, []).append(int(await self.sql.one(calls)) - before)
        for each in clients.values():
            for client in each:
                client.close()
        once = all(count == [1, 1, 2] for count in counted.values())
        self.check(f"{crowd} equal reads cost one query per node", once, a_b_both=counted)
        self.limits("burst")

    def limits(self, name):
        found = self.measured[name]
        codes, slow = found["codes"], found["p95_ms"]
        self.check(f"{name}: p95 stays under {P95_LIMIT_MS} ms", slow <= P95_LIMIT_MS, p95_ms=slow)
        self.check(f"{name}: every read is answered", set(codes) <= {200, 304}, codes=codes)
        if all(node.pid for node in self.nodes):
            used = found["connections"]["dashboard"]
            names = [node.name for node in self.nodes]
            most = max(used.get(node, 0) for node in names)
            passed = most <= DASHBOARD_CONNECTIONS
            self.check(f"{name}: at most 4 dashboard connections per node", passed, used=used)

    async def crowd(self):
        viewers = []
        for node in self.nodes:
            for _ in range(self.options.connections):
                viewers.append(Viewer(Http(node), await Socket.open(node), self.paths()))
        return viewers

    async def storm(self):
        viewers = await self.crowd()
        async with self.measuring("storm") as replies:
            opening = [viewer.revalidate(replies) for viewer in viewers]
            await asyncio.gather(*opening)
            for viewer in viewers:
                viewer.follow(replies)
            finish, turn, changes = time.monotonic() + self.options.storm_seconds, 0, 0
            while time.monotonic() < finish:
                node = self.nodes[turn % 2]
                if turn % 4 == 3:
                    await self.decide(self.http[node.name])
                else:
                    await self.patch(node, f"i{turn % 20}")
                turn, changes = turn + 1, changes + 1
                await asyncio.sleep(0.4)
            await asyncio.sleep(1.5)
            for viewer in viewers:
                await viewer.settle()
        self.measured["storm"]["changes"] = changes
        self.limits("storm")
        stale = 0
        for node in self.nodes:
            truth = await self.call(node, "GET", self.paths()["items"])
            for viewer in viewers:
                if viewer.http.node is node:
                    stale += viewer.bodies["items"] != truth
        self.check("every viewer ends on the newest list", not stale, stale=stale)
        for viewer in viewers:
            viewer.close()

    async def idle(self):
        viewers = await self.crowd()
        await self.quiet([viewer.socket for viewer in viewers], 3.0)
        ignored = []
        await asyncio.gather(*(viewer.revalidate(ignored) for viewer in viewers))
        for viewer in viewers:
            viewer.socket.drain()

        async def stay(viewer, replies):
            begun = time.monotonic()
            for turn in range(self.options.idle_seconds // 10):
                wait = begun + turn * 10 + random.uniform(0, 9) - time.monotonic()
                await asyncio.sleep(max(wait, 0))
                await viewer.revalidate(replies)
            await asyncio.sleep(max(begun + self.options.idle_seconds - time.monotonic(), 0))

        async with self.measuring("idle") as replies:
            await asyncio.gather(*(stay(viewer, replies) for viewer in viewers))
        events = Counter(
            frame["data"].get("topic", frame["type"])
            for viewer in viewers
            for *_, frame in viewer.socket.drain()
            if frame["type"].startswith("dashboard_")
        )
        fresh = Counter(name for name, reply in replies if reply.status == 200)
        seconds = self.options.idle_seconds
        quiet = not fresh and not events
        self.check(f"{seconds} s without a change gives no 200", quiet, fresh=dict(fresh), events=dict(events))
        self.limits("idle")
        for viewer in viewers:
            viewer.close()

    async def message(self):
        started = time.monotonic()
        made = await self.sql.one(
            "INSERT INTO message_outbox (target, content) VALUES ('channel:1', 'load') RETURNING id"
        )
        while time.monotonic() < started + 30:
            if await self.sql.one(f"SELECT status FROM message_outbox WHERE id = {made}") not in (
                "pending",
                "processing",
            ):
                return round(time.monotonic() - started, 2)
            await asyncio.sleep(0.02)
        return math.inf

    @contextlib.asynccontextmanager
    async def locked(self, table):
        async with Sql(self.options.database) as lock:
            await lock.rows(f"BEGIN; LOCK TABLE {table} IN ACCESS EXCLUSIVE MODE")
            yield

    async def rested(self):
        names = {node.name for node in self.nodes}
        deadline = time.monotonic() + 60
        while time.monotonic() < deadline:
            async with self.measuring("before_seats"):
                await asyncio.sleep(1)
            if names.isdisjoint(self.connections.dashboard):
                return
        raise Failed("the project engine never finished its round")

    async def seats(self):
        node, other = self.nodes
        await self.rested()
        usual = await self.message()
        clients = [Http(node) for _ in range(self.options.connections)]
        async with self.measuring("busy_reads") as replies, self.locked("dashboard_users"):
            held = [
                asyncio.create_task(clients[n].send("GET", f"/api/users?n={n}"))
                for n in range(DASHBOARD_CONNECTIONS)
            ]
            await asyncio.sleep(0.3)
            asked = [clients[4].send("GET", "/api/decision-inbox?status=all"), self.message()]
            refused, handled = await asyncio.gather(*asked)
            replies.append(("decisions", refused))
            elsewhere = await Http(other).send("GET", "/api/decision-inbox?status=all")
        for reply in await asyncio.gather(*held):
            replies.append(("users", reply))
        turned_away = is_busy(refused) and refused.seconds < SEAT_WAIT + 1
        self.check("a read without a seat gets dashboard_busy", turned_away, status=refused.status)
        served = elsewhere.status == 200
        self.check("the other node still answers", served, status=elsewhere.status)
        self.check("messages move while reads hold every seat", handled < MESSAGE_LIMIT, usual_s=usual, busy_s=handled)

        items = f"/api/projects/{self.project}/items"
        async with self.measuring("busy_writes") as replies:
            async with self.locked("project_items"):
                writes = []
                for n, client in enumerate(clients):
                    item = {"id": f"w{n}", "title": self.marker}
                    asked = client.send("POST", items, item, X_Agent_Id=self.agent)
                    writes.append(asyncio.create_task(asked))
                await asyncio.sleep(0.3)
                handled = await self.message()
                await asyncio.sleep(max(0, SEAT_WAIT + 0.5 - handled))
            replies += [("write", reply) for reply in await asyncio.gather(*writes)]
        found = self.measured["busy_writes"]
        busy = sum(is_busy(reply) for _, reply in replies)
        used = found["connections"]["dashboard"].get(node.name)
        limited = used is None or used <= DASHBOARD_CONNECTIONS
        self.check("writes hold at most 4 connections", limited, used=used, codes=found["codes"])
        self.check("writes without a seat get dashboard_busy", busy >= len(clients) - 4, busy=busy)
        self.check("messages move while writes hold every seat", handled < MESSAGE_LIMIT, usual_s=usual, busy_s=handled)
        for client in clients:
            client.close()

    async def owner_role(self):
        for body in ({"expected_revision": 1, "role": "member"}, {"role": "owner"}):
            reply = await self.http["a"].send("PATCH", "/api/users/u_owner", body)
            if reply.status < 400:
                break
        users = (await self.call(self.nodes[1], "GET", "/api/users"))["users"]
        roles = [user["role"] for user in users if user["id"] == "u_owner"]
        kept = reply.status >= 400 and roles == ["owner"]
        self.check("a request without the owner session cannot change the owner role", kept, status=reply.status, roles=roles)


def is_busy(reply):
    if reply.status != 503 or "retry-after" not in reply.headers:
        return False
    return reply.json().get("context", {}).get("reason") == "dashboard_busy"


class Viewer:
    topics = {
        "decision": ("decisions",),
        "project_item": ("items", "project", "item"),
        "project": ("project", "pipeline", "items"),
        "user": ("users",),
    }

    def __init__(self, http, live, paths):
        self.http, self.socket, self.paths = http, live, paths
        self.tags, self.bodies, self.wanted, self.working = {}, {}, set(), None

    async def revalidate(self, replies, names=None):
        for name in names or self.paths:
            known = {"If_None_Match": self.tags[name]} if name in self.tags else {}
            reply = await self.http.send("GET", self.paths[name], **known)
            replies.append((name, reply))
            if reply.status == 200:
                self.bodies[name] = reply.json()
                if tag := reply.headers.get("etag"):
                    self.tags[name] = tag

    def follow(self, replies):
        async def refresh():
            await asyncio.sleep(random.uniform(0, 1))
            while self.wanted:
                names, self.wanted = self.wanted, set()
                await self.revalidate(replies, names)

        def on_frame(frame):
            if frame["type"] == "dashboard_changed":
                self.wanted.update(self.topics.get(frame["data"]["topic"], ()))
            elif frame["type"] == "dashboard_resync":
                self.wanted.update(self.paths)
            if self.wanted and (self.working is None or self.working.done()):
                self.working = asyncio.create_task(refresh())

        self.socket.on_frame = on_frame

    async def settle(self):
        if self.working:
            await self.working

    def close(self):
        self.socket.close()
        self.http.close()


PHASES = {
    "events": Load.events,
    "owner": Load.owner_role,
    "burst": Load.burst,
    "storm": Load.storm,
    "seats": Load.seats,
    "resync": Load.resync,
    "idle": Load.idle,
}


def read_pid(source):
    if not source:
        return None
    return int(source if source.isdigit() else Path(source).read_text())


async def measure(options):
    token = os.environ.get("DASHBOARD_LOAD_TOKEN")
    options.database = os.environ["DATABASE_URL"]
    nodes = [
        Node("a", options.node_a, read_pid(options.pid_a), token),
        Node("b", options.node_b, read_pid(options.pid_b), token),
    ]
    async with Sql(options.database) as sql, Sql(options.database) as watcher:
        load = Load(options, nodes, sql, watcher)
        await load.preflight()
        await load.seed()
        for name in options.only or PHASES:
            started = time.monotonic()
            try:
                await PHASES[name](load)
            except Failed as error:
                load.check(f"{name} finished", False, error=error)
            print(f"---- {name} {time.monotonic() - started:.1f} s", flush=True)
    return {"checks": load.checks, "measured": load.measured}


def main():
    parser = argparse.ArgumentParser(
        description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter
    )
    parser.add_argument("node_a", help="first node, such as http://127.0.0.1:18991")
    parser.add_argument("node_b", help="second node on the same database")
    parser.add_argument("--connections", type=int, default=100, help="viewers per node")
    parser.add_argument("--pool-max", type=int, default=28, help="database.pool_max of each node")
    parser.add_argument("--pid-a", help="process id or pid file, for CPU and connection counts")
    parser.add_argument("--pid-b", help="process id or pid file, for CPU and connection counts")
    parser.add_argument("--restart-b", help="shell command that restarts the second node and waits")
    parser.add_argument("--workspace", default="lab")
    parser.add_argument("--tool", default="write")
    parser.add_argument("--items", type=int, default=200)
    parser.add_argument("--rounds", type=int, default=5)
    parser.add_argument("--flood", type=int, default=2000, help="7 KB events sent past a slow client")
    parser.add_argument("--storm-seconds", type=int, default=15)
    parser.add_argument("--idle-seconds", type=int, default=60)
    parser.add_argument("--only", action="append", choices=PHASES, help="run only this phase")
    parser.add_argument("--output", type=Path, help="write the result as JSON")
    options = parser.parse_args()
    try:
        result = asyncio.run(measure(options))
    except Failed as error:
        sys.exit(f"FAIL {error}")
    print(json.dumps(result["measured"], indent=2))
    if options.output:
        options.output.write_text(json.dumps(result, indent=2, default=str) + "\n")
    failed = [check["name"] for check in result["checks"] if not check["passed"]]
    if failed:
        sys.exit(f"FAIL {len(failed)} of {len(result['checks'])} checks")
    print(f"PASS {len(result['checks'])} checks")


if __name__ == "__main__":
    main()
