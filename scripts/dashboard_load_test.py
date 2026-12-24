"""Measure two isolated dashboard nodes on Linux using an extracted PR CI libtest executable.

Requires Python 3.11+, aiohttp 3.x, psycopg 3.x and PostgreSQL 15+ with
pg_stat_statements (initdb and postgres on PATH). Supply only a fixture token
via stdin, or omit --token-stdin for an ephemeral generated one. Both provided
loopback addresses must be unoccupied: never attach to an existing server.
The report contains observations, not request/response bodies or credentials.
Run inside WSL with an artifact containing this regression. For example:
  python3 scripts/dashboard_load_test.py --node-a http://127.0.0.1:18791 \
    --node-b http://127.0.0.1:18792 --artifact "$TEST_EXE" --artifact-sha256 "$VERIFIED_SHA256"
No Rust build, live provider, message send, existing server or existing database is used.
"""

import argparse
import asyncio
import contextlib
import datetime
import hashlib
import json
import math
import os
import re
import secrets
import signal
import sys
import tempfile
import time
from collections import Counter
from pathlib import Path


TEST = "server::dashboard_reads::tests::two_nodes_relay_commits_not_rollbacks_for_decisions_stages_and_tasks_pg"
ROLES = ("bench_a", "bench_b")
LIST_SQL = "select id, name, role, color, discord_user_id, revision from dashboard_users%"
TOPICS = (
    ("decision", "created"),
    ("project", "created"),
    ("project_item", "created"),
    ("project_item", "updated"),
    ("my_task", "created"),
)
CLIENTS = 100
MAX_FRAME = 64 * 1024
DEADLINE = 240
PRIVATE_DB_PORT = 25447
SCENARIOS = (
    "events_before",
    "cold_100",
    "quiet_minute",
    "events_after",
    "inflight",
    "owner_role",
    "capacity",
    "client_lagged",
    "history_gap",
    "server_restarted",
    "listener_reconnected",
)


class Check(Exception):
    pass


def require(condition, label):
    if not condition:
        raise Check(label)


def port(address):
    match = re.fullmatch(r"http://127\.0\.0\.1:(\d{5})", address)
    if not match or not 18791 <= int(match[1]) <= 18806:
        raise argparse.ArgumentTypeError("expected a literal http://127.0.0.1 dev port, 18791..18806")
    return int(match[1])


def credentials(read_stdin):
    if not read_stdin:
        return secrets.token_hex(32)
    token = sys.stdin.readline(258).rstrip("\r\n")
    require(re.fullmatch(r"[!-~]{24,256}", token), "invalid fixture credential")
    return token


async def stop(process, grace=5):
    if process is None:
        return
    if process.returncode is None and process.stdin:
        process.stdin.close()
    if process.returncode is None and not process.stdin:
        with contextlib.suppress(ProcessLookupError):
            process.send_signal(signal.SIGINT)
    try:
        await asyncio.wait_for(process.wait(), grace)
    except TimeoutError:
        with contextlib.suppress(ProcessLookupError):
            process.kill()
        await process.wait()


