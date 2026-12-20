import json
import os
from pathlib import Path
import stat

from . import assertions


def _events(row, provider, session):
    kind = row["type"]
    if provider == "claude":
        if kind in ("user", "assistant"):
            if row.get("sessionId") != session:
                raise ValueError("provider session changed")
            content = row["message"]["content"]
            if isinstance(content, str):
                yield kind, content
            elif kind == "user":
                if any(block["type"] == "tool_result" for block in content):
                    yield "returned", None
                else:
                    yield "user", "\n".join(block["text"] for block in content if block["type"] == "text")
            else:
                for block in content:
                    if block["type"] == "tool_use":
                        yield "tool", block["id"]
                    elif block["type"] == "text":
                        yield "assistant", block["text"]
        elif kind == "result" or (kind == "system" and row.get("subtype") == "turn_duration"):
            yield "end", None
    elif provider == "codex":
        payload = row["payload"]
        sub = payload.get("type")
        if kind == "session_meta":
            if payload["id"] != session:
                raise ValueError("rollout changed")
            yield "session", session
        elif kind == "event_msg":
            if sub == "user_message":
                yield "user", payload["message"]
            elif sub in ("turn_aborted", "task_started"):
                yield "closed", None
            elif sub == "task_complete":
                yield "end", None
        elif kind == "response_item":
            if sub == "message" and payload.get("role") == "assistant":
                yield "assistant", "\n".join(b["text"] for b in payload["content"] if b["type"] == "output_text")
            elif sub in ("function_call", "custom_tool_call"):
                yield "tool", payload["call_id"]
            elif sub in ("function_call_output", "custom_tool_call_output"):
                yield "returned", None


def observe(source, provider, identity, marker, early, late):
    if not source or not marker or not early or not late or provider not in ("claude", "codex"):
        return None
    path, session = source
    path = Path(path)
    if not session or not path.is_absolute() or path.suffix != ".jsonl":
        return None
    active, matched, ok, ended, call = provider == "claude", None, False, False, None
    try:
        fd = os.open(path, os.O_RDONLY | os.O_NONBLOCK | os.O_NOFOLLOW)
        with os.fdopen(fd, "rb") as stream:
            info = os.fstat(fd)
            if not stat.S_ISREG(info.st_mode):
                return None
            for index, line in enumerate(stream):
                if not line.strip():
                    continue
                for event, data in _events(json.loads(line), provider, session):
                    if event == "session":
                        active = True
                    elif event == "user":
                        if matched is not None:
                            raise assertions.AssertionError("provider received another input before cancellation")
                        if active and marker in data and early in data:
                            matched = index
                    elif matched is not None:
                        if event == "closed":
                            raise assertions.AssertionError("held rollout aborted or replaced")
                        if event == "end":
                            ended = True
                        elif event == "assistant":
                            if late in data or (call and data.strip()):
                                raise assertions.AssertionError("late marker or post-tool text before cancellation")
                            ok = ok or early in data
                        elif event == "tool":
                            if not ok or not data or call:
                                raise assertions.AssertionError("tool hold is out of order or ambiguous")
                            call = data
                        elif event == "returned":
                            raise assertions.AssertionError("provider tool already returned before cancellation")
            if not os.path.samestat(info, path.stat()) or info.st_size != path.stat().st_size:
                return None
    except (ValueError, KeyError, AttributeError, TypeError, OSError, RecursionError):
        return None
    if not ok or (not call and not ended):
        return None
    if ended and call:
        raise assertions.AssertionError("turn ended after tool use before cancellation")
    return dict(path=str(path), session_id=session, device=info.st_dev, inode=info.st_ino, input_line=matched,
                tool_id=call, turn_identity=dict(identity), input_marker=marker, ok_marker=early, late_marker=late,
                ok_marker_seen=True, late_marker_seen=False, provider_hold_observed=bool(call),
                classification="provider_hold_observed" if call else "fast_terminal_completion_before_hold")
