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

from .files import InstanceError, _open_dir, read_regular_text, safe_absolute
from .profile import home_cycle, AGY_ACP_PROFILE, profile_spec

HERDR_CONFIG = "[session]\nresume_agents_on_restore = false\n"
HERDR_HOME = Path("herdr-home")
HERDR_CONFIG_FILE = Path(".config/herdr/config.toml")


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
    # Keep old declarations removable; new prepares select the instance data home.
    allowed_data = {claude_slot_dir(home, value['account_slot'])} if value['mode'] == 'test_slot' else {home / '.claude'}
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
        'login_home': str(home), 'config_dir': str(home / '.claude'),
        'cli': str((home / '.local/bin/claude').resolve(strict=True))}, home)


def claude_slot_dir(home, slot):
    return safe_absolute(home) / CLAUDE_SLOTS / f'slot-{slot}'


class BlockedClaudeLogin(InstanceError):
    """The dedicated Claude test slot carries no one-time login yet."""

    def __init__(self, value):
        super().__init__('Claude test login slot has no login')
        slot = claude_slot_dir(value['login_home'], value['account_slot'])
        self.login = [f'install -d -m 700 {slot}', f'CLAUDE_CONFIG_DIR={slot} {value["cli"]} --dangerously-skip-permissions',
                      'accept the prompts, run /login once, then /exit']


def test_slot_claude_login(home, slot):
    """Hosts without a Keychain bind a dedicated slot directory, never the operating `~/.claude`."""
    home = safe_absolute(home)
    try:
        cli = str((home / '.local/bin/claude').resolve(strict=True))
    except OSError:
        raise InstanceError('Claude CLI is unavailable') from None
    return validate_claude_login({'mode': 'test_slot', 'account_slot': slot, 'login_home': str(home),
                                  'config_dir': str(claude_slot_dir(home, slot)), 'cli': cli}, home)


def host_claude_login(home, slot):
    return active_claude_login(home) if sys.platform == 'darwin' else test_slot_claude_login(home, slot)


def check_claude_slot(value):
    """Admit a test slot by metadata only; its credential file is never opened."""
    if value['mode'] != 'test_slot':
        return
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
        raise BlockedClaudeLogin(value) from None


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


class BlockedAgyLogin(InstanceError):
    """The dedicated agy login home cannot be shown to carry zero MCP servers."""


AGY_CLI_CANDIDATES = ('/opt/homebrew/bin/agy', '/usr/local/bin/agy')
AGY_MODEL = 'gemini-4-hydrogen-low'
CHANNEL_MODELS = {
    'claude': {'model': 'haiku', 'reasoning_effort': 'low'},
    'codex': {'model': 'gpt-6-luna', 'reasoning_effort': 'low'},
    'antigravity': {'model': AGY_MODEL},
}


def validate_agy_login(value, root):
    """Bind agy to `<instances parent>/agy-login`, never the real or instance HOME."""
    if (type(value) is not dict or set(value) != {'mode', 'login_home', 'cli'}
            or value['mode'] != 'dedicated_home'
            or not isinstance(value['login_home'], str) or not isinstance(value['cli'], str)):
        raise InstanceError('explicit dedicated agy login required')
    root = safe_absolute(root)
    cli = safe_absolute(value['cli'])
    try:
        metadata = cli.lstat()
    except OSError:
        raise InstanceError('agy CLI is unavailable') from None
    if (safe_absolute(value['login_home']) != root.parent.parent / 'agy-login'
            or not stat.S_ISREG(metadata.st_mode) or not os.access(cli, os.X_OK)):
        raise InstanceError('agy login binding is not the dedicated location')
    return dict(value)


def discover_agy_login(home, root):
    cli = next((Path(p).resolve(strict=True) for p in AGY_CLI_CANDIDATES if Path(p).exists()), None)
    if cli is None:
        raise InstanceError('agy CLI is unavailable')
    return validate_agy_login({'mode': 'dedicated_home', 'login_home': str(safe_absolute(home) / '.adk/dev/agy-login'),
                               'cli': str(cli)}, root)


def check_agy_login_home(value):
    """Admit only a private login home whose agy MCP config is absent or empty."""
    home = safe_absolute(value['login_home'])
    try:
        metadata = home.lstat()
        if not stat.S_ISDIR(metadata.st_mode) or metadata.st_uid != os.geteuid() or metadata.st_mode & 0o077:
            raise ValueError()
        path = safe_absolute(home / '.gemini/config/mcp_config.json')
        if not os.path.lexists(path):
            return
        text = read_regular_text(path)  # agy itself creates this file empty on its first run
        servers = json.loads(text).get('mcpServers', {}) if text else {}
        if type(servers) is not dict or servers:
            raise ValueError()
    except (OSError, ValueError, AttributeError, InstanceError):
        raise BlockedAgyLogin('agy login home MCP state is not empty') from None


def provider_home(root: Path, provider: str) -> Path:
    return root / "home/.adk/profiles" / provider / f"test-{provider}"


def _org_home(root, provider, claude_login, agy_login):
    if provider == "claude" and claude_login:
        return claude_login["config_dir"]
    if provider == "antigravity":
        return agy_login["login_home"]
    return str(provider_home(root, provider))


def runtime_entry(provider):
    return {} if provider == "antigravity" else {"runtime": "tui"}


