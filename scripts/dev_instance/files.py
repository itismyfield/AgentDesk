"""Private instance files, with no legacy credential migration or link following."""

from __future__ import annotations

import json
import os
import re
import shutil
import stat
import subprocess
import uuid
from pathlib import Path


LIVE_CREDENTIAL_NAMES = frozenset({"claude_bot_token", "codex_bot_token", "command_bot_token", "notify_bot_token"})
AGY_CREDENTIAL_NAMES = frozenset({"antigravity_bot_token", "command_bot_token", "notify_bot_token"})
# Optional agy provider key beside the bot tokens; it is never probed on Discord.
AGY_PROVIDER_CREDENTIAL_NAMES = frozenset({"gemini_api_key"})
# Each live profile admits exactly one of these credential sets.
ADMISSION_NAME_SETS = (LIVE_CREDENTIAL_NAMES, AGY_CREDENTIAL_NAMES)
STORED_CREDENTIAL_NAMES = LIVE_CREDENTIAL_NAMES | AGY_CREDENTIAL_NAMES | AGY_PROVIDER_CREDENTIAL_NAMES
AGY_CLI_LOG_LINK = ("home", ".gemini", "antigravity-cli", "cli.log")
LAYOUT_DIRS = (
    "config", "runtime", "data", "logs", "outputs", "credential",
    "postgres", "postgres/data", "postgres/socket", "routines", "config/agents",
    "data/memory", "data/memory/shared", "data/memory/long-term", "data/memory/auto",
    "home", "home/workspaces", "home/workspaces/claude", "home/workspaces/codex",
    "tmp", "xdg", "home/.adk", "home/.adk/profiles",
    "home/.adk/profiles/claude", "home/.adk/profiles/claude/test-claude",
    "home/.adk/profiles/codex", "home/.adk/profiles/codex/test-codex",
)


class InstanceError(ValueError):
    """A declaration or instance file violates the isolated-instance contract."""


class BlockedBinary(InstanceError):
    """The lane binary needed for shared credential storage is unavailable."""


def safe_absolute(path: str | Path) -> Path:
    candidate = Path(path)
    if not candidate.is_absolute() or ".." in candidate.parts:
        raise InstanceError("path must be absolute and contain no parent traversal")
    current = Path(candidate.anchor)
    for part in candidate.parts[1:]:
        current /= part
        try:
            mode = current.lstat().st_mode
        except FileNotFoundError:
            continue
        except OSError:
            raise InstanceError("path ancestor is not a readable directory") from None
        if stat.S_ISLNK(mode):
            raise InstanceError("symlink paths are not allowed")
    if any(a.casefold() == ".adk" and b.casefold() == "release" for a, b in zip(candidate.parts, candidate.parts[1:])):
        raise InstanceError("release subtree is not allowed")
    return candidate


def instance_root(base: str | Path, instance_id: str) -> Path:
    try:
        valid = str(uuid.UUID(instance_id)) == instance_id
    except (ValueError, TypeError, AttributeError):
        valid = False
    if not valid:
        raise InstanceError("instance ID must be a canonical UUID")
    return safe_absolute(safe_absolute(base) / instance_id)


def _open_dir(path: Path, *, raise_missing: bool = False) -> int:
    safe_absolute(path)
    descriptor = os.open(path.anchor, os.O_RDONLY | os.O_DIRECTORY)
    try:
        for part in path.parts[1:]:
            child = os.open(part, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW, dir_fd=descriptor)
            os.close(descriptor)
            descriptor = child
        return descriptor
    except OSError as error:
        os.close(descriptor)
        if raise_missing and isinstance(error, FileNotFoundError):
            raise
        raise InstanceError("instance directory cannot be opened without following links") from None


def _child_parts(relative: str | Path) -> tuple[str, ...]:
    path = Path(relative)
    if path.is_absolute() or not path.parts or ".." in path.parts:
        raise InstanceError("instance child path must be relative without parent traversal")
    return path.parts


