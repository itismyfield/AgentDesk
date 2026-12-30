"""Exercise a verified native package without using the operator's home or services."""
from __future__ import annotations

import argparse
import asyncio
from contextlib import asynccontextmanager, suppress
from datetime import datetime, timedelta, timezone
import errno
from http.client import HTTPConnection
import json
import os
from pathlib import Path
import shlex
import shutil
import signal
import socket
import subprocess
import sys
import tarfile
import tempfile
import traceback
import uuid
import zipfile

from e2e.tui_relay.message_text import visible_message, visible_messages
from install_runtime_assets import install as install_assets
from package_release import sha256
from verify_release_artifacts import (
    LINUX, PREPARATION, PREVIOUS_COMMIT, PREVIOUS_VERSION, PUBLISH_TARGETS, SCENARIOS,
    _verify_archive, previous_source,
)

ROOT = Path(__file__).resolve().parents[1]
FIXTURES = ROOT / "tests/fixtures"
CHANNEL = "940487400000001"
CATEGORY = "940487400000008"
GUILD = "940487400000009"
AGENT = "candidate"
AGENTS = f"/agents/{AGENT}"


class VerificationError(ValueError):
    pass


class ApiError(Exception):
    def __init__(self, status, payload):
        self.status = status
        body = payload if isinstance(payload, dict) else {}
        code = body.get("code")
        reason = body.get("reason")
        if reason is None and isinstance(body.get("context"), dict):
            reason = body["context"].get("reason")
        if reason is None and body.get("error") == "provider runtime is not ready":
            reason = "provider_runtime_not_ready"
        detail = f"HTTP {status}"
        if code in ("config", "conflict", "database", "dispatch", "discord", "internal", "not_found",
                    "policy", "queue", "settings", "validation"):
            detail += f" code={code}"
        if reason in ("provider_runtime_not_ready", "database_unavailable", "runtime_unavailable",
                      "agent_not_found", "transcript_not_found", "invalid_body", "invalid_query",
                      "invalid_events", "invalid_cursor", "after_requires_channel"):
            detail += f" reason={reason}"
        super().__init__(detail)


def require(ok, reason):
    if not ok:
        raise VerificationError(reason)


def failure(error, phase="cleanup"):
    detail = type(error).__name__
    if isinstance(error, VerificationError):
        detail = str(error)
    elif isinstance(error, OSError) and error.errno is not None:
        detail += f" errno={error.errno} {errno.errorcode.get(error.errno, '')}"
    else:
        if isinstance(error, ApiError):
            detail += f" {error}"
        elif type(getattr(error, "status", None)) is int:
            detail += f" HTTP {error.status}"
        where = [f"{frame.f_code.co_name}:{line}" for frame, line in traceback.walk_tb(error.__traceback__)
                 if frame.f_code.co_filename == __file__]
        detail = " ".join([detail, *where[-2:]])
    return f"{failure(error.__context__)} -> {phase} {detail}" if error.__context__ else detail


def write(path, value):
    path.write_text(json.dumps(value), encoding="utf-8")


def run(*args, env, cwd, timeout=30, capture=True):
    command = Path(args[0]).name
    if command == "bash" and Path(args[1]).name == "dev-instance.sh":
        command = f"dev-instance.sh {args[2]}"
    elif command in ("agentdesk", "agentdesk.exe", "previous", "git"):
        command += f" {args[1]}"
    elif command == "pg_ctl":
        command += " start" if "start" in args else " stop"
    output = subprocess.PIPE if capture else subprocess.DEVNULL
    try:
        result = subprocess.run(args, check=True, cwd=cwd, env=env, stdin=subprocess.DEVNULL,
                                stdout=output, stderr=output, timeout=timeout, text=True)
        return result.stdout.strip() if capture else ""
    except subprocess.CalledProcessError as error:
        reason = f"{command} exit={error.returncode}"
        if command.startswith("dev-instance.sh "):
            with suppress(ValueError, TypeError):
                match json.loads(error.stdout):
                    case {"status": "REJECTED", "diagnostic": str(why)}:
                        reason += f" REJECTED {why}"
                    case {"status": status} as result if status in ("REJECTED", "HOLD", "DEFERRED_BUSY", "TIMEOUT", "FAILED", "BLOCKED_BINARY"):
                        reason += f" {status}"
                        if type(result.get("child_exit")) is int:
                            reason += f" child_exit={result['child_exit']}"
    except subprocess.TimeoutExpired:
        reason = f"{command} timeout={timeout}s"
    except OSError as error:
        reason = f"{command} {failure(error)}"
    if command == "dev-instance.sh up" and (diagnostic := cwd / "job.failure").is_file():
        reason += f" ({diagnostic.read_text()})"
    raise VerificationError(reason)