class Node:
    def __init__(self, label, port_number, root, env, artifact, token):
        self.label, self.port, self.root = label, port_number, root
        self.base = f"http://127.0.0.1:{port_number}"
        self.artifact = artifact
        self.env = {**env, "ADK_ISOLATED_DASHBOARD_BENCH": str(root), "ADK_DASHBOARD_BENCH_NODE": label}
        self.headers = {"Authorization": "Bearer " + token, "Origin": self.base}
        self.process = None

    async def start(self):
        self.process = await asyncio.create_subprocess_exec(
            self.artifact,
            "--exact",
            TEST,
            "--test-threads=1",
            "--nocapture",
            cwd=self.root,
            env=self.env,
            stdin=asyncio.subprocess.PIPE,
            stdout=asyncio.subprocess.PIPE,
            stderr=asyncio.subprocess.DEVNULL,
        )
        ready = await self.read(100)
        require(ready == {"ready": self.process.pid, "port": self.port}, "fixture identity mismatch")

    async def read(self, limit=8):
        async with asyncio.timeout(limit):
            while line := await self.process.stdout.readline():
                if line.startswith(b"DASH_FIXTURE "):
                    return json.loads(line[13:])
        raise Check("fixture exited before acknowledgement")

    async def command(self, op):
        require(self.process.returncode is None, "fixture is not live")
        self.process.stdin.write(op.encode("ascii") + b"\n")
        await self.process.stdin.drain()
        return await self.read()

    async def close(self):
        await stop(self.process)

    def cpu(self):
        row = Path(f"/proc/{self.process.pid}/stat").read_text().rsplit(") ", 1)[1].split()
        return (int(row[11]) + int(row[12])) / os.sysconf("SC_CLK_TCK")

    async def http(self, http, method="GET", path="/api/users", extra=None, body=None):
        require(self.process and self.process.returncode is None, "fixture exited")
        start = time.monotonic_ns()
        async with http.request(
            method,
            self.base + path,
            json=body,
            allow_redirects=False,
            headers={**self.headers, **(extra or {})},
        ) as response:
            raw = await bounded_body(response)
            data = json.loads(raw) if raw else None
            return (
                response.status,
                response.headers.get("ETag"),
                data,
                (time.monotonic_ns() - start) / 1e6,
                response.headers.get("Retry-After"),
            )

    async def socket(self, http, cursor=None):
        require(self.process and self.process.returncode is None, "fixture exited")
        headers = dict(self.headers)
        if cursor:
            headers["Last-Event-Id"] = cursor
        ws = await asyncio.wait_for(
            http.ws_connect(self.base + "/ws", headers=headers, max_msg_size=MAX_FRAME), 5
        )
        try:
            require((await frame(ws))["type"] == "connected", "missing WS greeting")
            return ws
        except BaseException:
            await ws.close()
            raise


async def bounded_body(response):
    data = bytearray()
    async for chunk in response.content.iter_chunked(8192):
        data.extend(chunk)
        require(len(data) <= MAX_FRAME, "unexpected response size")
    return data


async def frame(ws, seconds=2):
    async with asyncio.timeout(seconds):
        return await ws.receive_json()


async def matched(ws, valid, timeout=2):
    async with asyncio.timeout(timeout):
        for _ in range(300):
            event = await frame(ws, timeout)
            if valid(event):
                return event
    raise Check("matching WS frame missing")


def private_file(path, contents):
    with path.open("x", encoding="utf-8") as stream:
        os.fchmod(stream.fileno(), 0o600)
        stream.write(contents)


