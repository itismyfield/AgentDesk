from __future__ import annotations

from dataclasses import dataclass
import hashlib
import json
import os
from pathlib import Path
import re
import stat
import time
from typing import Callable
from urllib.error import HTTPError
from urllib.request import Request

from scripts.dev_instance import discord_rest
from scripts.dev_instance.driver_admission import admit
from scripts.dev_instance.files import InstanceError, safe_absolute
from scripts.dev_instance.identity import _transport, recheck_credentials
from scripts.dev_instance.manifest import API_PORTS, child_environment
from scripts.dev_instance.profile import snowflake


SCENARIO = "cli-cell-smoke"
BINDINGS = ("discord_channel_id", "discord_channel_alt", "discord_channel_cc",
            "discord_channel_cdx", "discord_channel_id_codex")
HEALTH_IDENTITY = ("instance_id", "nonce", "head", "pid", "port", "binary_sha256", "identities")


@dataclass(frozen=True)
class Context:
    instance_id: str
    cell: str
    root: Path
    binary: Path
    environment: dict[str, str]
    base_url: str
    channel_id: str
    from_channel_id: str
    from_agent: str
    to_agent: str
    channel_kind: str
    announce_bot_id: str
    provider_bot_id: str
    notify_bot_id: str
    discord: CellMessages
    owned_threads: CellThreads
    get: Callable[[str], dict]
    verify: Callable[[], None]


class CellMessages:
    def __init__(self, admitted, channels):
        self.admitted, self.channels = admitted, frozenset(channels)

    def fetch_messages(self, channel_id, *, limit=50, after_id=None):
        channel_id = snowflake(channel_id)
        if channel_id not in self.channels or type(limit) is not int or not 1 <= limit <= 100:
            raise InstanceError("Discord read is outside the admitted CLI smoke cell")
        after = "" if after_id is None else f"&after={snowflake(after_id)}"
        client = discord_rest.Client(self.admitted, time.monotonic() + 10)
        rows = client._request("announce", "GET", f"/channels/{channel_id}/messages?limit={limit}{after}")
        if type(rows) is not list or any(type(row) is not dict or row.get("channel_id") != channel_id for row in rows):
            raise InstanceError("Discord read returned unverified channel rows")
        return rows


class CellThreads:
    def __init__(self, admitted, parent, notify_id, provider_id, verify):
        self._client = discord_rest.Client(admitted, 0.0)
        self.parent, self.notify_id, self.provider_id = parent, notify_id, provider_id
        self.verify = verify
        self._names = {}

    def _request(self, method, path, body=None, **kwargs):
        self._client.deadline = time.monotonic() + 10
        return self._client._request("notify", method, path, body, **kwargs)

    def _check_thread(self, row, thread, name):
        metadata = row.get("thread_metadata") if type(row) is dict else None
        if (type(metadata) is not dict or row.get("id") != thread or row.get("type") != 12
                or row.get("parent_id") != self.parent or row.get("owner_id") != self.notify_id
                or row.get("name") != name or metadata.get("invitable") is not False
                or metadata.get("archived") is not False or metadata.get("locked") is not False):
            raise InstanceError("private test thread ownership differs from creation witness")

    def create_thread(self, parent, name):
        if parent != self.parent:
            raise InstanceError("test thread parent is not the admitted destination")
        self.verify()
        row = self._request("POST", f"/channels/{parent}/threads",
                            {"name": name, "type": 12, "invitable": False, "auto_archive_duration": 60})
        thread = snowflake(row.get("id") if type(row) is dict else None)
        if thread == parent or thread in self._names:
            raise InstanceError("private test thread creation did not return a new ID")
        self._check_thread(row, thread, name)
        self._request("PUT", f"/channels/{thread}/thread-members/{self.provider_id}", no_content=True)
        self._names[thread] = name
        self.verify_thread(thread)
        self._client.threads.add(thread)
        return thread

    def verify_thread(self, thread):
        if thread not in self._names:
            raise InstanceError("foreign test thread refused")
        self._check_thread(self._request("GET", f"/channels/{thread}"), thread, self._names[thread])
        members = self._request("GET", f"/channels/{thread}/thread-members")
        if (type(members) is not list or len(members) != 2
                or any(type(item) is not dict or item.get("id") != thread for item in members)
                or {item.get("user_id") for item in members} != {self.notify_id, self.provider_id}):
            raise InstanceError("private test thread membership is not confined to the admitted bots")

    def send_prompt(self, thread, text):
        self.verify()
        self.verify_thread(thread)
        self._client.deadline = time.monotonic() + 10
        return self._client.send_prompt(thread, text)

    def messages(self, thread, after):
        if thread not in self._client.threads:
            raise InstanceError("foreign test thread refused")
        rows = self._request("GET", f"/channels/{thread}/messages?after={snowflake(after)}&limit=100")
        if type(rows) is not list or any(type(row) is not dict or row.get("channel_id") != thread for row in rows):
            raise InstanceError("Discord read returned unverified thread rows")
        return rows


def _identity(info):
    return (info.st_dev, info.st_ino, info.st_mode, info.st_uid, info.st_size,
            info.st_mtime_ns, info.st_ctime_ns)