def isolated(home):
    home.mkdir(parents=True, exist_ok=True)
    env = {key: os.environ[key] for key in ("SystemRoot", "WINDIR", "COMSPEC") if key in os.environ}
    return dict(env, HOME=str(home), USERPROFILE=str(home), APPDATA=str(home),
                LOCALAPPDATA=str(home), TMPDIR=str(home), TMP=str(home), TEMP=str(home),
                AGENTDESK_ROOT_DIR=str(home), XDG_CONFIG_HOME=str(home),
                PATH=os.pathsep.join((str(Path(sys.executable).parent), os.defpath)),
                LANG="C.UTF-8", LC_ALL="C.UTF-8")


def install(directory, destination, target, commit, version):
    archive, = [*directory.glob("agentdesk-*.tar.gz"), *directory.glob("agentdesk-*.zip")]
    actual, digest = _verify_archive(archive, commit, version, profile="release-fast")
    require(actual == target, "unexpected native target")
    prefix = archive.name.removesuffix(".tar.gz").removesuffix(".zip")
    if archive.suffix == ".zip":
        with zipfile.ZipFile(archive) as bundle:
            bundle.extractall(destination, members=[m for m in bundle.infolist() if not m.is_dir()])
        binary = destination / prefix / "agentdesk.exe"
    else:
        with tarfile.open(archive) as bundle:
            bundle.extractall(destination, members=[m for m in bundle if m.isfile()], filter="data")
        binary = destination / prefix / "agentdesk"
    require((binary.parent / "VERSION").read_text().strip() == version, "installed VERSION")
    return binary, digest


def free_port():
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]


def provision(package, home):
    install_assets(package, home)
    shutil.copytree(package / "dashboard/dist", home / "dashboard/dist", dirs_exist_ok=True)


async def stop_native_server(child, home, env):
    async def stopped():
        if child.poll() is None:
            return False
        if os.name == "posix":
            with suppress(ProcessLookupError):
                os.killpg(child.pid, 0)
                return False
        return True

    child.terminate()
    try:
        await until(stopped, 15)
    except TimeoutError:
        if os.name == "posix":
            try:
                names = run("pgrep", "-l", "-g", str(child.pid), cwd=home, env=env, timeout=3)
            finally:
                with suppress(ProcessLookupError):
                    os.killpg(child.pid, signal.SIGKILL)
        else:
            names = "agentdesk"
            child.kill()
        raise VerificationError(f"dcserver stop timeout: {' '.join(names.split())}")


async def native_start(binary, home, env):
    print("native: install assets", flush=True)
    provision(binary.parent, home)
    pg = Path(os.environ["PGBIN"]) if os.environ.get("PGBIN") else Path(shutil.which("initdb")).parent
    env = dict(env, PATH=str(pg) + os.pathsep + env["PATH"])
    data = home / "pg"
    print("native: initdb", flush=True)
    run(pg / "initdb", "-D", data, "-U", "candidate", "--auth=trust", "--no-locale", cwd=home, env=env)
    port = free_port()
    control = [pg / "pg_ctl", "-D", data, "-w", "-t", "25"]
    try:
        print("native: pg_ctl start", flush=True)
        run(*control, "start", "-l", home / "postgres.log",
            "-o", f"-p {port} -h 127.0.0.1 -c unix_socket_directories=", cwd=home, env=env, capture=False)
        api = free_port()
        config = home / "agentdesk.yaml"
        write(config, dict(server=dict(host="127.0.0.1", port=api), database=dict(enabled=True),
                           data=dict(dir=str(home / "data")), agents=[], github=dict(repos=[])))
        child_env = dict(env, AGENTDESK_CONFIG=str(config),
                         DATABASE_URL=f"postgres://candidate@127.0.0.1:{port}/postgres")
        print("native: dcserver start", flush=True)
        with subprocess.Popen([binary, "dcserver"], cwd=home, env=child_env,
                              start_new_session=os.name == "posix", stdin=subprocess.DEVNULL,
                              stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL) as child:
            try:
                async def health():
                    require(child.poll() is None, f"agentdesk dcserver exit={child.returncode}")
                    http = HTTPConnection("127.0.0.1", api, timeout=3)
                    try:
                        http.request("GET", "/api/health")
                        body = json.load(http.getresponse())
                        return body["server_up"] and body["db"] and body["version"]
                    except ConnectionError:
                        return False
                    finally:
                        http.close()
                print("native: GET /api/health", flush=True)
                return await until(health, 60)
            finally:
                print("native: dcserver stop", flush=True)
                await stop_native_server(child, home, env)
    finally:
        if (data / "postmaster.pid").exists():
            print("native: pg_ctl stop", flush=True)
            run(*control, "stop", "-m", "fast", cwd=home, env=env)


def rollback_commit(commit):
    added = run("git", "diff", "--name-only", "--no-renames", "--diff-filter=A",
                PREVIOUS_COMMIT, commit, "--", ":(glob)migrations/postgres/*.sql", cwd=ROOT, env=os.environ)
    return commit if added else PREVIOUS_COMMIT


