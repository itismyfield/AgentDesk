import json
import os
import re
import stat
import uuid
from datetime import datetime, timezone
from pathlib import Path

from lane_accounts import _instant, _number


LIMIT = 4 * 1024 * 1024
MAX_PATHS = 16
EXPLICIT = re.compile(
    r"^(?:you've hit your (?:5 hour(?: usage)?|7 day(?: usage)?|weekly|usage|account) limit"
    r"|(?:api error: )?(?:weekly|session|account(?: token)?) limit (?:has been )?(?:reached|exhausted|exceeded)"
    r"|api error: quota exceeded: account token limit reached)"
    r"(?:$|[ .·:]|…)"
)


def _uuid(value):
    return isinstance(value, str) and str(uuid.UUID(value)) == value


def _open(path):
    if path.resolve() != path:
        raise ValueError("untrusted transcript path")
    fd = os.open(path, os.O_RDONLY | os.O_NONBLOCK | os.O_NOFOLLOW)
    source = os.fdopen(fd, "rb")
    info = os.fstat(fd)
    if not stat.S_ISREG(info.st_mode) or info.st_uid != os.getuid():
        source.close()
        raise ValueError("untrusted transcript file")
    return source, info


def _paths(paths):
    entries = sorted(set(Path(p) for p in paths))
    if len(entries) > MAX_PATHS:
        raise ValueError("ambiguous transcript locations")
    return entries


def before(paths):
    try:
        cursor = {}
        for path in _paths(paths):
            source, info = _open(path)
            with source:
                if info.st_size:
                    source.seek(info.st_size - 1)
                    if source.read(1) != b"\n":
                        return None
                cursor[str(path)] = (info.st_dev, info.st_ino, info.st_size)
        return cursor
    except (OSError, ValueError, TypeError):
        return None


def _lines(path, prior):
    source, info = _open(path)
    with source:
        offset = 0
        if prior is not None:
            dev, inode, offset = prior
            if (dev, inode) != (info.st_dev, info.st_ino) or info.st_size < offset:
                raise ValueError("transcript replaced")
        if info.st_size - offset > LIMIT:
            raise ValueError("transcript slice too large")
        source.seek(offset)
        data = source.read(LIMIT + 1)
        if len(data) > LIMIT or (data and not data.endswith(b"\n")):
            raise ValueError("incomplete transcript slice")
        return data.splitlines()


def _latest(path, prior, native_session, start, observed):
    ancestry = {}
    latest = None
    for line in _lines(path, prior):
        row = json.loads(line)
        if not isinstance(row, dict):
            raise ValueError("invalid transcript row")
        kind = row.get("type")
        if row.get("isSidechain") is True or (kind not in ("user", "assistant") and
                (row.get("sessionId") != native_session or row.get("isSidechain") is not False or
                 "timestamp" not in row or "uuid" not in row)):
            continue
        if row.get("sessionId") != native_session:
            raise ValueError("unconfirmed transcript session")
        at = _instant(row.get("timestamp"))
        if at is None or row.get("isSidechain") is not False:
            raise ValueError("unconfirmed transcript row")
        if at < start:
            if prior is not None:
                raise ValueError("stale appended row")
            continue
        if at > observed or row.get("session_id", native_session) != native_session or not _uuid(row.get("uuid")):
            raise ValueError("unconfirmed current row")
        parent = row.get("parentUuid")
        prompt = ancestry.get(parent, False)
        if kind in ("user", "assistant"):
            message = row.get("message")
            if not isinstance(message, dict) or message.get("role") != kind:
                raise ValueError("unconfirmed message kind")
            if kind == "user":
                if row.get("isMeta") is not True:
                    content = message.get("content")
                    if isinstance(content, str) or (isinstance(content, list) and any(
                        isinstance(item, dict) and item.get("type") == "text" for item in content
                    )):
                        prompt = True
                    latest = (at, row["uuid"], None)
            else:
                latest = (at, row["uuid"], _dimension(row) if prompt else None)
        ancestry[row["uuid"]] = prompt
    return latest


def _dimension(row):
    message = row["message"]
    if (row.get("isApiErrorMessage") is not True or row.get("error") != "rate_limit"
            or row.get("apiErrorStatus", 429) != 429 or message.get("model") != "<synthetic>"):
        return None
    content = message.get("content")
    if not isinstance(content, list) or len(content) != 1:
        return None
    first = content[0]
    if not isinstance(first, dict) or first.get("type") != "text" or not isinstance(first.get("text"), str):
        return None
    diagnostic = first["text"].lower().replace("’", "'").replace("-", " ").replace("_", " ").strip()
    if "not your usage limit" in diagnostic or not EXPLICIT.match(diagnostic):
        return None
    if diagnostic.startswith(("you've hit your 5 hour", "session limit", "api error: session limit")):
        return "session"
    if diagnostic.startswith(("you've hit your 7 day", "you've hit your weekly", "weekly limit", "api error: weekly limit")):
        return "weekly"
    return "generic"


def _at_cap(row, dimension, observed):
    if row.get("kind") != "subscription" or row.get("enabled") is not True or row.get("relogin") is not False:
        return False
    work = row.get("work")
    if type(work) is not bool:
        return False
    def cap(field):
        value = row.get(field + "_pct")
        threshold = row.get("work_" + field + "_cap") if work else 100
        reset = _instant(row.get(field + "_reset_at"))
        return (_number(value) and _number(threshold) and threshold > 0
                and value >= threshold and reset is not None and reset > observed)
    if dimension == "generic":
        return cap("session") or cap("weekly")
    return dimension in ("session", "weekly") and cap(dimension)


def exhausted(paths, cursor, native_session, start_at, account_row, snapshot_at, *, now=None):
    try:
        now = _instant(now if now is not None else datetime.now(timezone.utc))
        start, observed = _instant(start_at), _instant(snapshot_at)
        if (cursor is None or not _uuid(native_session) or not start or not observed or not now
                or start > observed or not 0 <= (now - observed).total_seconds() <= 300):
            return False
        candidates = set()
        for path in _paths(paths):
            if path.name != native_session + ".jsonl":
                return False
            latest = _latest(path, cursor.get(str(path)), native_session, start, observed)
            if latest is not None:
                candidates.add(latest)
        if not candidates:
            return False
        last_at = max(row[0] for row in candidates)
        latest = [row for row in candidates if row[0] == last_at]
        return len(latest) == 1 and _at_cap(account_row, latest[0][2], observed)
    except (OSError, ValueError, TypeError, AttributeError):
        return False
