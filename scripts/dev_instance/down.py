"""Remove a canonical instance only after its existing owners confirm shutdown."""

from contextlib import closing
import json
import os
from pathlib import Path
import signal
import stat
import time
import uuid

from . import discord_rest, host, keeper, lifecycle, resources
from .files import (
    InstanceError, _open_dir, codex_arg0_link, codex_arg0_path,
    credential_alias, instance_root, read_regular_text,
)
from .lease import LeaseBusy, acquire, seat_file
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
    unmatched = {}
    for name in os.listdir(descriptor):
        relative = prefix + (name,)
        metadata = os.stat(name, dir_fd=descriptor, follow_symlinks=False)
        if metadata.st_uid != os.geteuid():
            raise InstanceError("cleanup entry has a foreign owner")
        token = (metadata.st_dev, metadata.st_ino)
        if (credential_alias(root, relative, descriptor, metadata)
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
        elif (stat.S_ISREG(metadata.st_mode) and metadata.st_nlink == 2
              and prefix and prefix[0] not in {"config", "credential", "runtime"}):
            peer = unmatched.pop(token, None)
            if peer is None:
                unmatched[token] = relative
            else:
                result[relative] = (token, "regular", peer)
                result[peer] = (token, "regular", relative)
        elif stat.S_ISSOCK(metadata.st_mode) and (sockets or {}).get(relative) == token:
            result[relative] = (token, "owned_socket")
        else:
            raise InstanceError("cleanup refuses links and unowned special entries")
    if unmatched:
        raise InstanceError("cleanup refuses hardlinks outside the directory")
    return result


def _inode(metadata):
    return metadata.st_dev, metadata.st_ino


def _erase(descriptor, entries, prefix=(), root=None):
    names = os.listdir(descriptor)
    for name in names:
        relative = prefix + (name,)
        metadata = os.stat(name, dir_fd=descriptor, follow_symlinks=False)
        identity, kind, *peers = entries.get(relative, (None, None))
        if _inode(metadata) != identity or metadata.st_uid != os.geteuid():
            raise InstanceError("cleanup tree changed before deletion")
        if kind == "alias":
            # Scan approves the target; erasure only rechecks the witnessed link itself.
            if ((relative != ('config', 'credential') and not codex_arg0_path(relative))
                    or not stat.S_ISLNK(metadata.st_mode) or metadata.st_nlink != 1):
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
        elif kind == "regular" and stat.S_ISREG(metadata.st_mode) and metadata.st_nlink == 1 + len(peers):
            for peer in peers:
                if _inode(os.stat(peer[-1], dir_fd=descriptor, follow_symlinks=False)) != identity:
                    raise InstanceError("cleanup hardlink changed before deletion")
                entries[peer] = (identity, "regular")
            os.unlink(name, dir_fd=descriptor)
        elif (kind == "owned_socket" and stat.S_ISSOCK(metadata.st_mode)
                and metadata.st_nlink <= (2 if name.startswith('.s.PGSQL.') else 1)):
            os.unlink(name, dir_fd=descriptor)
        else:
            raise InstanceError("cleanup entry changed before deletion")


def _crashed_keeper_owner(owner):
    try:
        return (owner.get('state') in {'RUNNING', 'HOLD'}
                and str(uuid.UUID(owner['nonce'])) == owner['nonce']
                and type(owner.get('keeper_pid')) is int and owner['keeper_pid'] > 1
                and type(owner.get('resources')) is list
                and sorted(child['kind'] for child in owner['resources']) in (['hc', 'postgres'], ['hc', 'postgres', 'tmux'])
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
        elif child['kind'] in ('tmux', 'hc') and lifecycle._pid_alive(child['pid']):
            panes = resources._descendants(child['pid'])
            if child['kind'] == 'hc':
                daemon = dict(pid=child['pid'], start_identity=owner.get('hc', {}).get('start_identity'))
                if not Path(lifecycle._process_root(child['pid'])).is_relative_to(root):
                    raise lifecycle.CleanupPending(None)
                host.stop_hc(root, daemon, deadline)
            else:
                lifecycle.terminate_owned_pid(root, child['pid'], grace)
            for pane in panes:
                lifecycle.wait_gone(pane, deadline)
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


def _quiesce(manifest, owner, run, deadline):
    root = Path(manifest['root'])
    if owner is None and (root / host.OWNER_FILE).exists():
        raise lifecycle.CleanupPending(None)
    if run is not None:
        if (run.get('instance_id') != root.name or type(run.get('supervisor_pid')) is not int
                or run['supervisor_pid'] <= 1):
            raise InstanceError("cleanup run identity mismatch")
        if not lifecycle._pid_alive(run['supervisor_pid']):
            lifecycle.cleanup_orphan(manifest, run, min(5, max(.01, deadline-time.monotonic())))
    if owner is not None:
        if owner.get('root') != str(root) or not isinstance(owner.get('nonce'), str) or not owner['nonce']:
            raise InstanceError("cleanup owner identity mismatch")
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
            if _crashed_keeper_owner(owner):
                _terminate_resources(root, owner, deadline)
            if not _retired_owner(owner):
                raise lifecycle.CleanupPending(None)
            owner = {**owner, 'reaped':True, 'resources':[
                {**child, 'state':'STOPPED', 'exit_confirmed':True} for child in owner['resources']]}

        lifecycle.wait_gone(owner.get('keeper_pid'), deadline)
        if type(owner.get('resources')) is not list:
            raise lifecycle.CleanupPending(None)
        for child in owner['resources']:
            if type(child) is not dict or (not owner.get('reaped') and type(child.get('exitcode')) is not int):
                raise lifecycle.CleanupPending(None)
            lifecycle.wait_gone(child.get('pid'), deadline)
    if run is not None:
        lifecycle.wait_gone(run.get('pid'), deadline)
    return owner


def remove(base, instance_id, ambient, *, held=None, until=None):
    canonical = Path.home() / '.adk/dev/instances'
    if Path(base) != canonical:
        raise InstanceError("cleanup base must be the canonical instance pool")
    root = instance_root(base, instance_id)
    owner = _record(root, keeper.OWNER_FILE)
    run = _record(root, 'runtime/instance-run.json')
    if held is not None:
        held.verify()
        if (root != held.root or not owner or owner.get('nonce') != held.nonce
                or owner.get('purpose') != 'measure' or run is not None):
            raise lifecycle.CleanupPending(None)
    owner = _contact(root, owner, 'witness', lifecycle.MAX_STOP_GRACE_SECONDS)
    try:
        sockets = {path: tuple(token) for path, token in (owner or {}).get('sockets', {}).items()
                   if Path(path).exists()}
        if owner and _crashed_keeper_owner(owner):
            hc = next(child['pid'] for child in owner['resources'] if child['kind'] == 'hc')
            if lifecycle._pid_alive(hc):
                start = owner.get('hc', {}).get('start_identity')
                if host.process_start(hc) != start:
                    raise lifecycle.CleanupPending(None)
                resources.witness_holders(root, dict(pid=hc, start_identity=start), sockets)
        manifest = validate(base, instance_id, ambient, check_ports=False, live_sockets=sockets, check_head=False,
                            allow_missing_directories=True, teardown=True)
        relative_sockets = {Path(path).relative_to(root).parts: token for path, token in sockets.items()}
    except (KeyError, TypeError, AttributeError):
        raise InstanceError("invalid cleanup ownership witness") from None
    channels = manifest["profile"]["channels"]
    descriptor = _open_dir(root)
    parent = _open_dir(root.parent)
    lease = records = None
    try:
        root_identity = _inode(os.fstat(descriptor))
        deadline = until or time.monotonic() + lifecycle.MAX_STOP_GRACE_SECONDS
        try:
            owner = _quiesce(manifest, owner, run, deadline)
            while lease is None and held is None:
                try:
                    lease = acquire(root, instance_id, channels)
                except LeaseBusy:
                    if time.monotonic() >= deadline:
                        raise lifecycle.CleanupPending(None) from None
                    time.sleep(.02)
        finally:
            try:
                records = discord_rest.lock_thread_records(manifest, deadline)
            except FileNotFoundError:
                pass
            except InstanceError:
                raise lifecycle.CleanupPending(None) from None
            threads = discord_rest.archive_created_threads(manifest, (run or {}).get('identities', []))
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
        if os.path.lexists(root.parent / seat_file(keeper.MARKER_NAME, channels)):
            if not retired:
                raise lifecycle.CleanupPending(None)
            try:
                with closing(keeper.ResourceLock(root, owner['nonce'], channels, retired=True)) as lock:
                    lock.finish()
            except (OSError, InstanceError):
                raise lifecycle.CleanupPending(None) from None
        _erase(descriptor, entries, root=root)
        os.rmdir(root.name, dir_fd=parent)
        os.fsync(parent)
        return {'status':'REMOVED', 'instance_id':instance_id, 'root':str(root),
                'known_resources_closed':True, 'credential_files':0, 'threads':threads,
                'resources':(owner or {}).get('resources', []), 'reaped_owner':(owner or {}).get('reaped', False)}
    finally:
        if lease is not None:
            lease.close()
        if records is not None:
            os.close(records)
        os.close(descriptor)
        os.close(parent)