def build_org(root: Path, profile: dict, claude_login=None, agy_login=None) -> dict:
    providers = profile_spec(profile)["providers"]
    return {
        "version": 1, "name": "Isolated test instance",
        "provider_auth_profiles": {
            f"test-{provider}": {"provider": provider, "home": _org_home(root, provider, claude_login, agy_login), "env": {}}
            for provider in providers
        },
        "provider_auth_primary_profiles": {provider: f"test-{provider}" for provider in providers},
        "agents": {
            provider: {"display_name": f"Test {provider.title()}", "provider": provider,
                       "prompt_file": str(root / "config/agents" / f"{provider}.md"),
                       "workspace": str(root / "home/workspaces" / provider),
                       "peer_agents": False, "auth_profile": f"test-{provider}"}
            for provider in providers
        },
        "channels": {"by_id": {
            channel: {"agent": provider, "provider": provider, "peer_agents": False,
                      "workspace": str(root / "home/workspaces" / provider), "auth_profile": f"test-{provider}"}
            for provider, channel in zip(providers, profile["channels"])
        }},
    }


def declared_hosts(root: Path, instance_id: str) -> dict:
    return {
        "tmux": {"socket": str(root / "runtime/tmux/socket"),
                 "tmpdir": str(root / "runtime/tmux"), "prefix": "AdkTest-" + instance_id},
        "herdr": {"socket": str(root / "runtime/herdr/socket"),
                  "home": str(root / HERDR_HOME), "session": "adk-test-" + instance_id,
                  "endpoint_key": "test-" + instance_id},
    }


def build_config(root: Path, profile: dict, api_port: int, pg_port: int,
                 instance_id: str, *, standby=False) -> dict:
    if standby and not home_cycle(profile):
        raise InstanceError("standby requires the isolated ACP home-cycle profile")
    recorded_acp = profile["name"] == AGY_ACP_PROFILE
    features = profile["features"]
    channels = profile["channels"]
    ids = [int(channel) for channel in channels]
    herdr_claude = features.get("herdr_claude") is True
    herdr_codex = features.get("herdr_codex") is True
    herdr_channels = channels if recorded_acp or herdr_claude else channels[1:] if herdr_codex else []
    database_name = "adktest_" + instance_id.replace("-", "")
    api_url = f"http://127.0.0.1:{api_port}"
    capacity = features["capacity_aware"]
    herdr = declared_hosts(root, instance_id)["herdr"]
    agents = []
    bots = {}
    providers = profile_spec(profile)["providers"]
    for provider, channel in zip(providers, channels):
        agents.append({
            "id": provider,
            **({"o_home": instance_id} if home_cycle(profile) else {}),
            "name": f"Test {provider.title()}",
            "provider": provider,
            "auth_profile": f"test-{provider}",
            "peer_directory": False,
            "peer_keywords": [],
            "preferred_intake_node_labels": [],
            "channels": {provider: {
                "id": channel,
                "provider": provider,
                "auth_profile": f"test-{provider}",
                **runtime_entry(provider),
                "peer_agents": False,
                "workspace": str(root / "home/workspaces" / provider),
                **CHANNEL_MODELS[provider],
                "prompt_file": str(root / "config" / "agents" / f"{provider}.md"),
            }},
        })
        bots[provider] = {
            "provider": provider,
            "agent": provider,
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
    return {
        "server": {
            "host": "127.0.0.1", "port": api_port,
            "allow_insecure_nonloopback_bind": False,
        },
        # Remote human input needs an explicit owner as well as the allow list (`DiscordBotSettings::allows_human_input`).
        "discord": {"bots": bots, **({"owner_id": int(profile["human_user"])} if "human_user" in profile else {})},
        "agents": agents,
        "providers": {
            provider: {**runtime_entry(provider), "transcript_homes": []}
            for provider in providers
        },
        "data": {"dir": str(root / "data")},
        "database": {
            "enabled": True, "host": "127.0.0.1", "port": pg_port,
            "dbname": database_name, "user": database_name,
            "pool_max": 4, "foreground_reserve": 1,
        },
        "cluster": {
            "enabled": capacity,
            "instance_id": instance_id + "-standby" if standby else instance_id,
            "role": "hub", "runtime_profile": "full",
            "execution_slots": 1 if capacity else None,
            "api_base_url": api_url,
            "gateway_preferred_instance_id": instance_id,
            "nodes": {}, "labels": [],
            "intake_routing": {
                "enabled": capacity,
                "mode": features["env"]["ADK_INTAKE_ROUTING_MODE"],
                "capacity_aware": capacity,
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
        "github": {"repos": [], "repo_dirs": {}},
        "mcp_servers": {}, "review_mcp_allowlist": [],
        "review": {"enabled": False},
        "memory": {
            "backend": "file", "shared_knowledge_injection": "off",
            "file": {
                "sak_path": str(root / "data" / "memory" / "knowledge.md"),
                "sam_path": str(root / "data" / "memory" / "shared"),
                "ltm_root": str(root / "data" / "memory" / "long-term"),
            },
            "mcp": {"endpoint": "", "access_key_env": ""},
        },
        "session_hosts": {"herdr": {"endpoints": {herdr["endpoint_key"]: {
            "mode": "user_default", "execution_node": instance_id,
            "socket_path": herdr["socket"], "herdr_home": herdr["home"],
            "herdr_session": herdr["session"],
        }}, "channels": dict.fromkeys(herdr_channels, herdr["endpoint_key"])}},
        **({"runtime": {
            **({"herdr_turn_enabled": True} if herdr_claude else {}),
            "herdr_codex_turn_enabled": True,
            "herdr_cancel_enabled": True,
            "herdr_terminate_enabled": True,
        }} if herdr_claude or herdr_codex else {}),
        **({"agy_acp": {"enabled": True}} if recorded_acp else {}),
        "config_hot_reload": False,
    }
