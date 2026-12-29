"""Bind an instance Driver to declared authors before importing relay assertions."""
from dataclasses import dataclass
import os
import time
import uuid

from . import identity, keeper
from .files import InstanceError, instance_root
from .manifest import ACP_AGENT_BIN, ACP_AGENT_NAMES, read_json, validate
from .profile import PROVIDERS, snowflake

# Existing relay author defaults are release identities, never instance fallbacks.
OPERATING_BOT_IDS = frozenset({'1479017284805722200', '1474932782395293736', '1479425196824989758',
                               '1481522187197218816'})


class IdentityRefused(InstanceError):
    pass


class MissingAdapter(InstanceError):
    pass


@dataclass(frozen=True)
class Admission:
    manifest: dict
    run: dict
    observed: list


def admit(base, instance_id, deadline, request=None, *, acp_agents=False):
    request = request or identity.request_json
    stage = "runtime receipt"
    try:
        root = instance_root(base, instance_id)
        run = read_json(root / 'runtime/instance-run.json')
        nonce = run['nonce']
        if str(uuid.UUID(nonce)) != nonce:
            raise IdentityRefused('instance runtime receipt mismatch')
        stage = "resource owner"
        remaining = deadline - time.monotonic()
        if remaining <= 0:
            raise IdentityRefused('resource witness deadline expired')
        owner = keeper.request(root, nonce, 'witness', timeout=min(30, remaining))
        if (owner.get('root') != str(root) or owner.get('nonce') != nonce
                or owner.get('state') != 'RUNNING' or owner.get('purpose') != 'gateway'):
            raise IdentityRefused('resource witness mismatch')
        sockets = {path: tuple(value) for path, value in owner['sockets'].items()}
        stage = "manifest and author IDs"
        manifest = validate(base, instance_id, {}, check_ports=False, live_sockets=sockets)
        bots = manifest['profile']['bots']
        authors = [snowflake(bots[role]) for role in (*PROVIDERS, 'driver')]
        if len(set(authors)) != len(authors) or OPERATING_BOT_IDS.intersection(authors):
            raise IdentityRefused('instance author IDs are invalid')
        stage = "runtime receipt"
        if (run['instance_id'] != instance_id or run['head'] != manifest['head']
                or run['port'] != manifest['api']['port'] or run['live_ready'] is not True
                or run['verified'] is not True or type(run['pid']) is not int or run['pid'] <= 1):
            raise IdentityRefused('instance runtime receipt mismatch')
        expected = {item['name']: snowflake(item['application_id']) for item in run['identities']}
        frame = {'kind':'admission','schema':1,'identities':expected}
        identity.parse_admission(frame)
        if (OPERATING_BOT_IDS.intersection(expected.values())
                or expected['notify_bot_token'] != bots['driver']):
            raise IdentityRefused('instance Driver role mismatch')
        if acp_agents:
            for name in ACP_AGENT_NAMES:
                entry = root / ACP_AGENT_BIN / name
                if not entry.is_file() or not os.access(entry, os.X_OK):
                    raise MissingAdapter(name)
        stage = "identity probe"
        observed = identity.probe(root, frame, deadline,
            request=lambda token,end: request('https://discord.com/api/v10/users/@me',end,token).get('id'),
            declared_roles=bots)
        if observed != run['identities']:
            raise IdentityRefused('identity probe receipt mismatch')
        stage = "health"
        current = request(manifest['api']['self_url']+'/api/health', deadline)['test_instance']
        if (current.get('instance_id') != instance_id or current.get('nonce') != run['nonce']
                or type(current.get('pid')) is not int or current['pid'] != run['pid']
                or time.monotonic() >= deadline):
            raise IdentityRefused('current instance health mismatch')
        return Admission(manifest, run, observed)
    except (IdentityRefused, MissingAdapter):
        raise
    except (EOFError, OSError, ValueError, TypeError, KeyError, AttributeError, StopIteration) as error:
        raise IdentityRefused(f'{stage}: {type(error).__name__}') from None