def instance(tmp, tree, stage, candidate, previous, hc, python=sys.executable):
    from dev_instance.manifest import child_environment, resource_plan

    case = tmp / str(SCENARIOS.index(stage))
    env = isolated(case)
    dev = ["bash", ROOT / "scripts/dev-instance.sh"]
    who = ["--instance", str(uuid.uuid4())]
    pg = Path(run("pg_config", "--bindir", env=env, cwd=case))
    profile = case / "profile.json"
    write(profile, dict(name="tui-live", schema_version=1, category_id=CATEGORY,
                        bots=dict(claude="101", codex="102", driver="103"),
                        channels=[CHANNEL, "940487400000011"], features=dict(routines=True)))
    resources = case / "resources.json"
    job = case / "job.json"
    manifest = json.loads(run(*dev, "prepare", tree, *who, "--profile", profile, env=env, cwd=case))
    try:
        write(resources, dict(postgres_bin=str(pg / "postgres"), initdb_bin=str(pg / "initdb"),
                              psql_bin=str(pg / "psql"), hc_bin=str(hc), pg_pool=4, pg_reserve=1,
                              max_aux=resource_plan(child_environment(manifest, {}))[0],
                              startup_timeout=30, stop_grace=15))
        rollback = rollback_commit(manifest["head"]) if stage == "rollback_guard" else None
        write(job, dict(stage=stage, candidate=str(candidate), previous=str(previous), rollback_commit=rollback, pg=str(pg),
                        db=manifest["postgres"], api=manifest["api"], root=manifest["root"], hc=str(hc)))
        launcher = tree / "target/debug/agentdesk"
        launcher.parent.mkdir(parents=True, exist_ok=True)
        command = shlex.join([python, str(Path(__file__).resolve()), "--instance-job", str(job)])
        launcher.write_text("#!/bin/sh\nexec " + command + "\n")
        launcher.chmod(0o700)
        result = run(*dev, "up", *who, "--head", manifest["head"], "--binary-sha256", sha256(launcher),
                     "--resources", resources, "--wall-timeout", "110", "--stop-grace", "15",
                     env=env, cwd=case, timeout=150)
        require(json.loads(result)["child_exit"] == 0, "isolated gateway failed")
        return rollback
    finally:
        run(*dev, "down", *who, env=env, cwd=case, timeout=45)


class Receiver:
    def __init__(self):
        self.messages = {}
        self.deliveries = {}
        self.next_id = 940487400000021

    def user(self, token):
        bot = str(940487400000030 + ["provider", "command", "notify"].index(token.removeprefix("Bot ")))
        return dict(id=bot, username="candidate", bot=True, discriminator="0", avatar=None, flags=0,
                    public_flags=0, system=False, mfa_enabled=False)

    async def gateway(self, request):
        from aiohttp import web
        ws = web.WebSocketResponse()
        await ws.prepare(request)
        await ws.send_json(dict(op=10, d=dict(heartbeat_interval=1000)))
        async for message in ws:
            frame = message.json()
            if frame["op"] == 1:
                await ws.send_json(dict(op=11, d=None))
            if frame["op"] == 2:
                user = self.user(frame["d"]["token"])
                ready = dict(v=10, user=user, guilds=[dict(id=GUILD, unavailable=True)],
                             session_id=str(uuid.uuid4()), resume_gateway_url=self.url,
                             application=dict(id=user["id"], flags=0), shard=[0, 1])
                await ws.send_json(dict(op=0, t="READY", s=1, d=ready))
        return ws

    async def receive(self, request):
        from aiohttp import web
        path = request.path.removeprefix("/api/v10/")
        if path == "gateway":
            return web.json_response(dict(url=self.url))
        if not request.headers.get("Authorization"):
            raise web.HTTPNotFound()
        user = self.user(request.headers["Authorization"])
        channel = dict(id=CHANNEL, type=0, guild_id=GUILD, name="candidate", parent_id=CATEGORY)
        category = dict(id=CATEGORY, type=4, guild_id=GUILD, name="verification")
        role = dict(id=GUILD, name="@everyone", permissions="68608", color=0, colors=dict(primary_color=0),
                    hoist=False, position=0, managed=False, mentionable=False)
        replies = {
            "users/@me": user, "users/@me/guilds": [dict(id=GUILD, name="test", icon=None,
                                                         owner=False, permissions="0", features=[])],
            "oauth2/applications/@me": dict(id=user["id"], name="test", description="", owner=user,
                                            bot_public=False, bot_require_code_grant=False,
                                            verify_key="test", rpc_origins=[], integration_types_config={}),
            f"guilds/{GUILD}": dict(id=GUILD, name="test", owner_id="940487400000002", verification_level=0,
                                   default_message_notifications=0, explicit_content_filter=0, roles=[role],
                                   emojis=[], features=[], mfa_level=0, system_channel_flags=0, premium_tier=0,
                                   preferred_locale="ko", nsfw_level=0, stickers=[], premium_progress_bar_enabled=False),
            f"guilds/{GUILD}/members/{user['id']}": dict(user=user, roles=[], deaf=False, mute=False, flags=0),
            f"guilds/{GUILD}/channels": [channel, category],
            f"guilds/{GUILD}/threads/active": dict(threads=[], members=[], has_more=False),
            f"channels/{CHANNEL}": channel, f"channels/{CATEGORY}": category,
        }
        if path in replies:
            return web.json_response(replies[path])
        if path.endswith("/commands"):
            return web.json_response([])
        if path.endswith("/typing") or "/reactions/" in path:
            return web.Response(status=204)
        messages = f"channels/{CHANNEL}/messages"
        if path == messages and request.method == "GET":
            limit = int(request.query.get("limit", 50))
            if "after" in request.query:
                after = int(request.query["after"])
                page = [row for mid, row in self.messages.items() if int(mid) > after][:limit]
                return web.json_response(page[::-1])
            before = int(request.query.get("before", self.next_id))
            page = [row for mid, row in reversed(self.messages.items()) if int(mid) < before]
            return web.json_response(page[:limit])
        mid = path.removeprefix(messages + "/")
        if path == messages and request.method == "POST":
            mid = str(self.next_id)
            self.next_id += 1
            self.messages[mid] = dict(id=mid, channel_id=CHANNEL, author=user, content="", type=0,
                                      timestamp=datetime.now(timezone.utc).isoformat(), edited_timestamp=None,
                                      tts=False, mention_everyone=False, mentions=[], mention_roles=[],
                                      attachments=[], embeds=[], pinned=False, components=[], flags=0)
        if mid not in self.messages:
            raise web.HTTPNotFound()
        if request.method == "DELETE":
            del self.messages[mid]
            return web.Response(status=204)
        if request.method in ("POST", "PATCH"):
            body = await request.json()
            if "content" in body or "embeds" in body:
                row = self.messages[mid]
                row.update({key: body[key] for key in ("content", "embeds") if key in body})
                self.deliveries.setdefault(mid, set()).add(visible_message(row)["content"])
        return web.json_response(self.messages[mid])

    def texts(self):
        return {mid: visible_message(row)["content"] for mid, row in self.messages.items()}

    def count(self, token):
        received = sum(max(text.count(token) for text in edits) for edits in self.deliveries.values())
        visible = sum(text.count(token) for text in self.texts().values())
        require(received <= 1, "duplicate reply")
        return visible