def _open_parent(root: Path, relative: str | Path, private=False) -> tuple[int, str]:
    parts = _child_parts(relative)
    descriptor = _open_dir(root)
    try:
        for part in parts[:-1]:
            if private and (os.fstat(descriptor).st_uid != os.geteuid()
                            or stat.S_IMODE(os.fstat(descriptor).st_mode) != 0o700):
                raise InstanceError("live ancestor must be private and owned")
            child = os.open(part, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW, dir_fd=descriptor)
            os.close(descriptor)
            descriptor = child
        if private and (os.fstat(descriptor).st_uid != os.geteuid()
                        or stat.S_IMODE(os.fstat(descriptor).st_mode) != 0o700):
            raise InstanceError("live ancestor must be private and owned")
        return descriptor, parts[-1]
    except (OSError, InstanceError):
        os.close(descriptor)
        raise InstanceError("instance child directory is invalid") from None


def _socket_witnesses(root, live_sockets):
    """The caller proves child ownership before supplying these exact socket identities."""
    if live_sockets is None:
        return {}
    if type(live_sockets) is not dict:
        raise InstanceError("invalid live socket witnesses")
    if not live_sockets:
        return {}
    try:
        declaration = json.loads(read_regular_text(root / "manifest.json"))
        port = declaration["postgres"]["port"]
        herdr = Path(declaration["hosts"]["herdr"]["socket"])
        if type(port) is not int or port not in range(25432, 25448) or herdr != root / "runtime/herdr/socket":
            raise ValueError()
        allowed = {root / "postgres/socket" / f".s.PGSQL.{port}", root / f".s.PGSQL.{port}",
                   herdr, Path(str(herdr) + "-client.sock"), root / "runtime/keeper.sock",
                   root / "runtime/tmux/socket"}
        result = {}
        for value, identity in live_sockets.items():
            path = safe_absolute(value)
            if path == root / "runtime/tmux/socket" and declaration["hosts"]["tmux"]["socket"] != str(path):
                raise ValueError()
            pane = path.parent == root / "tmp/cc-socks" and re.fullmatch(r"[1-9][0-9]*\.sock", path.name)
            if (path not in allowed and not pane) or type(identity) is not tuple or len(identity) != 2 \
                    or any(type(item) is not int or item < 0 for item in identity):
                raise ValueError()
            relative = path.relative_to(root)
            parent, name = _open_parent(root, relative, private=True)
            try:
                metadata = os.stat(name, dir_fd=parent, follow_symlinks=False)
                if (not stat.S_ISSOCK(metadata.st_mode) or metadata.st_uid != os.geteuid()
                        or (metadata.st_dev, metadata.st_ino) != identity):
                    raise ValueError()
            finally:
                os.close(parent)
            result[relative.parts] = identity
        return result
    except (OSError, ValueError, TypeError, KeyError):
        raise InstanceError("live socket witness differs from its declaration") from None


def credential_alias(root, relative, descriptor, metadata):
    """Recognize the sole native compatibility link without traversing its target."""
    if tuple(relative) != ('config', 'credential') or not stat.S_ISLNK(metadata.st_mode):
        return False
    if metadata.st_uid != os.geteuid() or metadata.st_nlink != 1:
        raise InstanceError('credential alias must be an owned single link')
    raw_target = os.readlink(relative[-1], dir_fd=descriptor)
    target = Path(raw_target)
    parts = target.parts[1:] if not target.is_absolute() and target.parts[:1] == ('..',) else target.parts
    if raw_target != str(target) or any(part == '..' for part in parts):
        raise InstanceError('credential alias target is not a canonical path')
    candidate = Path(os.path.normpath(target if target.is_absolute() else Path(root).joinpath(*relative[:-1], target)))
    if not candidate.is_relative_to(root):
        raise InstanceError('credential alias target is outside the instance root')
    if candidate != Path(root) / 'credential':
        raise InstanceError('credential alias must target the canonical credential directory')
    candidate = safe_absolute(candidate)
    try:
        destination = candidate.lstat()
    except FileNotFoundError:
        # Cleanup may have already removed this internal directory; unlink only the alias.
        destination = None
    current = os.stat(relative[-1], dir_fd=descriptor, follow_symlinks=False)
    if ((destination is not None and (not stat.S_ISDIR(destination.st_mode) or destination.st_uid != os.geteuid()))
            or (current.st_dev, current.st_ino) != (metadata.st_dev, metadata.st_ino)):
        raise InstanceError('credential alias target or identity changed')
    return True


