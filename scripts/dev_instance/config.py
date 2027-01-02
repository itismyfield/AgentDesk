"""Build a standalone runtime config from an already validated test profile."""

import json
import os
import platform
import re
import shlex
import shutil
import stat
import sys
import subprocess
from pathlib import Path

from .files import InstanceError, _open_dir, hc_socket, read_regular_text, safe_absolute
from .profile import PROFILE_NAMES, PROVIDERS, channel_agent

CODEX_SLOTS = '.adk/dev/codex-login'
CLAUDE_SLOTS = '.adk/dev/claude-login'
TMUX_FORMULA_BINS = (Path('/opt/homebrew/opt/tmux/bin'), Path('/usr/local/opt/tmux/bin'))


def provider_runtime_path(worktree, enabled):
    path = str(worktree / 'target/debug') + ':/usr/bin:/bin'
    if not enabled or sys.platform != 'darwin':
        return path
    try:
        source = next(p for p in TMUX_FORMULA_BINS if p.exists())
        directory = source.resolve(strict=True)
        binary = directory / 'tmux'
        if ({p.name for p in directory.iterdir()} != {'tmux'}
                or binary.is_symlink() or not binary.is_file() or not os.access(binary, os.X_OK)):
            raise InstanceError('tmux formula directory must expose only executable tmux')
    except (OSError, StopIteration):
        raise InstanceError('isolated tmux formula directory unavailable') from None
    return path + ':' + str(directory)


