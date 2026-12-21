"""Prepare and revalidate declarations without starting a daemon or PostgreSQL."""

import json
import math
import os
import re
import shutil
import socket
import stat
import subprocess
import sys
from pathlib import Path

import yaml

from .config import (HERDR_CONFIG, HERDR_CONFIG_FILE, HERDR_HOME, _native_codex, build_config, build_org, check_agy_login_home, check_claude_slot, check_codex_slot,
                     declared_hosts, provider_home, validate_agy_login, validate_claude_login, validate_codex_login, provider_runtime_path)
from .files import (InstanceError, LAYOUT_DIRS, _write_private, create_layout, instance_root, read_regular_text,
                    require_profile_credentials, safe_absolute, validate_tree, write_private_json, write_private_text)
from .profile import profile_spec, same_json, validate_profile

API_PORTS = range(18791, 18807)
PG_PORTS = range(25432, 25448)
MANIFEST_NAME = "manifest.json"
RECEIPT_NAME = "receipt.json"
HOST_DIRS = ("runtime/tmux", "runtime/herdr", HERDR_HOME,
             HERDR_HOME / ".config", HERDR_HOME / HERDR_CONFIG_FILE.parent)


def reject_database_env(ambient):
    if any(key == "DATABASE_URL" or key.startswith("PG") for key in ambient):
        raise InstanceError("inherited database environment is forbidden")


def read_json(path):
    try:
        return json.loads(read_regular_text(path), object_pairs_hook=_unique_object)
    except (OSError, ValueError, UnicodeError):
        raise InstanceError("invalid JSON declaration file") from None


class _DeclarationLoader(yaml.SafeLoader):
    def compose_node(self, parent, index):
        if self.check_event(yaml.AliasEvent) or getattr(self.peek_event(), 'anchor', None) is not None:
            raise yaml.YAMLError('YAML anchors and aliases are not allowed')
        return super().compose_node(parent, index)

    def construct_mapping(self, node, deep=False):
        keys = set()
        for key_node, _ in node.value:
            if key_node.tag != 'tag:yaml.org,2002:str':
                raise yaml.YAMLError('YAML keys must be strings without merges')
            key = self.construct_object(key_node, deep=deep)
            if key in keys:
                raise yaml.YAMLError('duplicate YAML key')
            keys.add(key)
        return super().construct_mapping(node, deep=deep)

    def construct_yaml_bool(self, node):
        if not re.fullmatch(r'true|True|TRUE|false|False|FALSE', node.value):
            raise yaml.YAMLError('unsupported YAML boolean')
        return node.value.lower() == 'true'


_DeclarationLoader.yaml_implicit_resolvers = {
    key: [(tag, pattern) for tag, pattern in rules if tag != 'tag:yaml.org,2002:bool']
    for key, rules in yaml.SafeLoader.yaml_implicit_resolvers.items()
}
_DeclarationLoader.add_implicit_resolver('tag:yaml.org,2002:bool', re.compile(r'^(?:true|True|TRUE|false|False|FALSE)$'), list('tTfF'))
_DeclarationLoader.add_constructor('tag:yaml.org,2002:bool', _DeclarationLoader.construct_yaml_bool)


def read_yaml(path):
    try:
        text = read_regular_text(path)
        try:
            value = json.loads(text, object_pairs_hook=_unique_object)
        except json.JSONDecodeError:
            value = yaml.load(text, Loader=_DeclarationLoader)
        if type(value) is not dict:
            raise InstanceError('YAML declaration must be a mapping')
        return value
    except (OSError, ValueError, yaml.YAMLError):
        raise InstanceError('invalid YAML declaration file') from None


def _unique_object(pairs):
    result = {}
    for key, value in pairs:
        if key in result:
            raise InstanceError("duplicate declaration key")
        result[key] = value
    return result