async def until(check, seconds=30):
    async with asyncio.timeout(seconds):
        while not (result := await check()):
            await asyncio.sleep(0.15)
        return result


def select(row, *fields):
    return {key: row[key] for key in fields}


class Trial:
    def __init__(self, job, site, client, receiver):
        import yaml
        self.job = job
        self.stage = job["stage"]
        self.kind = dict(clean_restore="claude", upgrade_once="codex").get(self.stage, "antigravity")
        self.client = client
        self.receiver = receiver
        self.site = site
        self.shared = site.parent.parent
        self.origin = job["api"]["self_url"]
        self.candidate = Path(job["candidate"])
        self.previous = Path(job["previous"])
        self.installed = None
        self.boot = 0
        self.config = site / "agentdesk.yaml"
        self.db = job["db"]
        host = site / "run/hc.sock"
        for folder in ("bin", "work", "run", "home", "tmp", "data", "routines", "codex-home", "claude-config"):
            (site / folder).mkdir(parents=True, exist_ok=True)
        (site / "bin/hc").symlink_to(job["hc"])
        provider = site / "bin" / ("agy" if self.kind == "antigravity" else self.kind)
        self.env = dict(isolated(site / "home"), PATH=f"{site}/bin:/usr/bin:/bin",
                        SHELL="/bin/bash", TERM="xterm-256color", RUST_MIN_STACK="8388608",
                        HC_SOCKET=str(host), XDG_RUNTIME_DIR=str(site / "run"), TMPDIR=str(site / "tmp"), TMUX_TMPDIR=str(site / "tmp"),
                        AGENTDESK_CONFIG=str(self.config), AGENTDESK_ROOT_DIR=str(site),
                        AGENTDESK_DISCORD_API_BASE_URL=receiver.url.replace("ws:", "http:").removesuffix("/gateway"),
                        AGENTDESK_CODEX_PATH=str(site / "bin/codex"), CODEX_HOME=str(site / "codex-home"),
                        AGENTDESK_CLAUDE_PATH=str(site / "bin/claude"), CLAUDE_CONFIG_DIR=str(site / "claude-config"),
                        AGENTDESK_AGY_PATH=str(site / "bin/agy"), AGENTDESK_INSTANCE_ID="single-node",
                        DATABASE_URL=f"postgres://{self.db['role']}@127.0.0.1:{self.db['port']}/{self.db['database']}")
        _, source = (FIXTURES / "hc_t14_fake_provider.py").read_text().split("\n", 1)
        provider.write_text(f'#!{sys.executable}\n' +
                            source.replace("__ROOT__", repr(str(site))).replace(
                                "__CASE__", repr(str(site))).replace("__PROVIDER__", repr(self.kind)))
        provider.chmod(0o700)
        fixture = yaml.safe_load((FIXTURES / "pipeline/store.yaml").read_text())
        self.pipeline = fixture["pipelines"]["checked"]
        fixture["workspaces"]["lab"].update(decision_agent=AGENT, tools_dir=str(site / "work"))
        (site / "prompt.md").write_text("Answer the current message.")
        channel = dict(id=CHANNEL, name="candidate", runtime="tui", workspace=str(site / "work"),
                       prompt_file=str(site / "prompt.md"))
        self.settings = dict(
            server=dict(host="127.0.0.1", port=job["api"]["port"]),
            cluster=dict(instance_id="single-node"), database=dict(enabled=True, pool_max=4, foreground_reserve=1),
            data=dict(dir=str(site / "data")),
            github=dict(repos=[], sync_interval_minutes=0), workspaces=fixture["workspaces"], projects=fixture["projects"],
            discord=dict(guild_id=GUILD, owner_id=940487400000002, bots=dict(
                provider=dict(provider=self.kind, token="provider"), command=dict(token="command"),
                notify=dict(token="notify"))),
            providers={self.kind: dict(runtime="tui")}, agy_acp=dict(enabled=self.kind == "antigravity"),
            agents=[dict(id=AGENT, name="Initial", provider=self.kind, channel=channel)],
            routines=dict(enabled=self.stage != "upgrade_once", tick_interval_secs=1,
                          startup_grace_secs=0, dir=str(site / "routines")),
            session_hosts=dict(herdr_core=dict(default_endpoint="local", channels={CHANNEL: "local"},
                               endpoints=dict(local=dict(execution_node="single-node", socket_path=str(host))))))
        self.name = f"Release {self.kind}"
        self.ask = f"question-{uuid.uuid4().hex}"
        self.answer = f"reply-{uuid.uuid4().hex}"
        self.scheduled = f"scheduled-{uuid.uuid4().hex}"
        self.delivered = f"delivered-{uuid.uuid4().hex}"

    def write_config(self, binary):
        settings = self.settings
        if binary == self.previous:
            agent = settings["agents"][0].copy()
            agent["channels"] = {self.kind: agent.pop("channel")}
            settings = dict(settings, agents=[agent])
        write(self.config, settings)

    async def api(self, path, body=None, method=None):
        headers = {"Origin": self.origin, "X-Agent-Id": AGENT}
        async with self.client.request(method or ("POST" if body else "GET"), self.origin + "/api" + path,
                                       json=body, headers=headers, allow_redirects=False) as reply:
            if reply.status >= 400:
                payload = None
                with suppress(ValueError, LookupError, RecursionError):
                    payload = await reply.json(content_type=None)
                raise ApiError(reply.status, payload)
            return await reply.json()

    @asynccontextmanager
    async def serve(self, binary):
        from aiohttp import ClientConnectionError
        self.boot += 1
        if binary in (self.candidate, self.previous) and self.installed != binary:
            provision(binary.parent, self.site)
            self.write_config(binary)
            self.installed = binary
        write(self.site / "script.json", dict(agentdesk=str(binary), endpoint=self.origin, steps={
            self.ask: dict(answer=self.answer), self.scheduled: dict(answer=self.delivered)}))
        version = run(binary, "--version", cwd=self.site, env=self.env)
        child = await asyncio.create_subprocess_exec(binary, "dcserver", cwd=self.site / "work", env=self.env,
                                                     stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL)
        try:
            state = "no health response"

            async def ready():
                nonlocal state
                require(child.returncode is None, f"agentdesk dcserver exit={child.returncode}")
                try:
                    detail = await self.api("/health/detail")
                except ClientConnectionError:
                    return False
                except ApiError as error:
                    if error.status != 503:
                        raise
                    state = str(error)
                    return False
                require(version == f"agentdesk {detail['version']}", "server version")
                recovered = detail.get("fully_recovered") is True
                connected = any(p["name"] == self.kind and p["connected"] for p in detail["providers"])
                accepts = any(
                    row["provider"] == self.kind and row["channel_id"] == CHANNEL and row["accepts"]
                    for row in detail["tui_o_writer_readiness"])
                state = f"db={bool(detail['db'])} recovered={recovered} connected={connected} accepts={accepts}"
                return detail["db"] and recovered and connected and accepts
            try:
                await until(ready)
            except TimeoutError as error:
                source = "previous" if binary == self.previous else "candidate" if binary == self.candidate else "rollback"
                raise VerificationError(f"{source} boot {self.boot} readiness timeout ({state})") from error
            yield
        finally:
            if child.returncode is None:
                child.terminate()
                try:
                    await asyncio.wait_for(child.wait(), 15)
                except asyncio.TimeoutError:
                    child.kill()
                    await child.wait()
                    raise
        require(child.returncode == 0, "unclean shutdown")

    async def turns(self, prompt):
        rows = (await self.api(AGENTS + "/transcripts"))["transcripts"]
        return [select(row, "id", "turn_id", "session_key", "channel_id", "agent_id", "provider",
                       "user_message", "assistant_message") for row in rows if prompt in row["user_message"]]

    async def ask_once(self, prompt, answer):
        started = await self.api(AGENTS + "/turn/start", dict(prompt=prompt, channel_id=CHANNEL, origin_id=prompt))
        require(started["ok"] and started["channel_id"] == CHANNEL, "turn rejected")

        async def replied():
            return self.receiver.count(answer) and await self.turns(prompt)
        turn, = await until(replied)
        require(turn["turn_id"] == started["turn_id"] and answer in turn["assistant_message"]
                and turn["channel_id"] == CHANNEL and turn["agent_id"] == AGENT
                and turn["provider"] == self.kind and turn["session_key"], "unrelated reply")
        return turn

    async def setup(self):
        require(not (await self.api(AGENTS + "/transcripts"))["transcripts"], "nonempty initial history")
        settings = dict(theme="dark", language="ko", selectedAgent=AGENT)
        await self.api("/settings", settings, "PUT")
        await self.ask_once(self.ask, self.answer)
        if self.stage != "clean_restore":
            project = dict(id="release", name=self.name, workspace_id="lab", decision_agent=AGENT)
            await self.api("/projects", dict(project=project, pipeline=self.pipeline))
            delay = 1 if self.stage == "upgrade_once" else 3600
            due = datetime.now(timezone.utc).replace(microsecond=0) + timedelta(seconds=delay)
            body = dict(agent_id=AGENT, prompt=self.scheduled, next_due_at=due.isoformat(), one_shot=True,
                        name=self.scheduled, post_prompt=False)
            self.routine = (await self.api("/routines", body))["routine"]["id"]
            require(not await self.runs(), "premature run")
        snapshot = await self.snapshot()
        require(snapshot["settings"] == settings and self.receiver.count(self.answer) == 1, "initial state")
        return snapshot

    async def runs(self):
        return (await self.api(f"/routines/{self.routine}/runs"))["runs"]

    async def snapshot(self):
        agent = (await self.api(AGENTS))["agent"]
        turn, = await self.turns(self.ask)
        result = dict(agent=select(agent, "id", "name", "provider"), turn=turn, settings=await self.api("/settings"))
        if self.stage != "clean_restore":
            project = (await self.api("/projects/release"))["project"]
            result["project"] = select(project, "id", "name", "workspace_id", "decision_agent", "pipeline_revision")
            result["pipeline"] = (await self.api("/projects/release/pipeline"))["pipeline"]["definition"]
            routine, = [row for row in (await self.api("/routines"))["routines"] if row["id"] == self.routine]
            result["routine"] = select(routine, "id", "name", "agent_id", "one_shot", "status", "runner",
                                       "script_ref", "next_due_at", "schedule", "checkpoint", "execution_mode")
            require(project["decision_agent"] == routine["agent_id"] == agent["id"] == AGENT
                    and project["name"] == self.name and routine["one_shot"]
                    and project["workspace_id"] == "lab" and result["pipeline"] == self.pipeline,
                    "lost relationships")
        return result

    async def unchanged(self, snapshot):
        require(await self.snapshot() == snapshot, "data changed")
        if self.stage != "restore_backup":
            require(self.receiver.count(self.answer) == 1, "reply replayed")

    async def upgrade(self, before):
        async with self.serve(self.candidate):
            await self.unchanged(before)
            require(not await self.runs(), "premature run")
        due = datetime.fromisoformat(before["routine"]["next_due_at"])
        self.settings["routines"]["enabled"] = True
        self.write_config(self.candidate)
        async with self.serve(self.candidate):
            async def complete():
                runs = await self.runs()
                return runs and runs[0]["status"] == "succeeded" and self.receiver.count(self.delivered)
            await until(complete, 45)
            first, = await self.runs()
            require(first["routine_id"] == self.routine and first["run_spec"]["scheduled_start"] is True
                    and datetime.fromisoformat(first["started_at"]) >= due,
                    "incorrect schedule")
        async with self.serve(self.candidate):
            await asyncio.sleep(2)
            again, = await self.runs()
            require(first["id"] == again["id"] and self.receiver.count(self.delivered) == 1
                    and self.receiver.count(self.answer) == 1, "duplicate execution")

    def backup(self, restore=False):
        database = self.shared / "previous.dump"
        tool = "pg_restore" if restore else "pg_dump"
        flags = ["--exit-on-error", "--no-owner", "--no-acl", str(database)] if restore else ["-Fc", "-f", str(database)]
        run(Path(self.job["pg"]) / tool, "-h", self.job["root"], "-p", str(self.db["port"]), "-U",
            self.db["role"], "-d", self.db["database"], "--no-password", *flags, env=self.env, cwd=self.site)

    async def recover(self, before, incompatible):
        live = self.site / "agentdesk"
        backup = self.site / "previous"
        shutil.copy2(self.candidate, live)
        target = self.previous if incompatible or self.job["rollback_commit"] == PREVIOUS_COMMIT else self.candidate
        shutil.copy2(target, backup)
        record = json.loads((target.parent / "runtime/release-source.json").read_text())
        if not incompatible:
            require(record["repo_head"] == self.job["rollback_commit"], "wrong rollback package")
        flags = json.loads(run(backup, "build-info", env=self.env, cwd=self.site))
        record.update({key: value for key, value in flags.items() if key.startswith("o_ledger_")})
        record["o_tui_writer"] = str(flags["o_tui_writer"]).lower()
        if incompatible:
            source = "923b457be713b5bb1f58075ae5c6c98ddc14a633"
            names = run("git", "ls-tree", "--name-only", f"{source}:migrations/postgres", env=self.env, cwd=ROOT)
            record["repo_head"] = source
            record["latest_postgres_migration"] = max(n for n in names.splitlines() if n.endswith(".sql"))
        runtime = self.site / "runtime"
        runtime.mkdir(exist_ok=True)
        write(runtime / "release-source.json", record)
        broken = self.site / "invalid.yaml"
        broken.write_text("server: [")
        failed = subprocess.run([live, "dcserver"], env=dict(self.env, AGENTDESK_CONFIG=str(broken)),
                                cwd=self.site, capture_output=True, timeout=15)
        require(failed.returncode > 0 and b"invalid.yaml" in failed.stderr, "startup failure not reproduced")
        env = dict(self.env, REPO=str(ROOT), SCRIPT_DIR=str(ROOT / "scripts"), ADK_REL=str(self.site),
                   REL_BINARY=str(live), REL_BINARY_BACKUP=str(backup), PLIST_REL="isolated",
                   REL_PORT=str(self.job["api"]["port"]))
        output = run("bash", "-ec", ROLLBACK, env=env, cwd=self.site)
        if incompatible:
            require("ROLLBACK REFUSED" in output and "Do NOT downgrade" in output
                    and "bootstrap" not in output and backup.exists() and sha256(live) == sha256(self.candidate),
                    "incompatible restart not blocked")
        else:
            require(output.count("bootstrap") == 1 and not backup.exists() and sha256(live) == sha256(target),
                    "compatible binary not restored")
            if target == self.previous:
                self.write_config(target)
            async with self.serve(live):
                await self.unchanged(before)

    async def execute(self):
        snapshot = self.shared / "before.json"
        if self.stage == "restore_backup":
            before = json.loads(snapshot.read_text())
            self.ask, self.routine = before["ask"], before["data"]["routine"]["id"]
            self.backup(restore=True)
            async with self.serve(self.previous):
                await self.unchanged(before["data"])
            return
        async with self.serve(self.candidate if self.stage == "clean_restore" else self.previous):
            before = await self.setup()
        if self.stage == "clean_restore":
            async with self.serve(self.candidate):
                await self.unchanged(before)
                followup = await self.ask_once(self.scheduled, self.delivered)
                require(followup["session_key"] == before["turn"]["session_key"]
                        and followup["turn_id"] != before["turn"]["turn_id"], "lost conversation")
            require(self.receiver.count(self.answer) == self.receiver.count(self.delivered) == 1, "reply count")
            first, = (mid for mid, text in self.receiver.texts().items() if self.answer in text)
            base = self.env["AGENTDESK_DISCORD_API_BASE_URL"]
            async with self.client.get(f"{base}/api/v10/channels/{CHANNEL}/messages", params={"after": first},
                                       headers={"Authorization": "Bot provider"}) as response:
                response.raise_for_status()
                newer = visible_messages(await response.json())
                require(all(int(row["id"]) > int(first) for row in newer)
                        and any(self.delivered in row["content"] for row in newer), "invalid reply history")
        elif self.stage == "upgrade_once":
            await self.upgrade(before)
        else:
            self.backup()
            write(snapshot, dict(ask=self.ask, data=before))
            async with self.serve(self.candidate):
                await self.unchanged(before)
            await self.recover(before, incompatible=True)
            await self.recover(before, incompatible=False)