class Rig:
    def __init__(self, args, root, token):
        self.root = root
        self.env = {
            "HOME": str(root),
            "PATH": os.environ["PATH"],
            "LANG": "C",
            "LC_ALL": "C",
            "TMPDIR": str(root),
            "TZ": "UTC",
        }
        self.nodes = [
            Node(k, p, root, self.env, args.artifact, token)
            for k, p in zip(("a", "b"), (args.node_a, args.node_b))
        ]
        self.db_password = {k: secrets.token_hex(32) for k in ("admin", "a", "b")}
        self.pg = self.db = None
        self.sockets = []

    async def setup(self, token):
        import psycopg

        require(
            not any(k.startswith("PG") or k == "DATABASE_URL" for k in os.environ),
            "remove inherited PostgreSQL connection settings before running",
        )
        sock = self.root / "socket"
        sock.mkdir(mode=0o700)
        data = self.root / "pgdata"
        cfg = {n.label: n.port for n in self.nodes} | {
            "token": token,
            "database_credentials": self.db_password,
        }
        private_file(self.root / "fixture.json", json.dumps(cfg))
        pwfile = self.root / "bootstrap.pw"
        private_file(pwfile, self.db_password["admin"] + "\n")
        init = await asyncio.create_subprocess_exec(
            "initdb",
            "-D",
            data,
            "-U",
            "bench_admin",
            "--auth-local=scram-sha-256",
            "--pwfile",
            pwfile,
            "--auth-host=reject",
            "--encoding=UTF8",
            "--no-locale",
            env=self.env,
            stdout=asyncio.subprocess.DEVNULL,
            stderr=asyncio.subprocess.DEVNULL,
        )
        try:
            require(await asyncio.wait_for(init.wait(), 35) == 0, "private initdb failed")
        finally:
            await stop(init)
            pwfile.unlink(missing_ok=True)
        self.pg = await asyncio.create_subprocess_exec(
            "postgres",
            "-D",
            data,
            "-k",
            sock,
            "-h",
            "",
            "-p",
            str(PRIVATE_DB_PORT),
            "-c",
            "max_connections=64",
            "-c",
            "shared_preload_libraries=pg_stat_statements",
            env=self.env,
            stdout=asyncio.subprocess.DEVNULL,
            stderr=asyncio.subprocess.DEVNULL,
        )

        async def connect(database):
            return await psycopg.AsyncConnection.connect(
                dbname=database,
                host=str(sock),
                port=PRIVATE_DB_PORT,
                user="bench_admin",
                password=self.db_password["admin"],
                passfile=os.devnull,
                application_name="bench_observer",
                autocommit=True,
                connect_timeout=3,
                options="-c statement_timeout=8000 -c lock_timeout=5000",
            )

        async with asyncio.timeout(12):
            while True:
                require(self.pg.returncode is None, "private PG failed to start")
                try:
                    self.db = await connect("postgres")
                    break
                except psycopg.OperationalError:
                    await asyncio.sleep(0.1)
        for name, role in zip(("a", "b"), ROLES):
            await self.db.execute(
                psycopg.sql.SQL("CREATE ROLE {} LOGIN PASSWORD {}").format(
                    psycopg.sql.Identifier(role), psycopg.sql.Literal(self.db_password[name])
                )
            )
        await self.db.execute("CREATE DATABASE dash_bench")
        await self.db.close()
        self.db = await connect("dash_bench")
        await self.db.execute("CREATE EXTENSION pg_stat_statements")
        await self.nodes[0].start()
        await self.db.execute("GRANT SELECT ON ALL TABLES IN SCHEMA public TO bench_a, bench_b")
        await self.db.execute(
            "GRANT INSERT, UPDATE ON decision_requests, projects, project_items, my_tasks, "
            "dashboard_users, user_sessions, agents, intake_outbox, intake_session_owners TO bench_a, bench_b"
        )
        await self.db.execute("GRANT USAGE, SELECT ON ALL SEQUENCES IN SCHEMA public TO bench_a, bench_b")
        await self.nodes[1].start()
        capacity, reserved, used = await self.row(
            "SELECT current_setting('max_connections')::int, "
            "current_setting('superuser_reserved_connections')::int + "
            "COALESCE(nullif(current_setting('reserved_connections',true),'')::int,0), "
            "count(*) FROM pg_stat_activity WHERE backend_type='client backend'"
        )
        free = capacity - reserved - used
        need = math.ceil(2.5 * 8) * 2 + 6
        require(free >= need, "insufficient isolated PG budget")
        self.cookie = secrets.token_hex(32)
        await self.db.execute(
            "INSERT INTO user_sessions(token_hash,user_id,discord_user_id,secure,expires_at) "
            "VALUES(%s,'u_owner','42',false,now()+interval '30 days')",
            (hashlib.sha256(self.cookie.encode()).hexdigest(),),
        )
        return {
            "pg_max": capacity,
            "pg_reserved": reserved,
            "pg_used": used,
            "pg_free": free,
            "per_node_pool_max": 8,
            "required_headroom": need,
            "clients": CLIENTS,
        }

    async def row(self, sql, params=()):
        return await (await self.db.execute(sql, params)).fetchone()

    async def counts(self):
        result = {}
        for role in ROLES:
            (n,) = await self.row(
                "SELECT coalesce(sum(calls),0) FROM pg_stat_statements s JOIN pg_roles r ON r.oid=s.userid "
                "WHERE s.dbid=(SELECT oid FROM pg_database WHERE datname=current_database()) "
                "AND r.rolname=%s AND lower(s.query) LIKE %s",
                (role, LIST_SQL),
            )
            result[role] = int(n)
        return result

    async def activity(self):
        cur = await self.db.execute(
            "SELECT usename,count(*),count(*) FILTER(WHERE state='active' AND lower(query) LIKE %s),"
            "count(*) FILTER(WHERE wait_event_type='Lock' AND state='active' AND lower(query) LIKE %s),"
            "count(*) FILTER(WHERE application_name=usename),"
            "count(*) FILTER(WHERE application_name=usename AND state='active') "
            "FROM pg_stat_activity WHERE datname=current_database() AND usename=ANY(%s) GROUP BY usename",
            (LIST_SQL, LIST_SQL, list(ROLES)),
        )
        return {row[0]: row[1:] for row in await cur.fetchall()}

    async def close(self):
        await asyncio.gather(*(s.close() for s in self.sockets), return_exceptions=True)
        try:
            await asyncio.gather(*(n.close() for n in self.nodes))
        finally:
            try:
                if self.db:
                    await self.db.close()
            finally:
                await stop(self.pg)