def worktree_identity(worktree):
    worktree = safe_absolute(worktree)
    environment = {"PATH": "/usr/bin:/bin", "LC_ALL": "C"}
    def git(*args):
        try:
            return subprocess.check_output(
                ["git", "-C", str(worktree), *args], env=environment,
                stderr=subprocess.DEVNULL, text=True).strip()
        except (OSError, subprocess.CalledProcessError):
            raise InstanceError("worktree identity cannot be verified") from None
    if git("rev-parse", "--show-toplevel") != str(worktree):
        raise InstanceError("worktree must be its exact canonical root")
    head = git("rev-parse", "HEAD")
    if not re.fullmatch(r"[0-9a-f]{40}", head) or git("status", "--porcelain"):
        raise InstanceError("a clean committed worktree is required")
    return head


def check_port(port, pool):
    if type(port) is not int or port not in pool:
        raise InstanceError("port is outside the loopback test pool")
    try:
        with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as probe:
            probe.bind(("127.0.0.1", port))
    except OSError:
        raise InstanceError("test port is occupied or unavailable") from None
    return port


def allocate_port(requested, pool):
    if requested is not None:
        return check_port(requested, pool)
    for port in pool:
        try:
            return check_port(port, pool)
        except InstanceError:
            continue
    raise InstanceError("test port pool is exhausted")


def _claude_login_for_root(value, root):
    if value is None:
        return None
    if type(value) is not dict or not isinstance(value.get('login_home'), str):
        raise InstanceError('explicit Claude login HOME required')
    home = safe_absolute(value['login_home'])
    if root.parent != home / '.adk/dev/instances':
        raise InstanceError('Claude login HOME does not own the instance pool')
    return validate_claude_login(value, home, root)


def declared_manifest(base, instance_id, worktree, head, profile, api_port, pg_port, claude_login=None, agy_login=None, codex_login=None):
    applied = validate_profile(profile)
    root = instance_root(base, instance_id)
    agy = profile_spec(profile)["providers"] == ("antigravity",)
    # Both Antigravity profiles use the dedicated login home.
    if agy != (agy_login is not None) or (agy and (claude_login is not None or codex_login is not None)):
        raise InstanceError("login declaration differs from the profile")
    agy_login = validate_agy_login(agy_login, root) if agy else None
    codex_login = validate_codex_login(codex_login, root)
    safe_absolute(worktree)
    if not isinstance(head, str) or not re.fullmatch(r"[0-9a-f]{40}", head):
        raise InstanceError("invalid committed head")
    if type(api_port) is not int or api_port not in API_PORTS or type(pg_port) is not int or pg_port not in PG_PORTS:
        raise InstanceError("port is outside the loopback test pool")
    claude_login = _claude_login_for_root(claude_login, root)
    db_identity = "adktest_" + instance_id.replace("-", "")
    return {
        "schema_version": 1, "status": "DECLARED", "live_ready": False,
        "instance_id": instance_id, "root": str(root), "worktree": str(worktree),
        "head": head, "profile": profile, "applied_env": applied,
        "api": {"host": "127.0.0.1", "port": api_port,
                "self_url": f"http://127.0.0.1:{api_port}"},
        "postgres": {"host": "127.0.0.1", "port": pg_port,
                     "data_dir": str(root / "postgres/data"),
                     "socket_dir": str(root / "postgres/socket"),
                     "database": db_identity, "role": db_identity, "cluster_started": False},
        "config_path": str(root / "config/agentdesk.yaml"),
        "execution_node_id": instance_id,
        "hosts": declared_hosts(root, instance_id),
        "preferred_node_seed_required": True,
    } | ({"claude_login": claude_login} if claude_login is not None else {}) | (
        {"agy_login": agy_login} if agy_login is not None else {}) | ({"codex_login": codex_login} if codex_login else {})


