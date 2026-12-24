"""Remove a canonical instance only after its existing owners confirm shutdown."""

from contextlib import closing, nullcontext
import json
import os
from pathlib import Path
import signal
import stat
import time
import uuid

from . import host, keeper, lifecycle, resources
from .files import (
    AGY_CLI_LOG_LINK, InstanceError, _open_dir, agy_cli_log_link, codex_arg0_link, codex_arg0_path,
    credential_alias, instance_root, read_regular_text, recorded_relay_socket,
)
from .lease import LeaseBusy, acquire
from .manifest import validate


def _record(root, relative):
    try:
        value = json.loads(read_regular_text(root / relative))
    except FileNotFoundError:
        return None
    if type(value) is not dict:
        raise InstanceError("invalid cleanup record")
    return value


def _scan(descriptor, sockets=None, prefix=(), root=None):
    result = {}
    for name in os.listdir(descriptor):
        relative = prefix + (name,)
        metadata = os.stat(name, dir_fd=descriptor, follow_symlinks=False)
        if metadata.st_uid != os.geteuid():
            raise InstanceError("cleanup entry has a foreign owner")
        token = (metadata.st_dev, metadata.st_ino)
        if (credential_alias(root, relative, descriptor, metadata)
                or agy_cli_log_link(relative, descriptor, metadata)
                or codex_arg0_link(root, relative, descriptor, metadata)):
            result[relative] = (token, "alias")
        elif stat.S_ISDIR(metadata.st_mode):
            child = os.open(name, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW, dir_fd=descriptor)
            try:
                if token != _inode(os.fstat(child)):
                    raise InstanceError("cleanup directory changed")
                result[relative] = (token, "dir")
                result.update(_scan(child, sockets, relative, root))
            finally:
                os.close(child)
        elif stat.S_ISREG(metadata.st_mode) and metadata.st_nlink == 1:
            result[relative] = (token, "regular")
        elif stat.S_ISSOCK(metadata.st_mode) and (sockets or {}).get(relative) == token:
            result[relative] = (token, "owned_socket")
        elif stat.S_ISSOCK(metadata.st_mode) and recorded_relay_socket(root, relative, descriptor, metadata):
            result[relative] = (token, "socket")
        else:
            raise InstanceError("cleanup refuses links and unowned special entries")
    return result


def _inode(metadata):
    return metadata.st_dev, metadata.st_ino


def _erase(descriptor, entries, prefix=(), root=None):
    names = os.listdir(descriptor)
    if prefix == AGY_CLI_LOG_LINK[:-1]:
        names.sort(key=lambda name: name != AGY_CLI_LOG_LINK[-1])
    for name in names:
        relative = prefix + (name,)
        metadata = os.stat(name, dir_fd=descriptor, follow_symlinks=False)
        identity, kind = entries.get(relative, (None, None))
        if _inode(metadata) != identity:
            raise InstanceError("cleanup tree changed before deletion")
        if kind == "alias":
            # Scan approves the target; erasure only rechecks the witnessed link itself.
            if ((relative not in (('config', 'credential'), AGY_CLI_LOG_LINK) and not codex_arg0_path(relative))
                    or not stat.S_ISLNK(metadata.st_mode)
                    or metadata.st_uid != os.geteuid() or metadata.st_nlink != 1):
                raise InstanceError("approved cleanup alias changed")
            os.unlink(name, dir_fd=descriptor)
        elif kind == "dir" and stat.S_ISDIR(metadata.st_mode):
            child = os.open(name, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW, dir_fd=descriptor)
            try:
                if _inode(os.fstat(child)) != identity:
                    raise InstanceError("cleanup directory changed before deletion")
                _erase(child, entries, relative, root)
            finally:
                os.close(child)
            os.rmdir(name, dir_fd=descriptor)
        elif kind == "regular" and stat.S_ISREG(metadata.st_mode) and metadata.st_nlink == 1:
            os.unlink(name, dir_fd=descriptor)
        elif (kind == "socket" and stat.S_ISSOCK(metadata.st_mode)
                and metadata.st_uid == os.geteuid()
                and stat.S_IMODE(metadata.st_mode) == 0o600 and metadata.st_nlink == 1):
            os.unlink(name, dir_fd=descriptor)
        elif (kind == "owned_socket" and stat.S_ISSOCK(metadata.st_mode)
                and metadata.st_uid == os.geteuid()
                and metadata.st_nlink <= (2 if name.startswith('.s.PGSQL.') else 1)):
            os.unlink(name, dir_fd=descriptor)
        else:
            raise InstanceError("cleanup entry changed before deletion")


