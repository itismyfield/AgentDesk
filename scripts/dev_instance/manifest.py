"""Prepare and revalidate declarations without starting a daemon or PostgreSQL."""

import json
import math
import os
import re
import shlex
import shutil
import socket
import stat
import subprocess
import sys
from pathlib import Path

import yaml

from .config import (_native_codex, build_config, build_org, check_claude_slot, check_codex_slot,
                     declared_hosts, provider_home, validate_claude_login, validate_codex_login, provider_runtime_path)
from .files import (InstanceError, LAYOUT_DIRS, _write_private, create_layout, instance_root, read_regular_text,
                    require_profile_credentials, safe_absolute, validate_tree, write_private_json, write_private_text)
from .lease import seat_key
from .profile import PROVIDERS, resolve_profile, same_json, validate_profile

API_PORTS = range(18791, 18807)
PG_PORTS = range(25432, 25448)
MANIFEST_NAME = "manifest.json"
RECEIPT_NAME = "receipt.json"
HOST_DIRS = ("runtime/tmux", "runtime/hc", "hc-home")
MAX_OWNED_AUX = 2
ACP_INSTALL_TIMEOUT = 180
ACP_AGENT_BIN = Path("acp-agents/node_modules/.bin")
ACP_AGENT_NAMES = ("claude-agent-acp", "codex-acp")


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


def allocate_port(requested, pool, channels=()):
    if requested is not None:
        return check_port(requested, pool)
    start = int(seat_key(channels) or "0", 16) % len(pool)
    for port in (*pool[start:], *pool[:start]):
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


def declared_manifest(base, instance_id, worktree, head, profile, api_port, pg_port, claude_login=None, codex_login=None):
    applied = validate_profile(profile)
    root = instance_root(base, instance_id)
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
    } | ({"claude_login": claude_login} if claude_login is not None else {}) | ({"codex_login": codex_login} if codex_login else {})


def child_environment(manifest, ambient):
    reject_database_env(ambient)
    # Build from constants and validated declarations; ambient secrets never enter.
    root = safe_absolute(manifest["root"])
    expected = declared_manifest(root.parent, manifest["instance_id"], manifest["worktree"],
                                 manifest["head"], manifest["profile"],
                                 manifest["api"]["port"], manifest["postgres"]["port"], manifest.get("claude_login"),
                                 manifest.get("codex_login"))
    if not same_json(manifest, expected):
        raise InstanceError("child environment differs from its declaration")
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
    return environment


def receipt_for(manifest):
    return {key: manifest[key] for key in (
        "schema_version", "status", "live_ready", "instance_id", "root", "worktree",
        "head", "api", "postgres", "applied_env", "execution_node_id", "preferred_node_seed_required", "hosts"
    )} | {"features": manifest["profile"]["features"],
         "bots": manifest["profile"]["bots"], "channels": manifest["profile"]["channels"]} | {
        key: manifest[key] for key in ("claude_login", "codex_login") if key in manifest}


def _acp_failure(error):
    detail = error.stderr.decode("utf-8", "replace")
    if "package.json and package-lock.json" in detail and "in sync" in detail:
        return "package-lock.json is out of sync"
    match = re.search(r"(?im)^npm (?:error|ERR!) code "
                      r"(EAI_AGAIN|ENOTFOUND|ETIMEDOUT|ECONNRESET|ECONNREFUSED|EINTEGRITY|EUSAGE|"
                      r"EACCES|ENOSPC|ELOCKVERIFY|E[45][0-9]{2}|CERT_HAS_EXPIRED|UNABLE_TO_VERIFY_LEAF_SIGNATURE)\b",
                      detail)
    if not match:
        match = re.search(r"\b((?:claude-agent-acp|codex-acp) (?:answered as another agent|"
                          r"initialize (?:timed out|failed)|ended: (?:SIG[A-Z]{2,8}|[0-9]{1,3})))\b", detail)
    return match[1] if match else f"exit {error.returncode}"