def child_environment(manifest, ambient):
    reject_database_env(ambient)
    # Build from constants and validated declarations; ambient secrets never enter.
    root = safe_absolute(manifest["root"])
    expected = declared_manifest(root.parent, manifest["instance_id"], manifest["worktree"],
                                 manifest["head"], manifest["profile"],
                                 manifest["api"]["port"], manifest["postgres"]["port"], manifest.get("claude_login"),
                                 manifest.get("agy_login"), manifest.get("codex_login"))
    if not same_json(manifest, expected):
        raise InstanceError("child environment differs from its declaration")
    if "agy_login" in manifest:
        check_agy_login_home(manifest["agy_login"])
    if "claude_login" in manifest:
        login = manifest["claude_login"]
        if sys.platform.startswith("linux") and login["config_dir"] != str(provider_home(root, "claude")):
            raise InstanceError("Claude runtime data must stay inside the instance")
        check_claude_slot(login)
    if "codex_login" in manifest:
        _check_codex_runtime(manifest["codex_login"])
    environment = {"PATH": provider_runtime_path(safe_absolute(manifest["worktree"]), bool({"claude_login", "codex_login"} & manifest.keys())),
                   "LANG": "C.UTF-8", "LC_ALL": "C.UTF-8"}
    flags = validate_profile(manifest["profile"])
    if not same_json(flags, manifest["applied_env"]):
        raise InstanceError("applied environment differs from profile")
    environment.update(flags)
    environment.update({
        "AGENTDESK_ROOT_DIR": manifest["root"], "AGENTDESK_CONFIG": manifest["config_path"],
        "AGENTDESK_API_URL": manifest["api"]["self_url"],
        "ADK_API_URL": manifest["api"]["self_url"],
        "AGENTDESK_TEST_MANIFEST": str(Path(manifest["root"]) / MANIFEST_NAME),
        "TMUX_TMPDIR": manifest["hosts"]["tmux"]["tmpdir"],
        "HOME": str(root / "home"), "TMPDIR": str(root / "tmp"),
        "XDG_CONFIG_HOME": str(root / "xdg"),
        "CLAUDE_CONFIG_DIR": manifest["claude_login"]["config_dir"] if "claude_login" in manifest else str(provider_home(root, "claude")),
        "CODEX_HOME": str(provider_home(root, "codex")),
        "AGENTDESK_DCSERVER_LABEL": "com.agentdesk.test." + manifest["instance_id"],
        "AGENTDESK_RELEASE_TMUX_SESSION": "AdkTest-" + manifest["instance_id"] + "-dcserver",
    })
    if "claude_login" in manifest:
        environment["AGENTDESK_CLAUDE_PATH"] = manifest["claude_login"]["cli"]
    if "codex_login" in manifest:
        environment["AGENTDESK_CODEX_PATH"] = manifest["codex_login"]["cli"]
    if "agy_login" in manifest:
        environment["AGENTDESK_AGY_PATH"] = manifest["agy_login"]["cli"]
    return environment


def receipt_for(manifest):
    return {key: manifest[key] for key in (
        "schema_version", "status", "live_ready", "instance_id", "root", "worktree",
        "head", "api", "postgres", "applied_env", "execution_node_id", "preferred_node_seed_required", "hosts"
    )} | {"features": manifest["profile"]["features"],
         "bots": manifest["profile"]["bots"], "channels": manifest["profile"]["channels"]} | {
        key: manifest[key] for key in ("claude_login", "agy_login", "codex_login") if key in manifest}


def prepare(base, instance_id, worktree, profile, ambient, api_port=None, pg_port=None, claude_login=None, agy_login=None, codex_login=None):
    reject_database_env(ambient)
    validate_profile(profile)
    root = instance_root(base, instance_id)
    if claude_login is not None:
        claude_login = _claude_login_for_root(claude_login, root)
        check_claude_slot(claude_login)
        claude_login["config_dir"] = str(provider_home(root, "claude"))
    if codex_login is not None:
        codex_login = validate_codex_login(codex_login, root)
        check_codex_slot(codex_login)
        if not _native_codex(codex_login["cli"]):
            raise InstanceError("Codex native executable is unavailable")
    head = worktree_identity(worktree)
    manifest = declared_manifest(base, instance_id, worktree, head, profile,
                                 allocate_port(api_port, API_PORTS), allocate_port(pg_port, PG_PORTS), claude_login, agy_login, codex_login)
    safe_absolute(base).mkdir(mode=0o700, parents=True, exist_ok=True)
    create_layout(root, lambda: _initialize_files(root, manifest, profile, instance_id, claude_login, codex_login))
    return manifest