ROLLBACK = """
source "$SCRIPT_DIR/_defaults.sh"
source "$SCRIPT_DIR/lib/deploy_source.sh"
source "$SCRIPT_DIR/lib/deploy_rollback.sh"
_launchd_domain() { echo isolated; }
tmux() { return 1; }
launchctl() {
    case "$1" in
        print) return 1 ;;
        bootout) return 0 ;;
        bootstrap) echo bootstrap; exit 0 ;;
        *) exit 2 ;;
    esac
}
_rollback_release_binary
"""


async def instance_job(job):
    from aiohttp import ClientSession, ClientTimeout, web
    asyncio.get_running_loop().add_signal_handler(signal.SIGTERM, asyncio.current_task().cancel)
    receiver = Receiver()
    app = web.Application()
    app.router.add_get("/gateway", receiver.gateway)
    app.router.add_route("*", "/{tail:.*}", receiver.receive)
    runner = web.AppRunner(app, shutdown_timeout=1)
    await runner.setup()
    try:
        await web.TCPSite(runner, "127.0.0.1", 0).start()
        receiver.url = f"ws://127.0.0.1:{runner.addresses[0][1]}/gateway"
        async with ClientSession(timeout=ClientTimeout(total=10)) as client:
            trial = Trial(json.loads(job.read_text()), job.parent / "site", client, receiver)
            owner = await asyncio.create_subprocess_exec(
                sys.executable, "-I", ROOT / "tests/e2e/hc_owner.py", trial.site / "bin/hc",
                env=trial.env, cwd=trial.site / "work", stdin=subprocess.PIPE)
            try:
                async def started():
                    require(owner.returncode is None, "session host exited")
                    return Path(trial.env["HC_SOCKET"]).is_socket()
                await until(started)
                await trial.execute()
            finally:
                owner.stdin.close()
                require(await owner.wait() == 0, "session host cleanup")
    finally:
        await runner.cleanup()


