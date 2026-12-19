import json
from pathlib import Path
import re

from .config import provider_home
from .files import InstanceError, read_regular_text, safe_absolute


def _user_text(row, provider, session):
    if provider == 'codex':
        payload = row.get('payload')
        if row.get('type') == 'event_msg' and isinstance(payload, dict) and payload.get('type') == 'user_message':
            return payload.get('message')
    elif row.get('type') == 'user' and row.get('sessionId') == session:
        content = row.get('message', {}).get('content')
        if isinstance(content, list):
            return '\n'.join(part['text'] for part in content if part.get('type') == 'text')
        return content
    return None


def _matching_sessions(root, provider, marker):
    home = safe_absolute(provider_home(root, provider))
    pattern = 'projects/*/*.jsonl' if provider == 'claude' else 'sessions/**/rollout-*.jsonl'
    for path in home.glob(pattern):
        text = read_regular_text(path)
        if marker not in text:
            continue
        rows = [json.loads(line) for line in text.splitlines() if line.strip()]
        if provider == 'codex':
            session, = {row['payload']['id'] for row in rows if row.get('type') == 'session_meta'}
            if not path.stem.endswith('-' + session):
                raise InstanceError('rollout session identity mismatch')
        else:
            session = path.stem
        if not re.fullmatch(r'[A-Za-z0-9_-]+', session):
            raise InstanceError('invalid session identity')
        for row in rows:
            content = _user_text(row, provider, session)
            if isinstance(content, str) and marker in content:
                yield path, session


def provider_input(root, provider, marker):
    try:
        root = Path(root)
        (path, session), = _matching_sessions(root, provider, marker)
        pattern = f'projects/*/{session}.jsonl' if provider == 'claude' else f'sessions/**/rollout-*-{session}.jsonl'
        unique, = provider_home(root, provider).glob(pattern)
        if unique != path:
            return None
        return path, session
    except (InstanceError, OSError, ValueError, TypeError, KeyError, AttributeError, RecursionError):
        return None


def admission_witness(root, provider, parent, thread, message, author, original, marker):
    if provider not in ('claude', 'codex') or not marker or parent == thread:
        return None
    try:
        if (original['id'] != message or original['channel_id'] != thread
                or original['author']['id'] != author or marker not in original['content']):
            return None
        path, session = provider_input(root, provider, marker)
        return dict(provider=provider, logical_channel_id=int(parent), channel_id=int(thread),
                    thread_id=int(thread), user_msg_id=int(message), request_owner_user_id=int(author),
                    turn_id=f'discord:{thread}:{message}', session_id=session, output_path=str(path))
    except (InstanceError, OSError, ValueError, TypeError, KeyError, AttributeError, RecursionError):
        return None