def codex_arg0_path(relative) -> bool:
    return (
        len(relative) == 9
        and relative[:6] == ("home", ".adk", "profiles", "codex", "test-codex", "tmp")
        and relative[6] in {"arg0-macos", "arg0-linux"}
        and re.fullmatch(r"codex-arg0[A-Za-z0-9_-]+", relative[7]) is not None
        and (relative[8] in {"applypatch", "apply_patch"}
             or (relative[6] == "arg0-linux" and relative[8] == "codex-linux-sandbox"))
    )


def codex_arg0_link(root, relative, descriptor, metadata) -> bool:
    try:
        if not stat.S_ISLNK(metadata.st_mode) or not codex_arg0_path(relative):
            return False
        uid = os.geteuid()
        if metadata.st_uid != uid or metadata.st_nlink != 1 or os.fstat(descriptor).st_uid != uid:
            return False
        from .manifest import read_json
        declaration = read_json(Path(root) / "manifest.json")
        login = declaration.get("codex_login") if isinstance(declaration, dict) else None
        cli = login.get("cli") if isinstance(login, dict) else None
        if not isinstance(cli, str) or os.readlink(relative[-1], dir_fd=descriptor) != cli:
            return False
        target = safe_absolute(cli)
        mode = target.lstat().st_mode
        if not stat.S_ISREG(mode) or mode & 0o022 or not os.access(target, os.X_OK):
            return False
        current = os.stat(relative[-1], dir_fd=descriptor, follow_symlinks=False)
        return (
            stat.S_ISLNK(current.st_mode)
            and (current.st_dev, current.st_ino, current.st_uid, current.st_nlink)
            == (metadata.st_dev, metadata.st_ino, uid, 1)
        )
    except (OSError, ValueError, KeyError, TypeError):
        return False


def agy_cli_log_link(relative, descriptor, metadata):
    if relative != AGY_CLI_LOG_LINK or not stat.S_ISLNK(metadata.st_mode):
        return False
    uid = os.geteuid()
    if metadata.st_uid != uid or metadata.st_nlink != 1:
        return False
    try:
        if os.fstat(descriptor).st_uid != uid:
            return False
        target = re.fullmatch(r"log/(cli-[^/]+\.log)", os.readlink(relative[-1], dir_fd=descriptor))
        if target is None:
            return False
        directory = os.open("log", os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW, dir_fd=descriptor)
        try:
            opened = os.fstat(directory)
            log = os.stat(target[1], dir_fd=directory, follow_symlinks=False)
            current_dir = os.stat("log", dir_fd=descriptor, follow_symlinks=False)
            current = os.stat(relative[-1], dir_fd=descriptor, follow_symlinks=False)
            return (
                stat.S_ISREG(log.st_mode) and log.st_uid == uid and log.st_nlink == 1
                and (current_dir.st_dev, current_dir.st_ino, current_dir.st_uid)
                == (opened.st_dev, opened.st_ino, uid)
                and stat.S_ISLNK(current.st_mode)
                and (current.st_dev, current.st_ino, current.st_uid, current.st_nlink)
                == (metadata.st_dev, metadata.st_ino, uid, 1)
            )
        finally:
            os.close(directory)
    except OSError:
        return False


def validate_tree(root: str | Path, live_sockets=None) -> None:
    root = safe_absolute(root)
    sockets = _socket_witnesses(root, live_sockets)
    descriptor = _open_dir(root)
    try:
        if stat.S_IMODE(os.fstat(descriptor).st_mode) != 0o700:
            raise InstanceError("instance root permissions must be 0700")
        _validate_directory(descriptor, (), sockets, root)
    finally:
        os.close(descriptor)


def check_profile_credential_names(listed, names) -> None:
    optional = AGY_PROVIDER_CREDENTIAL_NAMES if names == AGY_CREDENTIAL_NAMES else frozenset()
    if names not in ADMISSION_NAME_SETS or set(listed) - optional != names:
        raise InstanceError("explicit live mode requires exactly the profile credentials")