def _install_acp_agents(root, manifest, ambient):
    path = ambient.get("PATH", os.defpath)
    node = shutil.which("node", path=path)
    if not node:
        raise InstanceError("ACP agents require Node.js 22 or later")
    node = Path(node).absolute()
    directory = root / "acp-agents"
    directory.mkdir(mode=0o700)
    env = {"PATH": f"{node.parent}:/usr/bin:/bin", "HOME": str(root / "tmp"),
           "TMPDIR": str(root / "tmp"), "npm_config_cache": str(root / "tmp/npm-cache")}

    def run(stage, *command):
        try:
            return subprocess.run(command, cwd=directory, env=env, check=True, stdin=subprocess.DEVNULL,
                                  capture_output=True, timeout=ACP_INSTALL_TIMEOUT).stdout
        except subprocess.TimeoutExpired:
            raise InstanceError(f"ACP agents: {stage} timed out after {ACP_INSTALL_TIMEOUT}s") from None
        except subprocess.CalledProcessError as error:
            raise InstanceError(f"ACP agents: {stage} failed: {_acp_failure(error)}") from None
        except OSError as error:
            raise InstanceError(f"ACP agents: {stage} failed: {error.strerror}") from None

    version = run("Node.js 22 version check", node, "--version")
    major = re.match(rb"v(\d+)\.", version)
    if not major or int(major[1]) < 22:
        raise InstanceError("ACP agents require Node.js 22 or later")
    npm = shutil.which("npm", path=path)
    if not npm:
        raise InstanceError("ACP agents require npm")
    source = Path("sidecars/acp-agents")
    for name in ("package.json", "package-lock.json", ".npmrc"):
        text = _committed_text(manifest["worktree"], manifest["head"], str(source / name))
        write_private_text(directory, name, text)
    run("npm ci", Path(npm).absolute(), "ci", "--omit=dev", "--omit=optional", "--ignore-scripts",
        "--no-bin-links", "--no-audit", "--no-fund")
    modules = directory / "node_modules"
    binaries = safe_absolute(root / ACP_AGENT_BIN)
    binaries.mkdir(mode=0o700)
    for name in ACP_AGENT_NAMES:
        entry = modules / "@agentclientprotocol" / name / "dist/index.js"
        command = shlex.join([str(node), str(entry)])
        write_private_text(root, (binaries / name).relative_to(root), f'#!/bin/sh\nexec {command} "$@"\n')
        (binaries / name).chmod(0o700)
    verify = safe_absolute(Path(manifest["worktree"]) / source / "verify.mjs")
    run("verify.mjs", node, verify, directory)
    validate_tree(root)


def prepare(base, instance_id, worktree, profile, ambient, api_port=None, pg_port=None, claude_login=None, codex_login=None,
            acp_agents=False):
    reject_database_env(ambient)
    head = worktree_identity(worktree)
    source = _committed_text(worktree, head, "scripts/dev_instance/features.json")
    profile = resolve_profile(profile, json.loads(source, object_pairs_hook=_unique_object))
    validate_profile(profile)
    root = instance_root(base, instance_id)
    if claude_login is not None:
        claude_login = _claude_login_for_root(claude_login, root)
        check_claude_slot(claude_login)
        claude_login["config_dir"] = str(provider_home(root, "claude"))
    if codex_login is not None:
        codex_login = validate_codex_login(codex_login, root)
        check_codex_slot(codex_login)
        if not _native_codex(codex_login["cli"], root.parents[3]):
            raise InstanceError("Codex native executable is unavailable")
    manifest = declared_manifest(base, instance_id, worktree, head, profile,
                                 allocate_port(api_port, API_PORTS, profile["channels"]),
                                 allocate_port(pg_port, PG_PORTS, profile["channels"]), claude_login, codex_login)
    safe_absolute(base).mkdir(mode=0o700, parents=True, exist_ok=True)

    def initialize():
        _initialize_files(root, manifest, profile, instance_id, claude_login, codex_login)
        if acp_agents:
            _install_acp_agents(root, manifest, ambient)

    create_layout(root, initialize)
    return manifest


def _check_codex_runtime(login):
    check_codex_slot(login)
    check_codex_slot(login, instance=True)
    if not _native_codex(login["cli"], Path(login["login_home"]).parents[3]):
        raise InstanceError("Codex native executable is unavailable")


def _goal_tool(manifest):
    if manifest["profile"]["features"].get("project_goals"):
        return _committed_text(manifest["worktree"], manifest["head"], "tests/fixtures/dev_instance_tools/pages.py")


def _role_fixture(manifest):
    source = manifest["profile"]["features"].get("claude_agent", {}).get("role_file")
    if source is None:
        return None
    return _committed_text(manifest["worktree"], manifest["head"], source)


def _committed_text(worktree, head, source):
    git = ["git", "--no-replace-objects", "-C", worktree]
    options = {"env": {"PATH": "/usr/bin:/bin", "LC_ALL": "C"}, "stderr": subprocess.DEVNULL}
    try:
        entry = subprocess.check_output([*git, "ls-tree", "-l", head, "--", source], **options)
        mode, kind, oid, size, name = entry.split()
        if mode != b"100644" or kind != b"blob" or name != source.encode() or not 0 < int(size) <= 65536:
            raise ValueError()
        return subprocess.check_output([*git, "cat-file", "blob", oid], **options).decode("utf-8")
    except (OSError, ValueError, subprocess.CalledProcessError):
        raise InstanceError("declaration must be a committed regular UTF-8 file of at most 64 KiB") from None


