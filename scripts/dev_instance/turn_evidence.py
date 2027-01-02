import json
from pathlib import Path
import re

from .config import provider_home
from .files import InstanceError, claude_home, read_regular_text, safe_absolute


def _transcript_home(root, provider):
    return claude_home(root) if provider == 'claude' else provider_home(root, provider)


def transcript_request(path, provider, marker):
    session_id, session, active = None, None, False
    try:
        data = read_regular_text(path)
        if marker not in data:
            return None, False
        for line in filter(str.strip, data.splitlines()):
            match provider, json.loads(line):
                case 'claude', {'sessionId': sid, 'type': 'user', 'message': {'content': content}} if sid == path.stem:
                    if isinstance(content, list):
                        content = '\n'.join(p['text'] for p in content if isinstance(p, dict) and p.get('type') == 'text')
                    if isinstance(content, str) and marker in content:
                        session, active = sid, True
                case 'claude', {'sessionId': sid, 'message': {'stop_reason': 'end_turn' | 'stop_sequence'}} if sid == path.stem:
                    active = False
                case 'codex', {'type': 'session_meta', 'payload': {'id': str(sid)}}:
                    if not path.stem.endswith(f'-{sid}') or session_id is not None:
                        return None, False
                    session_id = sid
                case 'codex', {'type': 'event_msg', 'payload': {'type': 'user_message', 'message': str(text)}} if marker in text:
                    session, active = session_id, True
                case 'codex', {'type': 'response_item', 'payload': {'type': 'message', 'role': 'user', 'content': list(parts)}}:
                    if any(p.get('type') == 'input_text' and marker in p.get('text', '') for p in parts if isinstance(p, dict)):
                        session, active = session_id, True
                case 'codex', {'payload': {'type': 'task_complete' | 'turn_aborted' | 'task_started'}}:
                    active = False
                case _, row if not isinstance(row, dict):
                    return None, False
        return session, active
    except (OSError, ValueError, TypeError, KeyError, RecursionError):
        return None, False


def _matching_sessions(root, provider, marker):
    home = safe_absolute(_transcript_home(root, provider))
    pattern = {'claude': 'projects/*/*.jsonl', 'codex': 'sessions/**/rollout-*.jsonl'}[provider]
    for path in home.glob(pattern):
        session, _ = transcript_request(path, provider, marker)
        if session and re.fullmatch(r'[A-Za-z0-9_-]+', session):
            yield path, session


def provider_input(root, provider, marker):
    try:
        root = Path(root)
        (path, session), = _matching_sessions(root, provider, marker)
        pattern = f'projects/*/{session}.jsonl' if provider == 'claude' else f'sessions/**/rollout-*-{session}.jsonl'
        unique, = _transcript_home(root, provider).glob(pattern)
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