def percentile95(values):
    return round(sorted(values)[math.ceil(len(values) * 0.95) - 1], 2)


async def evidence(fn, report, name):
    try:
        detail = await fn()
        report[name] = {"status": "PASS", **(detail or {})}
    except Exception as error:
        report[name] = {
            "status": "FAIL",
            "reason": str(error) if isinstance(error, Check) else type(error).__name__,
        }
        if isinstance(error, Observation):
            report[name].update(error.details)


class Observation(Check):
    def __init__(self, label, **details):
        super().__init__(label)
        self.details = details


def observed(condition, description, **details):
    if not condition:
        raise Observation(description, **details)
    return details


async def events(rig, http, reverse):
    writer, peer = rig.nodes[::-1] if reverse else rig.nodes
    ws = await peer.socket(http)
    try:
        undone = await writer.command("rollback")
        start = time.monotonic()
        done = await writer.command("commit")
        times = []
        seen = []
        async with asyncio.timeout(2):
            while len(seen) < len(TOPICS):
                event = await frame(ws)
                if event.get("type") == "dashboard_resync":
                    continue
                data = event["data"]
                require(
                    event["type"] == "dashboard_changed" and data["id"] != undone,
                    "rollback emitted or wrong event kind",
                )
                require(
                    data["id"] == done
                    and set(data) == {"topic", "id", "project_id", "op", "revision", "hint"},
                    "wrong commit identity or private field exposed",
                )
                idx = len(seen)
                expected = {"board_stage": "$todo" if idx == 2 else "review"} if idx in (2, 3) else None
                require(data["hint"] == expected, "unexpected nested fields")
                require((data["topic"], data["op"]) == TOPICS[idx], "wrong event order or topic")
                times.append(round((time.monotonic() - start) * 1000, 2))
                seen.append(data["topic"])
        return observed(
            max(times) <= 2000,
            "commit to WS exceeds 2s",
            writer=writer.label,
            receiver=peer.label,
            topics=seen,
            transaction_start_to_ws_upper_ms=times,
            rollback_events=0,
        )
    finally:
        await ws.close()