def _wait_gone(pid, deadline):
    if type(pid) is not int or pid <= 1 or pid == os.getpid():
        raise lifecycle.CleanupPending(None)
    while lifecycle._pid_alive(pid):
        if time.monotonic() >= deadline:
            raise lifecycle.CleanupPending(None)
        time.sleep(.02)


def _crashed_keeper_owner(owner):
    try:
        return (owner.get('state') in {'RUNNING', 'HOLD'}
                and str(uuid.UUID(owner['nonce'])) == owner['nonce']
                and type(owner.get('keeper_pid')) is int and owner['keeper_pid'] > 1
                and type(owner.get('resources')) is list
                and sorted(child['kind'] for child in owner['resources']) in (['herdr', 'postgres'], ['herdr', 'postgres', 'tmux'])
                and all(type(child['pid']) is int and child['pid'] > 1 for child in owner['resources'])
                and not lifecycle._pid_alive(owner['keeper_pid']))
    except (KeyError, TypeError, ValueError):
        return False


def _retired_owner(owner):
    return _crashed_keeper_owner(owner) and not any(lifecycle._pid_alive(child['pid']) for child in owner['resources'])


def _terminate_resources(root, owner, deadline):
    for child in reversed(owner['resources']):
        grace = min(5, max(.01, deadline-time.monotonic()))
        if child['kind'] == 'postgres':
            lifecycle.terminate_owned_pid(root, child['pid'], grace, (signal.SIGINT, signal.SIGQUIT, signal.SIGKILL))
        elif child['kind'] in ('tmux', 'herdr') and lifecycle._pid_alive(child['pid']):
            panes = resources._descendants(child['pid'])
            lifecycle.terminate_owned_pid(root, child['pid'], grace)
            for pane in panes:
                _wait_gone(pane, deadline)
        else:
            lifecycle.terminate_owned_pid(root, child['pid'], grace)


def _contact(root, owner, action, timeout):
    if owner is None or not (root / keeper.SOCKET_FILE).exists():
        return owner
    try:
        return keeper.request(root, owner.get('nonce'), action, timeout=timeout)
    except ConnectionRefusedError:
        if _crashed_keeper_owner(owner):
            return owner
        raise lifecycle.CleanupPending(None) from None
    except EOFError:
        raise lifecycle.CleanupPending(None) from None


def _quiesce(manifest, owner, run, deadline, *, if_idle=False):
    root = Path(manifest['root'])
    if owner is None and (root / host.OWNER_FILE).exists():
        raise lifecycle.CleanupPending(None)
    if run is not None:
        if (run.get('instance_id') != root.name or type(run.get('supervisor_pid')) is not int
                or run['supervisor_pid'] <= 1):
            raise InstanceError("cleanup run identity mismatch")
        if if_idle:
            _wait_gone(run['supervisor_pid'], time.monotonic())
            _wait_gone(run.get('pid'), time.monotonic())
        elif not lifecycle._pid_alive(run['supervisor_pid']):
            lifecycle.cleanup_orphan(manifest, run, min(5, max(.01, deadline-time.monotonic())))
    if owner is not None:
        if owner.get('root') != str(root) or not isinstance(owner.get('nonce'), str) or not owner['nonce']:
            raise InstanceError("cleanup owner identity mismatch")
        if not if_idle:
            owner = _contact(root, owner, 'down', max(.01, deadline-time.monotonic()))
        if owner.get('root') != str(root):
            raise lifecycle.CleanupPending(None)
        if owner.get('purpose') == 'measure':
            if (owner.get('state') != 'STOPPED' or owner.get('known_resources_closed') is not True
                    or owner.get('gateway_exit_confirmed') is not False or run is not None
                    or owner.get('probe') not in ('not_started', 'reaped')):
                raise lifecycle.CleanupPending(None)
        elif (owner.get('known_resources_closed') is not True
                or owner.get('gateway_exit_confirmed') is not True):
            if not if_idle and _crashed_keeper_owner(owner):
                _terminate_resources(root, owner, deadline)
            if not _retired_owner(owner):
                raise lifecycle.CleanupPending(None)
            owner = {**owner, 'reaped':True, 'resources':[
                {**child, 'state':'STOPPED', 'exit_confirmed':True} for child in owner['resources']]}

        _wait_gone(owner.get('keeper_pid'), deadline)
        if type(owner.get('resources')) is not list:
            raise lifecycle.CleanupPending(None)
        for child in owner['resources']:
            if type(child) is not dict or (not owner.get('reaped') and type(child.get('exitcode')) is not int):
                raise lifecycle.CleanupPending(None)
            _wait_gone(child.get('pid'), deadline)
    if run is not None:
        _wait_gone(run.get('pid'), deadline)
    return owner