def require_profile_credentials(root: str | Path, names) -> None:
    credentials = _open_dir(safe_absolute(root) / "credential")
    try:
        check_profile_credential_names(os.listdir(credentials), names)
        values = set()
        for name in names:
            leaf = os.open(name, os.O_RDONLY | os.O_NOFOLLOW, dir_fd=credentials)
            with os.fdopen(leaf, "rb") as source:
                values.add(_token_bytes(source.read(4098)))
        if len(values) != len(names):
            raise InstanceError("credentials must be distinct")
    finally:
        os.close(credentials)


def recorded_relay_socket(root, relative, descriptor, metadata):
    if (len(relative) != 4 or relative[0] != "ar"
            or relative[2:] != ("relay", "control.sock")
            or not re.fullmatch(r"[0-9a-f]{32}", relative[1]) or not stat.S_ISSOCK(metadata.st_mode)):
        return False
    from ..agy_acp_rollback import nonce, relay_header
    from .profile import AGY_ACP_PROFILE, snowflake
    try:
        declaration = json.loads(read_regular_text(root / "manifest.json"))
        profile = declaration["profile"]
        owned = os.fstat(descriptor)
        directory = root.joinpath(*relative[:-1])
        token = lambda entry: (entry.st_dev, entry.st_ino)
        if (profile["name"] != AGY_ACP_PROFILE or declaration["root"] != str(root)
                or len(profile["channels"]) != 1 or metadata.st_uid != os.geteuid()
                or stat.S_IMODE(metadata.st_mode) != 0o600 or metadata.st_nlink != 1
                or owned.st_uid != os.geteuid() or stat.S_IMODE(owned.st_mode) != 0o700
                or token(directory.lstat()) != token(owned)):
            return False
        relay_header(directory, nonce(relative[1]), int(snowflake(profile["channels"][0])))
        current = os.stat(relative[-1], dir_fd=descriptor, follow_symlinks=False)
        return token(current) == token(metadata)
    except (OSError, ValueError, KeyError, TypeError, AttributeError):
        return False


def _validate_directory(descriptor: int, relative: tuple[str, ...], sockets, root) -> None:
    for name in os.listdir(descriptor):
        child = relative + (name,)
        metadata = os.stat(name, dir_fd=descriptor, follow_symlinks=False)
        if (credential_alias(root, child, descriptor, metadata)
                or agy_cli_log_link(child, descriptor, metadata)
                or codex_arg0_link(root, child, descriptor, metadata)):
            continue
        if stat.S_ISLNK(metadata.st_mode):
            raise InstanceError("instance tree contains a symlink")
        if name.casefold() in {"credential", "credentials"} and child != ("credential",):
            raise InstanceError("legacy credential subtree is not allowed")
        if child in sockets:
            if (not stat.S_ISSOCK(metadata.st_mode) or metadata.st_uid != os.geteuid()
                    or (metadata.st_dev, metadata.st_ino) != sockets[child]):
                raise InstanceError("live socket was replaced")
        elif relative == ("credential",):
            if name not in STORED_CREDENTIAL_NAMES or not stat.S_ISREG(metadata.st_mode):
                raise InstanceError("unknown credential entry is not allowed")
            if stat.S_IMODE(metadata.st_mode) != 0o600 or metadata.st_nlink != 1 or metadata.st_size == 0:
                raise InstanceError("credential must be a nonempty private regular file")
        elif stat.S_ISDIR(metadata.st_mode):
            if child == ("credential",) and stat.S_IMODE(metadata.st_mode) != 0o700:
                raise InstanceError("credential directory permissions must be 0700")
            nested = os.open(name, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW, dir_fd=descriptor)
            try:
                _validate_directory(nested, child, sockets, root)
            finally:
                os.close(nested)
        elif not stat.S_ISREG(metadata.st_mode) and not recorded_relay_socket(root, child, descriptor, metadata):
            raise InstanceError("instance tree contains a non-regular entry")
        elif child == ("credential",):
            raise InstanceError("credential directory is not a directory")