async def cold(rig, http):
    barrier = asyncio.Event()
    opening = []

    async def open_one(n):
        ws = await n.socket(http)
        rig.sockets.append(ws)

    for batch in range(0, CLIENTS, 10):
        await asyncio.gather(*(open_one(rig.nodes[i % 2]) for i in range(batch, batch + 10)))
    before = await rig.counts()
    cpu = [n.cpu() for n in rig.nodes]
    peaks = {role: [0, 0, 0, 0, 0] for role in ROLES}
    finish = asyncio.Event()

    async def sample():
        while True:
            for role, snapshot in (await rig.activity()).items():
                peaks[role] = [max(old, new) for old, new in zip(peaks[role], snapshot, strict=True)]
            if finish.is_set():
                break
            try:
                await asyncio.wait_for(finish.wait(), 0.025)
            except TimeoutError:
                pass

    async def client(n):
        await barrier.wait()
        return await n.http(http, path="/api/users?phase=cold")

    monitor = asyncio.create_task(sample())
    try:
        opening = [asyncio.create_task(client(rig.nodes[i % 2])) for i in range(CLIENTS)]
        await asyncio.sleep(0)
        start = time.monotonic()
        barrier.set()
        replies = await asyncio.gather(*opening)
        elapsed = time.monotonic() - start
        cpu_ms = [round((n.cpu() - old) * 1000, 2) for n, old in zip(rig.nodes, cpu)]
    finally:
        finish.set()
        await monitor
        for task in opening:
            task.cancel()
        await asyncio.gather(*opening, return_exceptions=True)
    after = await rig.counts()
    detail = {}
    ok = True
    for i, role in enumerate(ROLES):
        rows = replies[i::2]
        counts = Counter(r[0] for r in rows)
        times = [r[3] for r in rows]
        p95 = percentile95(times)
        queries = after[role] - before[role]
        coherent = all(
            r[2]
            and any(u.get("id") == "u_owner" and u.get("role") == "owner" for u in r[2].get("users", []))
            for r in rows
        )
        ok &= (
            counts == {200: CLIENTS // 2}
            and coherent
            and p95 <= 500
            and queries == 1
            and max(peaks[role][1], peaks[role][3], peaks[role][4]) <= 4
        )
        detail[role] = {
            "http": dict(counts),
            "list_selects": queries,
            "p95_ms": p95,
            "cpu_ms": cpu_ms[i],
            "cpu_one_core_percent": round(cpu_ms[i] / (10 * elapsed), 2),
            "observed_total_pg_connections": peaks[role][0],
            "observed_peak_active_list_queries": peaks[role][1],
            "observed_open_node_pool_connections": peaks[role][3],
            "observed_active_node_pool_connections": peaks[role][4],
        }
    return observed(
        ok,
        "cold load target missed",
        sockets=len(rig.sockets),
        nodes=detail,
        sample_period_ms=25,
        elapsed_ms=round(elapsed * 1000, 2),
        p95_limit_ms=500,
        active_list_query_limit=4,
    )


async def quiet(rig, http):
    require(
        len(rig.sockets) == CLIENTS and not any(ws.closed for ws in rig.sockets), "missing live clients"
    )
    first = await asyncio.gather(*(n.http(http, path="/api/users?phase=cold") for n in rig.nodes))
    etags = [r[1] for r in first]
    require(all(r[0] == 200 and r[1] for r in first), "missing reference ETag")
    counts = [Counter(), Counter()]
    before = await rig.counts()
    cpu = [n.cpu() for n in rig.nodes]
    peaks = {r: 0 for r in ROLES}
    start = time.monotonic()
    for second in range(1, 61):
        await asyncio.sleep(max(0, start + second - time.monotonic()))
        rows = await asyncio.gather(
            *(
                n.http(http, path="/api/users?phase=cold", extra={"If-None-Match": etag})
                for n, etag in zip(rig.nodes, etags)
            )
        )
        for counter, row in zip(counts, rows):
            counter[row[0]] += 1
        for role, snapshot in (await rig.activity()).items():
            peaks[role] = max(peaks[role], snapshot[0])
    await rig.nodes[0].command("mark")
    await rig.nodes[1].command("mark")

    async def live(ws):
        msg = await frame(ws)
        return msg["type"] == "fixture_marker"

    alive = sum(await asyncio.gather(*(live(ws) for ws in rig.sockets)))
    after = await rig.counts()
    return observed(
        all(c == {304: 60} for c in counts) and alive == CLIENTS,
        "quiet window changed",
        elapsed_s=round(time.monotonic() - start, 2),
        conditional_GETs=[dict(c) for c in counts],
        live_ws=alive,
        list_selects={r: after[r] - before[r] for r in ROLES},
        process_cpu_ms={r: round(1000 * (n.cpu() - base), 2) for r, n, base in zip(ROLES, rig.nodes, cpu)},
        sampled_total_pg_connections=peaks,
        fresh_200=sum(c[200] for c in counts),
    )


async def owner(rig, http):
    node = rig.nodes[0]
    cookie = {"Cookie": "adk_user_session=" + rig.cookie}
    status, _, before, *_ = await node.http(http)
    require(status == 200, "owner preflight failed")
    user = next(u for u in before["users"] if u["id"] == "u_owner")
    payload = {"expected_revision": user["revision"], "role": "member"}
    denied, _, refusal, *_ = await node.http(
        http, "PATCH", "/api/users/u_owner", extra=cookie, body=payload
    )
    _, _, again, *_ = await node.http(http)
    unchanged = next(u for u in again["users"] if u["id"] == "u_owner")
    require(
        denied == 400 and refusal["context"]["reason"] == "invalid_body" and unchanged == user,
        "owner role refusal or state incorrect",
    )
    ok, _, _, *_ = await node.http(
        http,
        "PATCH",
        "/api/users/u_owner",
        extra=cookie,
        body={"expected_revision": user["revision"], "name": "load-fixture-owner"},
    )
    status, _, fresh, *_ = await node.http(http)
    require(
        ok == 200
        and status == 200
        and any(
            u["id"] == "u_owner" and u["role"] == "owner" and u["name"] == "load-fixture-owner"
            for u in fresh["users"]
        ),
        "authorized write/readback failed",
    )
    return {"attempt": denied, "authorized_control": ok, "immediate_readback": True}


async def inflight(node):
    await node.command("inflight")
    result = await node.command("change")
    return observed(result == [1, 2, 2, 2], "stale value retained", old_new_cached_computations=result)


async def capacity(rig, http):
    node = rig.nodes[0]
    tasks = []
    import psycopg

    locker = await psycopg.AsyncConnection.connect(
        host=str(rig.root / "socket"),
        port=PRIVATE_DB_PORT,
        dbname="dash_bench",
        user="bench_admin",
        password=rig.db_password["admin"],
        passfile=os.devnull,
        connect_timeout=3,
        options="-c statement_timeout=6000 -c idle_in_transaction_session_timeout=12000",
    )
    try:
        await locker.execute("LOCK TABLE dashboard_users IN ACCESS EXCLUSIVE MODE")
        for i in range(4):
            tasks.append(asyncio.create_task(node.http(http, path=f"/api/users?seat={i}")))
        async with asyncio.timeout(4):
            while (await rig.activity()).get(ROLES[0], (0, 0, 0))[2] != 4:
                await asyncio.sleep(0.025)
        miss = asyncio.create_task(node.http(http, path="/api/users?seat=busy"))
        tasks.append(miss)
        started = time.monotonic()
        processed = await node.command("message")
        message_ms = round((time.monotonic() - started) * 1000, 2)
        refused = await miss
        blocked = (await rig.activity())[ROLES[0]][2]
    finally:
        await locker.close()
        answers = await asyncio.gather(*tasks, return_exceptions=True)
    reason = (refused[2] or {}).get("context", {}).get("reason")
    return observed(
        processed is True
        and blocked == 4
        and refused[0] == 503
        and reason == "dashboard_busy"
        and refused[4] == "1"
        and all(isinstance(r, tuple) and r[0] == 200 for r in answers[:4]),
        "seat isolation failed",
        occupied_list_connections=blocked,
        overflow_http=refused[0],
        retry_after=refused[4],
        intake_claim_to_done=processed,
        intake_ms=message_ms,
    )


async def loss(rig, http, report):
    node = rig.nodes[1]

    async def expect(ws, reason):
        event = await frame(ws, 5)
        require(
            event.get("type") == "dashboard_resync" and event.get("data") == {"reason": reason},
            "wrong resync reason",
        )
        return {"wire_reason": reason}

    async def lag():
        ws = await node.socket(http)
        try:
            await node.command("burst")
            return await expect(ws, "client_lagged")
        finally:
            await ws.close()

    async def replay(reason):
        live = await node.socket(http)
        try:
            await node.command("mark")
            cursor = (await matched(live, lambda e: e["type"] == "fixture_marker"))["id"]
        finally:
            await live.close()
        if reason == "history_gap":
            await node.command("burst")
        else:
            await node.close()
            await node.start()
        ws = await node.socket(http, cursor)
        try:
            return await expect(ws, reason)
        finally:
            await ws.close()

    await evidence(lag, report, "client_lagged")
    await evidence(lambda: replay("history_gap"), report, "history_gap")
    await evidence(lambda: replay("server_restarted"), report, "server_restarted")

    async def reconnect():
        ws = await node.socket(http)
        try:
            (targets,) = await rig.row(
                "SELECT array_agg(pid) FROM pg_stat_activity WHERE datname=current_database() "
                "AND usename='bench_b' AND application_name='agentdesk-pg-wakeup'"
            )
            require(targets and len(targets) == 1, "fixture listener not unique")
            (closed,) = await rig.row(
                "SELECT pg_terminate_backend(pid) FROM pg_stat_activity "
                "WHERE datname=current_database() AND usename='bench_b' AND application_name='agentdesk-pg-wakeup' AND pid=%s",
                (targets[0],),
            )
            require(closed, "fixture listener did not disconnect")
            return await expect(ws, "listener_reconnected")
        finally:
            await ws.close()

    await evidence(reconnect, report, "listener_reconnected")


async def run(args, token, report):
    import aiohttp

    loop = asyncio.get_running_loop()
    loop.add_signal_handler(signal.SIGTERM, asyncio.current_task().cancel)

    with tempfile.TemporaryDirectory(prefix="adk-dash-bench-") as tmp:
        rig = Rig(args, Path(tmp).resolve(), token)
        try:
            async with asyncio.timeout(DEADLINE):
                report["preflight"] = await rig.setup(token)
                timeout = aiohttp.ClientTimeout(total=8, connect=4)
                trace = aiohttp.TraceConfig()

                async def reject_redirect(*args):
                    raise Check("fixture redirects are forbidden")

                trace.on_request_redirect.append(reject_redirect)
                async with aiohttp.ClientSession(
                    timeout=timeout,
                    trust_env=False,
                    trace_configs=[trace],
                    cookie_jar=aiohttp.DummyCookieJar(),
                    connector=aiohttp.TCPConnector(limit=200),
                ) as http:
                    await evidence(lambda: events(rig, http, False), report, "events_before")
                    await evidence(lambda: cold(rig, http), report, "cold_100")
                    await evidence(lambda: quiet(rig, http), report, "quiet_minute")
                    await asyncio.gather(*(ws.close() for ws in rig.sockets))
                    rig.sockets.clear()
                    await evidence(lambda: events(rig, http, True), report, "events_after")
                    await evidence(lambda: inflight(rig.nodes[0]), report, "inflight")
                    await evidence(lambda: owner(rig, http), report, "owner_role")
                    await evidence(lambda: capacity(rig, http), report, "capacity")
                    await loss(rig, http, report)
        finally:
            try:
                await rig.close()
            finally:
                loop.remove_signal_handler(signal.SIGTERM)


def main():
    parser = argparse.ArgumentParser(
        description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter
    )
    parser.add_argument(
        "--artifact",
        required=True,
        type=Path,
        help="trusted executable from the PR's Linux libtest archive",
    )
    parser.add_argument(
        "--artifact-sha256", required=True, help="expected SHA-256 of the extracted test executable"
    )
    parser.add_argument("--node-a", required=True, type=port)
    parser.add_argument("--node-b", required=True, type=port)
    parser.add_argument(
        "--token-stdin",
        action="store_true",
        help="read one ephemeral fixture bearer instead of generating one",
    )
    args = parser.parse_args()
    report = {name: {"status": "NOT_MEASURED"} for name in SCENARIOS}
    report["started_utc"] = datetime.datetime.now(datetime.UTC).isoformat()
    try:
        require(args.node_a != args.node_b, "node addresses must differ")
        require(sys.platform == "linux" and os.getuid() != 0, "non-root Linux fixture required")
        require(os.sys.version_info >= (3, 11), "Python 3.11 or newer required")
        args.artifact = args.artifact.resolve(strict=True)
        require(
            args.artifact.is_file() and os.access(args.artifact, os.X_OK), "CI test executable required"
        )
        with args.artifact.open("rb") as artifact:
            actual = hashlib.file_digest(artifact, "sha256").hexdigest()
        require(
            re.fullmatch(r"[a-f0-9]{64}", args.artifact_sha256) and actual == args.artifact_sha256,
            "CI artifact digest mismatch",
        )
        report["artifact_sha256"] = actual
        asyncio.run(run(args, credentials(args.token_stdin), report))
    except (Exception, KeyboardInterrupt, asyncio.CancelledError) as error:
        report["stopped"] = str(error) if isinstance(error, Check) else type(error).__name__
    report["finished_utc"] = datetime.datetime.now(datetime.UTC).isoformat()
    print(json.dumps(report, sort_keys=True, indent=2))
    return int("stopped" in report or any(report[name]["status"] != "PASS" for name in SCENARIOS))


if __name__ == "__main__":
    raise SystemExit(main())