def _check_codex_runtime(login):
    check_codex_slot(login)
    check_codex_slot(login, instance=True)
    if not _native_codex(login["cli"]):
        raise InstanceError("Codex native executable is unavailable")


def _initialize_files(root, manifest, profile, instance_id, claude_login, codex_login):
    if codex_login is not None:
        relative = provider_home(root, "codex").relative_to(root) / "auth.json"
        _write_private(root, relative, check_codex_slot(codex_login, read=True), private=True)
        _check_codex_runtime(codex_login)
    if claude_login is not None:
        write_private_json(root, provider_home(root, "claude").relative_to(root) / ".claude.json",
                           {"hasCompletedOnboarding": True, "theme": "dark",
                            "projects": {str(root / "workspaces/claude"): {"hasTrustDialogAccepted": True}}})
        write_private_json(root, provider_home(root, "claude").relative_to(root) / "settings.json",
                           {"skipDangerousModePermissionPrompt": True})
    for relative in HOST_DIRS:
        (root / relative).mkdir(mode=0o700)
    write_private_text(root, HERDR_HOME / HERDR_CONFIG_FILE, HERDR_CONFIG)
    for provider in profile_spec(profile)["providers"]:
        if not (root / "workspaces" / provider).exists():
            (root / "workspaces" / provider).mkdir(mode=0o700)
        write_private_text(root, f"config/agents/{provider}.md", "Isolated test agent.\n")
    config = build_config(root, profile, manifest["api"]["port"], manifest["postgres"]["port"], instance_id)
    if config["routines"]["enabled"]:
        write_private_text(root, "routines/routine-input-probe.js",
                           'agentdesk.routines.register({name:"routine-input-probe",'
                           'tick:()=>({action:"agent",prompt:"Reply with adk-routine-input-probe."})});\n')
    write_private_json(root, "config/agentdesk.yaml", config)
    write_private_json(root, "config/org.yaml", build_org(root, profile, manifest.get("claude_login"), manifest.get("agy_login")))
    write_private_json(root, MANIFEST_NAME, manifest)
    write_private_json(root, RECEIPT_NAME, receipt_for(manifest))


def resource_plan(environment):
    tmux = shutil.which("tmux", path=environment["PATH"])
    return 2 + (tmux is not None), tmux


def resource_spec(value, environment):
    keys = {"postgres_bin", "initdb_bin", "psql_bin", "herdr_bin", "startup_timeout",
            "stop_grace", "max_aux", "pg_pool", "pg_reserve"}
    if type(value) is not dict or set(value) != keys:
        raise InstanceError("invalid resource specification fields")
    for key, maximum in (("startup_timeout", 600), ("stop_grace", 30)):
        item = value[key]
        if type(item) not in (int, float) or not 0 < item <= maximum or not math.isfinite(item):
            raise InstanceError("resource deadline is outside its bound")
    max_aux, tmux = resource_plan(environment)
    for key, expected in (("max_aux", max_aux), ("pg_pool", 4), ("pg_reserve", 1)):
        if type(value[key]) is not int or value[key] != expected:
            raise InstanceError("resource capacity differs from its declared bound")
    for key in ("postgres_bin", "initdb_bin", "psql_bin", "herdr_bin"):
        if not isinstance(value[key], str):
            raise InstanceError("resource executable must be an explicit absolute path")
        try:
            path = safe_absolute(value[key])
            metadata = path.stat()
            if not stat.S_ISREG(metadata.st_mode) or metadata.st_mode & 0o022 or not os.access(path, os.X_OK):
                raise OSError()
        except (OSError, ValueError):
            raise InstanceError("resource executable is not a safe executable file") from None
    return dict(value), tmux