def create_layout(root: str | Path, initialize=None) -> None:
    root = safe_absolute(root)
    parent_fd = _open_dir(root.parent)
    try:
        try:
            os.mkdir(root.name, 0o700, dir_fd=parent_fd)
        except OSError:
            raise InstanceError("instance root must be fresh") from None
        descriptor = os.open(root.name, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW, dir_fd=parent_fd)
        try:
            os.fchmod(descriptor, 0o700)
            for relative in LAYOUT_DIRS:
                parent, name = _open_parent(root, relative)
                try:
                    os.mkdir(name, 0o700, dir_fd=parent)
                    child = os.open(name, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW, dir_fd=parent)
                    try:
                        os.fchmod(child, 0o700)
                    finally:
                        os.close(child)
                finally:
                    os.close(parent)
            if initialize is not None:
                initialize()
        except BaseException:
            for name in os.listdir(descriptor):
                if stat.S_ISDIR(os.stat(name, dir_fd=descriptor, follow_symlinks=False).st_mode):
                    shutil.rmtree(name, dir_fd=descriptor)
                else:
                    os.unlink(name, dir_fd=descriptor)
            if os.path.samestat(os.fstat(descriptor), os.stat(root.name, dir_fd=parent_fd, follow_symlinks=False)):
                os.rmdir(root.name, dir_fd=parent_fd)
            raise
        finally:
            os.close(descriptor)
    finally:
        os.close(parent_fd)


def _write_private(root: Path, relative: str | Path, data: bytes, *, private=False) -> None:
    if _child_parts(relative)[0].casefold() == "credential":
        raise InstanceError("credentials require the shared Rust writer")
    validate_tree(root)
    parent, name = _open_parent(root, relative, private=private)
    try:
        descriptor = os.open(name, os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW, 0o600, dir_fd=parent)
        try:
            os.fchmod(descriptor, 0o600)
            with os.fdopen(descriptor, "wb", closefd=False) as output:
                output.write(data)
                output.flush()
                os.fsync(descriptor)
        finally:
            os.close(descriptor)
    except OSError:
        raise InstanceError("private instance file must be new and writable") from None
    finally:
        os.close(parent)


def write_private_json(root: str | Path, relative: str | Path, data: object) -> None:
    _write_private(safe_absolute(root), relative, (json.dumps(data, indent=2, sort_keys=True) + "\n").encode())


def write_private_text(root: str | Path, relative: str | Path, text: str) -> None:
    _write_private(safe_absolute(root), relative, text.encode())


def open_attempt_text(root, relative):
    parent, name = _open_parent(root, relative, private=True)
    try:
        return os.fdopen(os.open(name, os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW, 0o600, dir_fd=parent), 'w')
    finally:
        os.close(parent)


def save_attempt_text(root, relative, content):
    with open_attempt_text(root, relative) as output:
        output.write(content)