def _prompt_templates(manifest):
    git = ["git", "--no-replace-objects", "-C", manifest["worktree"]]
    options = {"env": {"PATH": "/usr/bin:/bin", "LC_ALL": "C"}, "stderr": subprocess.DEVNULL}
    try:
        entries = subprocess.check_output([*git, "ls-tree", "-rlz", manifest["head"], "--", "prompts"], **options)
        templates = {}
        for entry in entries.split(b"\0"):
            if not entry:
                continue
            metadata, name = entry.split(b"\t", 1)
            mode, kind, oid, size = metadata.split()
            path = Path(name.decode("utf-8"))
            if (mode not in (b"100644", b"100755") or kind != b"blob" or not 0 < int(size) <= 1024 * 1024
                    or path.parts[:1] != ("prompts",) or len(path.parts) < 2
                    or any(not re.fullmatch(r"[A-Za-z0-9_-]+(?:\.[A-Za-z0-9_-]+)*", part) for part in path.parts)):
                raise ValueError()
            templates[path] = subprocess.check_output([*git, "cat-file", "blob", oid], **options).decode("utf-8")
        if not templates:
            raise ValueError()
        return templates
    except (OSError, ValueError, subprocess.CalledProcessError):
        raise InstanceError("committed prompt templates must be regular UTF-8 files") from None


def _initialize_files(root, manifest, profile, instance_id, claude_login, codex_login):
    for path, text in _prompt_templates(manifest).items():
        for parent in reversed(path.parents):
            (root / parent).mkdir(mode=0o700, exist_ok=True)
        write_private_text(root, path, text)
    if codex_login is not None:
        relative = provider_home(root, "codex").relative_to(root) / "auth.json"
        _write_private(root, relative, check_codex_slot(codex_login, read=True), private=True)
        _check_codex_runtime(codex_login)
    if claude_login is not None:
        write_private_json(root, provider_home(root, "claude").relative_to(root) / ".claude.json",
                           {"hasCompletedOnboarding": True, "theme": "dark",
                            "projects": {str(root / "home/workspaces/claude"): {"hasTrustDialogAccepted": True}}})
        write_private_json(root, provider_home(root, "claude").relative_to(root) / "settings.json",
                           {"skipDangerousModePermissionPrompt": True})
    for relative in HOST_DIRS:
        (root / relative).mkdir(mode=0o700)
    role = _role_fixture(manifest)
    for provider in PROVIDERS:
        if not (root / "home/workspaces" / provider).exists():
            (root / "home/workspaces" / provider).mkdir(mode=0o700)
        write_private_text(root, f"config/agents/{provider}.md",
                           role if provider == "claude" and role is not None else "Isolated test agent.\n")
    config = build_config(root, profile, manifest["api"]["port"], manifest["postgres"]["port"], instance_id)
    tool = _goal_tool(manifest)
    if tool is not None:
        (root / "goal-tools").mkdir(mode=0o700)
        write_private_text(root, "goal-tools/pages", tool)
        (root / "goal-tools/pages").chmod(0o700)
    if config["routines"]["enabled"]:
        write_private_text(root, "routines/routine-input-probe.js",
                           'agentdesk.routines.register({name:"routine-input-probe",'
                           'tick:()=>({action:"agent",prompt:"Reply with adk-routine-input-probe."})});\n')
    write_private_json(root, "config/agentdesk.yaml", config)
    write_private_json(root, "config/org.yaml", build_org(root, profile, manifest.get("claude_login")))
    write_private_json(root, MANIFEST_NAME, manifest)
    write_private_json(root, RECEIPT_NAME, receipt_for(manifest))


def declare_move(manifest, phase):
    from .files import _open_parent
    profile = manifest["profile"]
    features = profile["features"]
    if (features.get("move_phase"), phase) not in ((None, "write"), ("write", "return")):
        raise InstanceError("unexpected move transition")
    root = Path(manifest["root"])
    profile = {**profile, "features": {**features, "move_phase": phase}}
    validate_profile(profile)
    updated = {**manifest, "profile": profile}
    config = build_config(root, profile, manifest["api"]["port"], manifest["postgres"]["port"], root.name)
    for path, data in (("config/agentdesk.yaml", config),
                       ("config/org.yaml", build_org(root, profile, manifest.get("claude_login"))),
                       (RECEIPT_NAME, receipt_for(updated)), (MANIFEST_NAME, updated)):
        parent, name = _open_parent(root, path, private=True)
        try:
            tmp = name + "." + os.urandom(12).hex()
            fd = os.open(tmp, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600, dir_fd=parent)
            with os.fdopen(fd, "w") as output:
                json.dump(data, output, sort_keys=True)
            os.replace(tmp, name, src_dir_fd=parent, dst_dir_fd=parent)
        finally:
            os.close(parent)