def postgres_connections(config: dict, reserve: int) -> int:
    pool = max(config['database']['pool_max'], 1)
    warmup = max((pool * 3 + 1) // 2, 2)
    gateways = len(config['discord']['bots'])
    cluster = config['cluster']
    leader = int(cluster['enabled'] and cluster['role'] in {'hub', 'auto'})
    # server::run retains the runtime pool while its native warmup pool is open.
    return pool + warmup + gateways + leader + reserve


def validate_claude_login(value, home, root=None):
    if value is None:
        return None
    keys = {'mode', 'account_slot', 'login_home', 'config_dir', 'cli'}
    if (type(value) is not dict or set(value) != keys or value['mode'] not in ('default_active', 'test_slot')
            or type(value['account_slot']) is not int or value['account_slot'] not in (2, 3)):
        raise InstanceError('explicit non-company Claude login required')
    home = safe_absolute(home)
    allowed_data = {claude_profile_dir(home, value['account_slot']),
                    claude_slot_dir(home, value['account_slot']) if value['mode'] == 'test_slot' else home / '.claude'}
    if root is not None:
        allowed_data.add(provider_home(safe_absolute(root), 'claude'))
    if (safe_absolute(value['login_home']) != home
            or safe_absolute(value['config_dir']) not in allowed_data
            or not safe_absolute(value['cli']).is_relative_to(home / '.local')):
        raise InstanceError('Claude login binding is not the default location')
    return dict(value)


def active_claude_login(home):
    home = safe_absolute(home)
    try:
        result = subprocess.run([str(home / '.local/bin/cswap'), 'list', '--json'],
                                env={'HOME': str(home), 'PATH': '/opt/homebrew/bin:/usr/bin:/bin'},
                                stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
                                stderr=subprocess.DEVNULL, text=True, timeout=30)
    except (OSError, subprocess.SubprocessError):
        raise InstanceError("active Claude slot unavailable") from None
    try:
        slot = json.loads(result.stdout)['activeAccountNumber']
    except (ValueError, KeyError, TypeError):
        raise InstanceError('active Claude slot unavailable') from None
    if result.returncode or type(slot) is not int or slot not in (2, 3):
        raise InstanceError('active Claude slot must be 2 or 3; switching is forbidden')
    return validate_claude_login({'mode': 'default_active', 'account_slot': slot,
        'login_home': str(home), 'config_dir': str(claude_profile_dir(home, slot)),
        'cli': str((home / '.local/bin/claude').resolve(strict=True))}, home)


def claude_slot_dir(home, slot):
    return safe_absolute(home) / CLAUDE_SLOTS / f'slot-{slot}'


def claude_profile_dir(home, slot):
    return claude_slot_dir(home, slot) / 'profile'


def claude_launch_profile(value):
    profile = safe_absolute(claude_profile_dir(value['login_home'], value['account_slot']))
    if value['config_dir'] != str(profile):
        raise InstanceError('Claude login must use the profile of its test slot')
    return profile


def claude_workspace(root, login):
    return Path(login['config_dir']).with_name('workspace') if login else root / 'home/workspaces/claude'


class BlockedClaudeLogin(InstanceError):
    """A person has not logged in or answered the Claude prompts in this slot yet."""

    def __init__(self, value, reason):
        super().__init__(reason)
        slot = claude_slot_dir(value['login_home'], value['account_slot'])
        directories = [slot, Path(value['config_dir']), claude_workspace(None, value)]
        slot, profile, workspace = (shlex.quote(str(path)) for path in directories)
        storage = slot if value['mode'] == 'test_slot' else "''"
        self.login = [f'install -d -m 700 {slot} {profile} {workspace} && cd {workspace} && CLAUDE_CONFIG_DIR={profile} '
                      f'CLAUDE_SECURESTORAGE_CONFIG_DIR={storage} {shlex.quote(value["cli"])} --dangerously-skip-permissions',
                      'answer the prompts yourself, run /login if it is not logged in, then /exit']


def test_slot_claude_login(home, slot):
    """Hosts without a Keychain bind a dedicated slot directory, never the operating `~/.claude`."""
    home = safe_absolute(home)
    try:
        cli = str((home / '.local/bin/claude').resolve(strict=True))
    except OSError:
        raise InstanceError('Claude CLI is unavailable') from None
    return validate_claude_login({'mode': 'test_slot', 'account_slot': slot, 'login_home': str(home),
                                  'config_dir': str(claude_profile_dir(home, slot)), 'cli': cli}, home)


def host_claude_login(home, slot):
    return active_claude_login(home) if sys.platform == 'darwin' else test_slot_claude_login(home, slot)


def check_claude_slot(value):
    """Admit a slot by credential metadata and by the prompts a person already answered in its profile."""
    profile = claude_launch_profile(value)
    if value['mode'] == 'test_slot':
        _check_claude_credential(value)
    try:
        state = json.loads(read_regular_text(profile / '.claude.json'))
        settings = json.loads(read_regular_text(profile / 'settings.json'))
        answered = (state['projects'][str(claude_workspace(None, value))]['hasTrustDialogAccepted'] is True
                    and settings['skipDangerousModePermissionPrompt'] is True)
    except (OSError, ValueError, KeyError, TypeError):
        answered = False
    if not answered or not safe_absolute(claude_workspace(None, value)).is_dir():
        raise BlockedClaudeLogin(value, 'Claude prompts of this test slot are not answered yet')


def _check_claude_credential(value):
    slot = claude_slot_dir(value['login_home'], value['account_slot'])
    credential = safe_absolute(slot / '.credentials.json')
    try:
        for path, kind in ((slot, stat.S_ISDIR), (credential, stat.S_ISREG)):
            metadata = path.lstat()
            if not kind(metadata.st_mode) or metadata.st_uid != os.geteuid() or metadata.st_mode & 0o077:
                raise ValueError()
        if metadata.st_nlink != 1 or metadata.st_size == 0:
            raise ValueError()
    except (OSError, ValueError):
        raise BlockedClaudeLogin(value, 'Claude test login slot has no login') from None


def codex_slot_dir(home, slot):
    if type(slot) is not int or not 1 <= slot <= 3:
        raise InstanceError('Codex test slot must be 1, 2 or 3')
    return safe_absolute(home) / CODEX_SLOTS / f'slot-{slot}'


class BlockedCodexLogin(InstanceError):
    def __init__(self, directory, *, login_allowed):
        super().__init__('Codex test login is missing' if login_allowed else
                         'Remove links and restore a dedicated owned 0700 directory and private 0600 auth.json')
        slot = shlex.quote(str(directory))
        self.login = [f'install -d -m 700 {slot}', f'CODEX_HOME={slot} codex login'] if login_allowed else []


def _codex_auth(directory, read=False):
    parent = _open_dir(directory, raise_missing=True)
    try:
        def valid(entry, directory=False):
            return (entry.st_uid == os.geteuid() and
                    (stat.S_ISDIR(entry.st_mode) and stat.S_IMODE(entry.st_mode) == 0o700 if directory else
                     stat.S_ISREG(entry.st_mode) and stat.S_IMODE(entry.st_mode) == 0o600 and
                     entry.st_nlink == 1 and 0 < entry.st_size <= 1024 * 1024))
        def identity(entry):
            return (entry.st_dev, entry.st_ino, entry.st_mode, entry.st_uid, entry.st_nlink,
                    entry.st_size, entry.st_ctime_ns, entry.st_mtime_ns)

        if not valid(os.fstat(parent), directory=True):
            raise ValueError()
        before = os.stat('auth.json', dir_fd=parent, follow_symlinks=False)
        if not valid(before):
            raise ValueError()
        result = None
        if read:
            fd = os.open('auth.json', os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK, dir_fd=parent)
            with os.fdopen(fd, 'rb') as source:
                if identity(os.fstat(fd)) != identity(before):
                    raise ValueError()
                result = source.read(before.st_size + 1)
                if len(result) != before.st_size or identity(os.fstat(fd)) != identity(before):
                    raise ValueError()
        rebound = _open_dir(directory)
        try:
            if (not os.path.samestat(os.fstat(parent), os.fstat(rebound)) or not valid(os.fstat(rebound), directory=True)
                    or identity(os.stat('auth.json', dir_fd=rebound, follow_symlinks=False)) != identity(before)):
                raise ValueError()
        finally:
            os.close(rebound)
        return result
    finally:
        os.close(parent)


def check_codex_slot(value, *, read=False, instance=False):
    slot = Path(value['login_home'])
    try:
        return _codex_auth(Path(value['codex_home']) if instance else slot, read)
    except FileNotFoundError:
        raise BlockedCodexLogin(slot, login_allowed=not instance) from None
    except (ValueError, OSError):
        raise BlockedCodexLogin(slot, login_allowed=False) from None


def _native_codex(path, home):
    path = safe_absolute(path)
    if not path.name.startswith('codex'):
        return False
    if any(part.casefold() == '.codex' for part in path.parts):
        releases = home / '.codex/packages/standalone/releases'
        if (not path.is_relative_to(releases) or not re.fullmatch(
                r'v?[0-9]+\.[0-9]+\.[0-9]+(?:[-+][0-9A-Za-z][0-9A-Za-z.+_-]*)?/bin/codex',
                str(path.relative_to(releases)))):
            return False
    directory = _open_dir(path.parent)
    try:
        metadata = os.stat(path.name, dir_fd=directory, follow_symlinks=False)
        if (not stat.S_ISREG(metadata.st_mode) or metadata.st_mode & 0o022
                or not os.access(path.name, os.X_OK, dir_fd=directory)):
            return False
        fd = os.open(path.name, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK, dir_fd=directory)
        try:
            return (os.path.samestat(metadata, os.fstat(fd)) and os.read(fd, 4).hex() in
                    {'7f454c46', 'cffaedfe', 'feedfacf', 'cafebabe', 'cafebabf'})
        finally:
            os.close(fd)
    finally:
        os.close(directory)


def discover_codex_cli(home):
    arch = {'amd64': 'x86_64', 'arm64': 'aarch64'}.get(platform.machine().lower(), platform.machine().lower())
    target = arch + ('-unknown-linux-musl' if sys.platform.startswith('linux') else '-apple-darwin')
    os_name = 'linux' if sys.platform.startswith('linux') else 'darwin'
    package = f'codex-{os_name}-' + {'x86_64': 'x64', 'aarch64': 'arm64'}.get(arch, arch)
    for location in (home / '.local/bin/codex', shutil.which('codex'), '/usr/local/bin/codex', '/opt/homebrew/bin/codex'):
        if not location or not Path(location).is_absolute():
            continue
        try:
            path = Path(location).resolve(strict=True)
        except (OSError, RuntimeError):
            continue
        if path.name == 'codex.js' and path.parent.name == 'bin' and path.parents[1].name == 'codex' and path.parents[2].name == '@openai':
            base = path.parents[1]
            candidates = [parent / 'vendor' / target / subdir / 'codex'
                          for parent in (base, base / 'node_modules/@openai' / package, base.parent / package)
                          for subdir in ('bin', 'codex')]
        else:
            candidates = [path]
        for candidate in candidates:
            try:
                if candidate.is_file() and _native_codex(candidate, home):
                    return str(candidate)
            except (OSError, ValueError):
                continue
    raise InstanceError('Codex native executable is unavailable')


def validate_codex_login(value, root):
    if value is None:
        return None
    keys = {'mode', 'account_slot', 'login_home', 'codex_home', 'cli'}
    if (type(value) is not dict or set(value) != keys or value['mode'] != 'test_slot'
            or root.parent.parts[-3:] != ('.adk', 'dev', 'instances')):
        raise InstanceError('explicit dedicated Codex login required')
    slot = codex_slot_dir(root.parents[3], value['account_slot'])
    if (value['login_home'] != str(slot) or value['codex_home'] != str(provider_home(root, 'codex'))
            or type(value['cli']) is not str or not Path(value['cli']).is_absolute() or '..' in Path(value['cli']).parts):
        raise InstanceError('Codex login binding differs from its dedicated location')
    return dict(value)


def host_codex_login(home, slot, root, cli=None):
    directory = codex_slot_dir(home, slot)
    value = {'mode': 'test_slot', 'account_slot': slot, 'login_home': str(directory),
             'codex_home': str(provider_home(root, 'codex'))}
    check_codex_slot(value)
    if cli is None:
        cli = discover_codex_cli(home)
    else:
        try:
            valid = _native_codex(cli, home)
        except (OSError, ValueError):
            valid = False
        if not valid:
            raise InstanceError('Codex native executable is unavailable')
    return validate_codex_login({**value, 'cli': str(cli)}, root)


CHANNEL_MODELS = {
    'claude': {'model': 'haiku', 'reasoning_effort': 'low'},
    'codex': {'model': 'gpt-6-luna', 'reasoning_effort': 'low'},
}


def provider_home(root: Path, provider: str) -> Path:
    return root / "home/.adk/profiles" / provider / f"test-{provider}"


def _org_home(root, provider, claude_login):
    if provider == "claude" and claude_login:
        return claude_login["config_dir"]
    return str(provider_home(root, provider))


def _workspace(root, provider, claude_login):
    return str(claude_workspace(root, claude_login) if provider == "claude" else root / "home/workspaces" / provider)


def active_channels(profile):
    channels = profile["channels"]
    phase = profile["features"].get("move_phase")
    return channels[1:] if phase == "write" else channels[:1] if phase == "return" else channels


def build_org(root: Path, profile: dict, claude_login=None) -> dict:
    peers = profile["features"].get("peer_agents", False)
    return {
        "version": 1, "name": "Isolated test instance",
        "provider_auth_profiles": {
            f"test-{provider}": {"provider": provider, "home": _org_home(root, provider, claude_login), "env": {}}
            for provider in PROVIDERS
        },
        # Both channels follow the active AI's named account, including after !model.
        "provider_auth_primary_profiles": {provider: f"test-{provider}" for provider in PROVIDERS},
        "agents": {
            provider: {"display_name": f"Test {provider.title()}", "provider": provider,
                       "prompt_file": str(root / "config/agents" / f"{provider}.md"),
                       "workspace": _workspace(root, provider, claude_login),
                       "peer_agents": peers}
            for provider in PROVIDERS
        },
        "channels": {"by_id": {
            channel: {"agent": channel_agent(profile, provider), "provider": provider, "peer_agents": peers,
                      "workspace": _workspace(root, provider, claude_login)}
            for provider, channel in zip(PROVIDERS, active_channels(profile))
        }},
    }


def declared_hosts(root: Path, instance_id: str) -> dict:
    return {
        "tmux": {"socket": str(root / "runtime/tmux/socket"),
                 "tmpdir": str(root / "runtime/tmux"), "prefix": "AdkTest-" + instance_id},
        "hc": {"socket": str(root / "runtime/hc/socket"),
               "home": str(root / "hc-home"), "session": "adk-test-" + instance_id,
               "endpoint_key": "test-" + instance_id},
    }


def build_config(root: Path, profile: dict, api_port: int, pg_port: int,
                 instance_id: str, claude_login=None) -> dict:
    features = profile["features"]
    channels = active_channels(profile)
    peers = features.get("peer_agents", False)
    ids = [int(channel) for channel in channels]
    database_name = "adktest_" + instance_id.replace("-", "")
    api_url = f"http://127.0.0.1:{api_port}"
    hc = declared_hosts(root, instance_id)["hc"]
    project_dir = _workspace(root, "claude", claude_login)
    project_repo = "adk-test-local/session-check"
    agents = {}
    bots = {}
    for provider, channel in zip(PROVIDERS, profile["channels"]):
        agent = features.get("claude_agent", {}) if provider == "claude" else {}
        agent_id = channel_agent(profile, provider)
        owner = agents.setdefault(agent_id, {
            "id": agent_id,
            "name": f"Test {provider.title()}",
            "provider": provider,
            **({"kind": "secretary"} if agent.get("kind") == "secretary" else {}),
            "peer_directory": peers,
            "peer_keywords": [],
            "preferred_intake_node_labels": [],
            "channels": {},
        })
        owner["channels"][provider] = {
            "id": channel,
            "provider": provider,
            "peer_agents": peers,
            "workspace": _workspace(root, provider, claude_login),
            **CHANNEL_MODELS[provider],
            **({"model": agent["model"]} if "model" in agent else {}),
            "prompt_file": str(root / "config" / "agents" / f"{provider}.md"),
        }
        if features.get("move_phase"):
            if provider == "claude":
                owner["channels"][provider]["id"] = channels[0]
            else:
                del owner["channels"][provider]
        bots[provider] = {
            "provider": provider,
            "auth": {
                "allowed_channel_ids": ids,
                "require_mention_channel_ids": [],
                "allowed_tools": [
                    "Bash", "Read", "Edit", "Write", "Glob", "Grep", "Task", "TaskOutput", "TaskStop",
                    "WebFetch", "WebSearch", "NotebookEdit", "Skill", "TaskCreate", "TaskGet", "TaskUpdate",
                    "TaskList", "Monitor", "BashOutput", "KillBash", "SlashCommand", "AskUserQuestion",
                    "EnterPlanMode", "ExitPlanMode",
                ],
                "allowed_bot_ids": [int(profile["bots"]["driver"])],
                "allowed_user_ids": [int(profile["human_user"])] if "human_user" in profile else [],
                "allow_all_users": False,
            },
        }
    workspaces = {
        "lab": {
            "name": "Test projects",
            "decision_agent": "claude",
            "ops_alerts": True,
            "tools_dir": project_dir,
        },
    }
    if features.get("project_goals"):
        workspaces["goalcheck"] = {
            "name": "Goal review",
            "decision_agent": "claude",
            "tools_dir": str(root / "goal-tools"),
            "tools": {
                "draft": {"argv": ["pages", "draft"]},
                "count": {"argv": ["pages", "count"], "measures": ["pages"]},
            },
        }
    return {
        "server": {
            "host": "127.0.0.1", "port": api_port,
            "allow_insecure_nonloopback_bind": False,
        },
        # Remote human input needs an explicit owner as well as the allow list (`DiscordBotSettings::allows_human_input`).
        "discord": {
            "bots": bots, "decisions": {"quiet_categories": [profile["category_id"]]},
            "channel_ai_switch": [a["id"] for a in agents.values()] if profile.get("name") in PROFILE_NAMES else [],
            **({"owner_id": int(profile["human_user"])} if "human_user" in profile else {}),
        },
        "agents": list(agents.values()),
        "workspaces": workspaces,
        "providers": {
            provider: {"transcript_homes": []}
            for provider in PROVIDERS
        },
        "data": {"dir": str(root / "data")},
        "database": {
            "enabled": True, "host": "127.0.0.1", "port": pg_port,
            "dbname": database_name, "user": database_name,
            "pool_max": 4, "foreground_reserve": 1,
        },
        "cluster": {
            "enabled": True,
            "instance_id": instance_id,
            "role": "hub", "runtime_profile": "full",
            "api_base_url": api_url,
            "gateway_preferred_instance_id": instance_id,
            "nodes": {}, "labels": [],
            "intake_routing": {
                "enabled": True,
                "mode": features["env"]["ADK_INTAKE_ROUTING_MODE"],
                "owner_authority_channel_ids": channels,
                "input_fallback_enabled": False,
                "input_fallback_pilot_channel_ids": [],
                "input_fallback_pair_instance_ids": [],
            },
        },
        "tui_o": {
            "writer": {
                "channels": ids if features["tui_writer"] else [],
                "all_tui": False, "late_adopt": True, "dormant_channels": [],
            },
            "turn": {
                "channels": ids if features["tui_turn"] else [],
                "all_owned": False,
            },
        },
        "routines": {
            "enabled": features.get("routines", False), "dir": str(root / "routines"),
            "additional_dirs": [],
            "hot_reload": False,
        },
        "github": {
            "repos": [project_repo],
            "repo_dirs": {project_repo: project_dir},
            "sync_interval_minutes": 0,
        },
        "mcp_servers": {},
        "review": {"enabled": False},
        "memory": {
            "backend": "file", "shared_knowledge_injection": "off",
            "file": {
                "sak_path": str(root / "data" / "memory" / "knowledge.md"),
                "ltm_root": str(root / "data" / "memory" / "long-term"),
            },
            "mcp": {"endpoint": "", "access_key_env": ""},
        },
        "session_hosts": {"herdr_core": {"endpoints": {hc["endpoint_key"]: {
            "execution_node": instance_id, "socket_path": str(hc_socket(root)),
        }}, "channels": dict.fromkeys(channels, hc["endpoint_key"])}},
        "config_hot_reload": features.get("config_hot_reload", False),
    }