def publish_runtime(root, relative, data, expected_identity=None, live_sockets=None):
    """Update only the pinned owned inode; a partial JSON read must remain HOLD."""
    if _child_parts(relative) not in {("runtime", "resources-owner.json"), ("runtime", "instance-run.json")}:
        raise InstanceError("runtime publication target is not declared")
    try:
        encoded = (json.dumps(data, sort_keys=True, allow_nan=False) + "\n").encode()
    except (TypeError, ValueError, RecursionError):
        raise InstanceError("invalid runtime publication") from None
    if len(encoded) > 16384 or (expected_identity is not None and
            (type(expected_identity) is not tuple or len(expected_identity) != 2
             or any(type(item) is not int or item < 0 for item in expected_identity))):
        raise InstanceError("invalid bounded runtime publication")
    root = safe_absolute(root)
    validate_tree(root, live_sockets=live_sockets)
    parent, name = _open_parent(root, relative, private=True)
    descriptor = None
    try:
        flags = os.O_RDWR | os.O_NOFOLLOW | os.O_NONBLOCK
        descriptor = os.open(name, flags | (os.O_CREAT | os.O_EXCL if expected_identity is None else 0),
                             0o600, dir_fd=parent)
        metadata = os.fstat(descriptor)
        identity = (metadata.st_dev, metadata.st_ino)
        leaf = os.stat(name, dir_fd=parent, follow_symlinks=False)
        if (not stat.S_ISREG(metadata.st_mode) or metadata.st_uid != os.geteuid()
                or stat.S_IMODE(metadata.st_mode) != 0o600 or metadata.st_nlink != 1
                or (expected_identity is not None and identity != expected_identity)
                or (leaf.st_dev, leaf.st_ino) != identity or leaf.st_nlink != 1
                or leaf.st_uid != os.geteuid() or stat.S_IMODE(leaf.st_mode) != 0o600):
            raise InstanceError("runtime inode differs from its ownership witness")
        os.ftruncate(descriptor, 0)
        with os.fdopen(descriptor, "wb", closefd=False) as output:
            output.write(encoded)
            output.flush()
            os.fsync(descriptor)
        current_parent, current_name = _open_parent(root, relative, private=True)
        try:
            current = os.stat(current_name, dir_fd=current_parent, follow_symlinks=False)
            if ((current.st_dev, current.st_ino) != identity or current.st_nlink != 1
                    or current.st_uid != os.geteuid() or stat.S_IMODE(current.st_mode) != 0o600):
                raise InstanceError("runtime publication path changed")
        finally:
            os.close(current_parent)
        os.fsync(parent)
        return identity
    except OSError:
        raise InstanceError("runtime publication could not preserve its owned inode") from None
    finally:
        if descriptor is not None:
            os.close(descriptor)
        os.close(parent)


def read_regular_text(path: str | Path) -> str:
    path = safe_absolute(path)
    parent = _open_dir(path.parent)
    try:
        descriptor = os.open(path.name, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK, dir_fd=parent)
        with os.fdopen(descriptor, "rb") as source:
            if not stat.S_ISREG(os.fstat(source.fileno()).st_mode):
                raise InstanceError("declaration must be a regular file")
            data = source.read(1024 * 1024 + 1)
            if len(data) > 1024 * 1024:
                raise InstanceError("declaration file is too large")
            return data.decode("utf-8")
    finally:
        os.close(parent)


def _token_bytes(value) -> bytes:
    if isinstance(value, str):
        value = value.encode()
    if not isinstance(value, bytes):
        raise InstanceError("credential input must be text or bytes")
    value = value.removesuffix(b"\n")
    if not value or len(value) > 4096 or any(c in value for c in (b"\n", b"\r", b"\x00")) or value.strip() != value:
        raise InstanceError("credential input must be one nonempty bounded line")
    return value


def write_credential(root: str | Path, name: str, stream) -> None:
    root = safe_absolute(root)
    if name not in STORED_CREDENTIAL_NAMES:
        raise InstanceError("unknown credential name")
    validate_tree(root)
    first_path = os.environ.get("PATH", "").split(os.pathsep)[0]
    binary = Path(first_path) / "agentdesk"
    if not first_path or not binary.is_absolute() or not binary.is_file() or not os.access(binary, os.X_OK):
        raise BlockedBinary("lane binary is unavailable")
    value = _token_bytes(stream.read(4098))
    parent = _open_dir(root / "credential")
    try:
        for existing in os.listdir(parent):
            descriptor = os.open(existing, os.O_RDONLY | os.O_NOFOLLOW, dir_fd=parent)
            with os.fdopen(descriptor, "rb") as source:
                if source.read(4097) == value:
                    raise InstanceError("credentials must be distinct")
    finally:
        os.close(parent)
    try:
        result = subprocess.run(
            [str(binary), "dev-instance", "credential-write", "--root", str(root), "--name", name],
            input=value, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
            env={"PATH": "/usr/bin:/bin", "LC_ALL": "C"}, timeout=10, check=False,
        )
    except OSError:
        raise BlockedBinary("lane binary cannot be executed") from None
    except subprocess.TimeoutExpired:
        raise InstanceError("shared credential writer timed out") from None
    if result.returncode != 0:
        raise InstanceError("shared credential writer failed")