def verify(args, tmp, report, mark):
    env = isolated(tmp / "native")
    mark("install")
    candidate, report["sha256"] = install(args.directory, tmp / "new", args.target, args.commit, args.version)
    mark("start")
    if os.name == "nt" and args.target == "x86_64-pc-windows-msvc":
        print("native: prepare PostgreSQL workspace", flush=True)
        shell = Path(env["SystemRoot"]) / "System32/WindowsPowerShell/v1.0/powershell.exe"
        run(shell, "-NoProfile", "-NonInteractive", "-Command",
            "$sid = [System.Security.Principal.WindowsIdentity]::GetCurrent().User.Value; "
            r"& $env:SystemRoot\System32\icacls.exe . /grant ('*' + $sid + ':(OI)(CI)M'); exit $LASTEXITCODE",
            cwd=tmp, env=env, capture=False)
    boot_version = (json.loads(run(candidate, "build-info", cwd=candidate.parent, env=env))["version"]
                    if args.target == LINUX else asyncio.run(native_start(candidate, tmp / "native", env)))
    mark("version")
    version = run(candidate, "--version", cwd=candidate.parent, env=env)
    require(version == f"agentdesk {args.version}" and boot_version == args.version, "wrong native version")
    if args.target != LINUX:
        for label in PREPARATION + SCENARIOS:
            mark(label, "not_run")
        return
    mark("comparison")
    require(args.commit != PREVIOUS_COMMIT and args.previous is not None, "missing previous build")
    run("git", "merge-base", "--is-ancestor", PREVIOUS_COMMIT, args.commit, cwd=ROOT, env=env)
    previous, digest = install(args.previous, tmp / "old", LINUX, PREVIOUS_COMMIT, PREVIOUS_VERSION)
    report["previous"] = previous_source(digest)
    require(run(previous, "--version", env=env, cwd=previous.parent) == f"agentdesk {PREVIOUS_VERSION}",
            "wrong previous version")
    mark("environment")
    tree = tmp / "tree"
    run("git", "clone", "--quiet", "--shared", "--sparse", ROOT, tree, env=env, cwd=tmp)
    require(run("git", "rev-parse", "HEAD", cwd=tree, env=env) == args.commit, "checkout mismatch")
    hc = Path(os.environ["ADK_TEST_HC_BIN"]).resolve(strict=True)
    for stage in SCENARIOS:
        mark(stage)
        rollback = instance(tmp, tree, stage, candidate, previous, hc)
        if stage == "rollback_guard":
            report["rollback_commit"] = rollback


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("directory", type=Path)
    parser.add_argument("--commit", required=True)
    parser.add_argument("--version", required=True)
    parser.add_argument("--target", choices=PUBLISH_TARGETS, required=True)
    parser.add_argument("--previous", type=Path)
    args = parser.parse_args()
    results = []
    report = dict(target=args.target, commit=args.commit, version=args.version, sha256=None,
                  run=os.environ["GITHUB_RUN_ID"], previous=None, rollback_commit=None, stages=results)
    output = args.directory / f"candidate-{args.target}.json"

    def mark(label, status="failed"):
        if results and results[-1][1] == "failed":
            results[-1][1] = "pass"
        results.append([label, status])
        print(f"{args.target} {args.version} {label} {status if status == 'not_run' else 'running'}", flush=True)
        save()

    def save():
        try:
            write(output, report)
        except OSError as error:
            parser.exit(1, f"{args.target} {args.version} report failed ({failure(error, 'report')})\n")

    try:
        with tempfile.TemporaryDirectory(prefix="rc-") as directory:
            verify(args, Path(directory).resolve(), report, mark)
            mark("cleanup")
        results.pop()
    except Exception as error:
        if not results:
            results.append(["workspace", "failed"])
        stage = results[-1][0]
        comparison = f" previous={PREVIOUS_VERSION}" if stage == "comparison" else ""
        save()
        parser.exit(1, f"{args.target} {args.version} {stage} failed{comparison} ({failure(error)})\n")
    save()


if __name__ == "__main__":
    if sys.argv[1:2] == ["--instance-job"]:
        job = Path(sys.argv[2])
        try:
            asyncio.run(instance_job(job))
        except (Exception, asyncio.CancelledError) as error:
            job.with_suffix(".failure").write_text(failure(error))
            sys.exit(1)
    else:
        main()