def _saved_config(config):
    del config["mcp_servers"], config["review_mcp_allowlist"], config["review"]
    config["decision_gate"] = {"enabled": True, "features": {"api": {"enabled": True, "deadline_ms": 5000}}}
    config["discord"]["guild_id"] = None
    for agent in config["agents"]:
        del agent["auth_profile"], agent["peer_keywords"]
        agent.update(avatar_emoji=None, name_ko=None)
        for channel in agent["channels"].values():
            del channel["auth_profile"]
    for provider in config["providers"].values():
        del provider["transcript_homes"]
    cluster = config["cluster"]
    del cluster["labels"], cluster["nodes"], cluster["runtime_profile"]
    if cluster["execution_slots"] is None:
        del cluster["execution_slots"]
    cluster.update(heartbeat_interval_secs=10, lease_ttl_secs=30, gateway_yield_grace_secs=90,
                   gateway_lease_idle_expiry_secs=300,
                   gateway_handback_breaker=dict(enabled=True, max_empty=2, suppress_secs=1800, window_secs=600))
    routing = cluster["intake_routing"]
    if routing["mode"] == "observe":
        del routing["mode"]
    del routing["input_fallback_pair_instance_ids"], routing["input_fallback_pilot_channel_ids"]
    routing.update(forward_pre_claim_timeout_secs=12, max_attempts_per_message=5,
                   retry_authorization_secs=300, stale_claim_recovery_secs=60)
    del config["github"]["repo_dirs"], config["routines"]["additional_dirs"], config["tui_o"]["writer"]["dormant_channels"]
    config["github"]["sync_interval_minutes"] = 5
    config["routines"].update(default_timezone="Asia/Seoul", failure_pause_auto_resume_secs=0,
                              max_checkpoint_bytes=262144, max_consecutive_failures=3, max_due_per_tick=10,
                              stale_paused_alert_secs=0, stale_paused_alert_ttl_secs=86400,
                              startup_grace_secs=120, tick_interval_secs=30)
    config["tui_o"].update(alert_channel_id=None, tool_cards={"enabled": True})
    herdr = config["session_hosts"]["herdr"]
    if not herdr["channels"]:
        del herdr["channels"]
    return config


def validate(base, instance_id, ambient, require_credentials=False, check_ports=True, live_sockets=None, check_head=True,
             allow_missing_directories=False, teardown=False):
    reject_database_env(ambient)
    root = instance_root(base, instance_id)
    validate_tree(root, live_sockets=live_sockets)
    if any(not (root / relative).is_dir() and (not allow_missing_directories or (root / relative).exists())
           for relative in (*LAYOUT_DIRS, *HOST_DIRS)):
        raise InstanceError("declared instance directory is missing")
    manifest = read_json(root / MANIFEST_NAME)
    try:
        expected = declared_manifest(base, instance_id, manifest["worktree"], manifest["head"],
                                     manifest["profile"], manifest["api"]["port"], manifest["postgres"]["port"],
                                     manifest.get("claude_login"), manifest.get("agy_login"), manifest.get("codex_login"))
        if not same_json(manifest, expected) or not same_json(read_json(root / RECEIPT_NAME), receipt_for(expected)):
            raise InstanceError("manifest or receipt differs from its declaration")
        if check_head and worktree_identity(manifest["worktree"]) != manifest["head"]:
            raise InstanceError("worktree head changed")
        if not teardown:
            if "codex_login" in manifest:
                _check_codex_runtime(manifest["codex_login"])
            config = read_yaml(root / "config/agentdesk.yaml")
            declared = build_config(root, manifest["profile"], manifest["api"]["port"], manifest["postgres"]["port"], instance_id)
            if not same_json(config, declared) and not same_json(config, _saved_config(declared)):
                raise InstanceError("explicit config differs from its declaration")
            if not same_json(read_yaml(root / "config/org.yaml"), build_org(root, manifest["profile"], manifest.get("claude_login"),
                                                                           manifest.get("agy_login"))):
                raise InstanceError("org catalog differs from its declaration")
        if require_credentials:
            require_profile_credentials(root, profile_spec(manifest["profile"])["credentials"])
    except (KeyError, TypeError, AttributeError):
        raise InstanceError("invalid startup manifest") from None
    if check_ports:
        check_port(manifest["api"]["port"], API_PORTS)
        check_port(manifest["postgres"]["port"], PG_PORTS)
    return manifest