def remove(base, instance_id, ambient, *, held=None, until=None, if_idle=False):
    canonical = Path.home() / '.adk/dev/instances'
    if Path(base) != canonical:
        raise InstanceError("cleanup base must be the canonical instance pool")
    root = instance_root(base, instance_id)
    with acquire(root, instance_id) if if_idle else nullcontext(held) as lease:
        return _remove(root, ambient, lease, until, if_idle)


def _remove(root, ambient, held, until, if_idle):
    base, instance_id = root.parent, root.name
    owner = _record(root, keeper.OWNER_FILE)
    run = _record(root, 'runtime/instance-run.json')
    if held is not None:
        held.verify()
        if root != held.root:
            raise lifecycle.CleanupPending(None)
        if if_idle:
            if (os.path.lexists(root.parent / keeper.MARKER_NAME) or os.path.lexists(root / keeper.SOCKET_FILE)
                    or (owner is not None and owner.get('state') != 'STOPPED')
                    or (run is not None and run.get('live_ready') is not False)):
                raise lifecycle.CleanupPending(None)
        elif not owner or owner.get('nonce') != held.nonce or owner.get('purpose') != 'measure' or run is not None:
            raise lifecycle.CleanupPending(None)
    if not if_idle:
        owner = _contact(root, owner, 'witness', lifecycle.MAX_STOP_GRACE_SECONDS)
    try:
        sockets = {path: tuple(token) for path, token in (owner or {}).get('sockets', {}).items()
                   if Path(path).exists()}
        manifest = validate(base, instance_id, ambient, check_ports=False, live_sockets=sockets, check_head=False,
                            allow_missing_directories=True, teardown=True)
        relative_sockets = {Path(path).relative_to(root).parts: token for path, token in sockets.items()}
    except (KeyError, TypeError, AttributeError):
        raise InstanceError("invalid cleanup ownership witness") from None
    descriptor = _open_dir(root)
    parent = _open_dir(root.parent)
    lease = None
    try:
        root_identity = _inode(os.fstat(descriptor))
        _scan(descriptor, relative_sockets, root=root)
        deadline = until or time.monotonic() + lifecycle.MAX_STOP_GRACE_SECONDS
        owner = _quiesce(manifest, owner, run, time.monotonic() if if_idle else deadline, if_idle=if_idle)
        while lease is None and held is None:
            try:
                lease = acquire(root, instance_id)
            except LeaseBusy:
                if time.monotonic() >= deadline:
                    raise lifecycle.CleanupPending(None) from None
                time.sleep(.02)
        retired = owner and owner.get('purpose', 'gateway') == 'gateway' and _retired_owner(owner)
        remaining = {path: token for path, token in sockets.items() if retired and Path(path).exists()}
        validate(base, instance_id, ambient, check_ports=False, check_head=False, allow_missing_directories=True,
                 teardown=True, live_sockets=remaining)
        entries = _scan(descriptor, relative_sockets if retired else None, root=root)
        if (root_identity != _inode(os.stat(root.name, dir_fd=parent, follow_symlinks=False))
                or root_identity != _inode(os.stat(root, follow_symlinks=False))):
            raise InstanceError("cleanup root changed")
        if held is not None:
            held.verify()
        if os.path.lexists(root.parent / keeper.MARKER_NAME):
            if not retired:
                raise lifecycle.CleanupPending(None)
            try:
                with closing(keeper.ResourceLock(root, owner['nonce'], retired=True)) as lock:
                    lock.finish()
            except (OSError, InstanceError):
                raise lifecycle.CleanupPending(None) from None
        _erase(descriptor, entries, root=root)
        os.rmdir(root.name, dir_fd=parent)
        os.fsync(parent)
        return {'status':'REMOVED', 'instance_id':instance_id, 'root':str(root),
                'known_resources_closed':True, 'credential_files':0,
                'resources':(owner or {}).get('resources', []), 'reaped_owner':(owner or {}).get('reaped', False)}
    finally:
        if lease is not None:
            lease.close()
        os.close(descriptor)
        os.close(parent)