def resource_plan(environment):
    tmux = shutil.which("tmux", path=environment["PATH"])
    return MAX_OWNED_AUX + (tmux is not None), tmux


def resource_spec(value, environment):
    keys = {"postgres_bin", "initdb_bin", "psql_bin", "hc_bin", "startup_timeout",
            "stop_grace", "max_aux", "pg_pool", "pg_reserve"}
    if type(value) is not dict or set(value) != keys:
        raise InstanceError("invalid resource specification fields")
    for key, maximum in (("startup_timeout", 600), ("stop_grace", 30)):
        item = value[key]
        if type(item) not in (int, float) or not 0 < item <= maximum or not math.isfinite(item):
            raise InstanceError("resource deadline is outside its bound")
    max_aux, _ = resource_plan(environment)
    for key, expected in (("max_aux", max_aux), ("pg_pool", 4), ("pg_reserve", 1)):
        if type(value[key]) is not int or value[key] != expected:
            raise InstanceError("resource capacity differs from its declared bound")
    for key in ("postgres_bin", "initdb_bin", "psql_bin", "hc_bin"):
        if not isinstance(value[key], str):
            raise InstanceError("resource executable must be an explicit absolute path")
        try:
            path = safe_absolute(value[key])
            metadata = path.stat()
            if not stat.S_ISREG(metadata.st_mode) or metadata.st_mode & 0o022 or not os.access(path, os.X_OK):
                raise OSError()
        except (OSError, ValueError):
            raise InstanceError("resource executable is not a safe executable file") from None
    return dict(value)


def _without_display_defaults(config):
    tui_o = dict(config["tui_o"])
    if isinstance(tui_o.get("tool_cards"), dict):
        cards = {key: value for key, value in tui_o.pop("tool_cards").items()
                 if key not in ("default_level", "default_thinking")}
        if cards:
            tui_o["tool_cards"] = cards
    return {**config, "tui_o": tui_o}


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
                                     manifest.get("claude_login"), manifest.get("codex_login"))
        if not same_json(manifest, expected) or not same_json(read_json(root / RECEIPT_NAME), receipt_for(expected)):
            raise InstanceError("manifest or receipt differs from its declaration")
        if check_head and worktree_identity(manifest["worktree"]) != manifest["head"]:
            raise InstanceError("worktree head changed")
        if not teardown:
            if "codex_login" in manifest:
                _check_codex_runtime(manifest["codex_login"])
            config = read_yaml(root / "config/agentdesk.yaml")
            declared = build_config(root, manifest["profile"], manifest["api"]["port"], manifest["postgres"]["port"], instance_id)
            if declared["config_hot_reload"]:
                config = _without_display_defaults(config)
            if not same_json(config, declared):
                raise InstanceError("explicit config differs from its declaration")
            for path, text in _prompt_templates(manifest).items():
                try:
                    matches = read_regular_text(root / path, private=True) == text
                except (OSError, UnicodeError):
                    matches = False
                if not matches or (root / "config" / path.relative_to("prompts")).exists():
                    raise InstanceError("installed prompt differs from its committed template")
            tool = _goal_tool(manifest)
            if tool is not None:
                path = root / "goal-tools/pages"
                if read_regular_text(path) != tool or stat.S_IMODE(path.stat().st_mode) != 0o700:
                    raise InstanceError("goal measurement tool differs from its declaration")
            role = _role_fixture(manifest)
            if role is not None and read_regular_text(root / "config/agents/claude.md", private=True) != role:
                raise InstanceError("isolated role file differs from its declaration")
            if not same_json(read_yaml(root / "config/org.yaml"), build_org(root, manifest["profile"], manifest.get("claude_login"))):
                raise InstanceError("org catalog differs from its declaration")
        if require_credentials:
            require_profile_credentials(root)
    except (KeyError, TypeError, AttributeError):
        raise InstanceError("invalid startup manifest") from None
    if check_ports:
        check_port(manifest["api"]["port"], API_PORTS)
        check_port(manifest["postgres"]["port"], PG_PORTS)
    return manifest