def _binary_receipt(binary, digest):
    if not isinstance(digest, str) or not re.fullmatch("[0-9a-f]{64}", digest):
        raise InstanceError("invalid test binary receipt")
    safe_absolute(binary)
    with os.fdopen(os.open(binary, os.O_RDONLY | os.O_NOFOLLOW), "rb") as source:
        info = os.fstat(source.fileno())
        initial = _identity(info)
        if (not stat.S_ISREG(info.st_mode) or info.st_uid != os.geteuid() or info.st_mode & 0o022
                or not info.st_mode & stat.S_IXUSR
                or hashlib.file_digest(source, "sha256").hexdigest() != digest
                or _identity(os.fstat(source.fileno())) != initial
                or _identity(binary.lstat()) != initial):
            raise InstanceError("CLI executable differs from verified instance binary")
    return initial


def _binding_matches(row, provider, kind, channel):
    return (
        row.get("id") == provider and row.get("provider") == provider
        and row.get(f"discord_channel_{kind}") == channel
        and all(row.get(key) in (None, channel) for key in BINDINGS)
    )


def _read_instance_api(base, path, deadline):
    request = Request(base + path, headers={"Origin": base, "Accept": "application/json"})
    with _transport(deadline) as opener:
        try:
            response = opener.open(request, timeout=5)
        except HTTPError as error:
            if error.code != 503 or path != "/api/health/detail":
                error.close()
                raise InstanceError("CLI smoke observation API did not return success") from None
            response = error
        with response:
            raw = response.read(1024 * 1024 + 1)
            if len(raw) > 1024 * 1024 or time.monotonic() >= deadline:
                raise InstanceError("CLI smoke observation exceeded its read budget")
            result = json.loads(raw)
            if type(result) is not dict or (
                response.status == 503 and (
                    result.get("status") not in {"healthy", "degraded", "unhealthy"}
                    or not isinstance(result.get("mailboxes"), list)
                )
            ):
                raise InstanceError("CLI smoke observation response is invalid")
            return result


def admit_cli_cell(args, *, provider, kind, admission=admit, request=_read_instance_api):
    if (not args.dev_instance_base or not args.dev_instance_id
            or args.handoff_to_agent != provider
            or args.handoff_from_agent not in {"claude", "codex"} - {provider}):
        raise InstanceError("explicit test instance and distinct declared worker/source required")
    port = next((port for port in API_PORTS if args.base_url == f"http://127.0.0.1:{port}"), None)
    if port is None:
        raise InstanceError("CLI smoke requires the loopback dev-instance port")
    channel = snowflake(args.channel_id)
    admitted = admission(safe_absolute(args.dev_instance_base), args.dev_instance_id, time.monotonic() + 30)
    manifest, receipt = admitted.manifest, admitted.run
    profile = manifest["profile"]
    if profile["name"] != "tui-live" or args.base_url != manifest["api"]["self_url"] or receipt["port"] != port:
        raise InstanceError("CLI smoke server differs from declared live TUI instance")
    channels = dict(zip(("claude", "codex"), profile["channels"], strict=True))
    if channels[provider] != channel:
        raise InstanceError("CLI smoke cell channel is not the declared provider channel")
    root = Path(manifest["root"])
    from_agent = args.handoff_from_agent
    from_channel = channels[from_agent]
    binary = root / "runtime/agentdesk"
    if not binary.exists():
        binary = Path(manifest["worktree"]) / "target/debug/agentdesk"
    binary_identity = _binary_receipt(binary, receipt["binary_sha256"])
    environment = child_environment(manifest, {})
    authors = {row["name"]: snowflake(row["application_id"]) for row in admitted.observed}

    def get(path):
        if (not isinstance(path, str) or not path.startswith("/api/") or "//" in path
                or any(ord(char) <= 32 for char in path)):
            raise InstanceError("invalid CLI smoke observation route")
        return request(args.base_url, path, time.monotonic() + 5)

    def verify():
        if _identity(safe_absolute(binary).lstat()) != binary_identity:
            raise InstanceError("verified CLI binary was replaced")
        recheck_credentials(root, admitted.observed)
        health = get("/api/health")
        witness = health.get("test_instance")
        modules = health.get("modules")
        if (health.get("runtime_profile") != "full" or type(modules) is not dict
                or modules.get("gateway") is not True or modules.get("admin_api") is not True
                or type(witness) is not dict or witness.get("schema") != 1
                or any(witness.get(key) != receipt[key] for key in HEALTH_IDENTITY)):
            raise InstanceError("verified live Full instance identity changed")
        agents = get("/api/agents").get("agents")
        if type(agents) is not list or any(type(row) is not dict for row in agents):
            raise InstanceError("live CLI agent/channel binding is unavailable")
        for agent, binding, expected in (
            (provider, kind, channel), (from_agent, "cc" if from_agent == "claude" else "cdx", from_channel)
        ):
            matches = [row for row in agents if row.get("id") == agent
                       or any(row.get(key) == expected for key in BINDINGS)]
            if len(matches) != 1 or not _binding_matches(matches[0], agent, binding, expected):
                raise InstanceError("live CLI agent/channel binding differs from declaration")

    verify()
    observer = discord_rest.Client(admitted, time.monotonic() + 15)
    for destination in (channel, from_channel):
        row = observer._request("notify", "GET", f"/channels/{destination}")
        if type(row) is not dict or row.get("id") != destination or row.get("type") != 0:
            raise InstanceError("declared CLI smoke channel is not a Discord guild text channel")
        snowflake(row.get("guild_id"))
    return Context(args.dev_instance_id, args.cell, root, binary, environment, args.base_url, channel, from_channel,
                   from_agent, provider, kind, authors["announce_bot_token"], authors[provider + "_bot_token"],
                   authors["notify_bot_token"], CellMessages(admitted, channels.values()),
                   CellThreads(admitted, channel, authors["notify_bot_token"], authors[provider + "_bot_token"], verify),
                   get, verify)
