from datetime import datetime, timezone
import re
from zoneinfo import ZoneInfo


SEOUL = ZoneInfo("Asia/Seoul")
ACCOUNT_ID = re.compile(r"[A-Za-z0-9][A-Za-z0-9_.-]{0,31}\Z")


def _id(value):
    return isinstance(value, str) and ACCOUNT_ID.fullmatch(value) and not value.startswith("sk-")


def _number(value):
    return type(value) in (int, float) and 0 <= value <= 100


def _count(value):
    return type(value) is int and value >= 0


def _instant(value):
    try:
        if isinstance(value, datetime):
            parsed = value
        elif isinstance(value, str):
            parsed = datetime.fromisoformat(value.replace("Z", "+00:00"))
        elif type(value) in (int, float):
            parsed = datetime.fromtimestamp(value, timezone.utc)
        else:
            return None
        if parsed.utcoffset() is not None:
            return parsed.astimezone(timezone.utc)
    except (ValueError, OverflowError, OSError):
        pass
    return None


def _offweek(now):
    local = now.astimezone(SEOUL)
    return local.weekday() >= 5 or (local.weekday() == 0 and local.hour < 7) or (
        local.weekday() == 4 and local.hour >= 18
    )


def _map(value):
    return value is None or isinstance(value, dict)


def _load_state(account, running, coordinator, blocked, now):
    count, other = running.get(account, 0), coordinator.get(account, 0)
    if not _count(count) or not _count(other):
        return None
    if account in blocked:
        unblock = _instant(blocked[account])
        if unblock is None or unblock > now:
            return None
    return count + other


def _rank(record, order, now, offweek, provider):
    if record.get("enabled") is not True or record.get("relogin") is not False:
        return None
    work = record.get("work")
    if type(work) is not bool or (work and not offweek):
        return None
    kind = record.get("kind")
    if provider != "claude":
        return (0, order) if kind == "unmanaged" and not work else None
    if kind == "api_key":
        return (0, order) if not work else None
    if kind != "subscription":
        return None
    weekly, session = record.get("weekly_pct"), record.get("session_pct")
    if not _number(weekly) or not _number(session):
        return None
    if work:
        weekly_cap, session_cap = record.get("work_weekly_cap"), record.get("work_session_cap")
        if not _number(weekly_cap) or not _number(session_cap):
            return None
        weekly_cap, session_cap = min(weekly_cap, 98), min(session_cap, 90)
    else:
        weekly_cap, session_cap = 98, 90
    if weekly >= weekly_cap or session >= session_cap:
        return None
    reset = _instant(record.get("weekly_reset_at"))
    if reset is None or reset <= now or "session_reset_at" not in record:
        return None
    if record["session_reset_at"] is None:
        if session != 0:
            return None
    else:
        session_reset = _instant(record["session_reset_at"])
        if session_reset is None or session_reset <= now:
            return None
    if offweek:
        return (1 if work else 2, order)
    return (2, reset, weekly, order)


def pick(provider, snapshot, accounts, excluded, now=None):
    now = _instant(now if now is not None else datetime.now(timezone.utc))
    if now is None or not isinstance(provider, str) or not provider:
        return None
    if not isinstance(snapshot, dict) or not isinstance(accounts, dict):
        return None
    records, live_cap = snapshot.get("accounts"), snapshot.get("live_cap", 3)
    if not _count(live_cap) or live_cap == 0 or not isinstance(records, list):
        return None
    if not isinstance(excluded, (list, tuple, set, frozenset)) or not all(_id(value) for value in excluded):
        return None
    excluded = set(excluded)
    running, blocked = accounts.get("running"), accounts.get("blocked")
    coordinator = snapshot.get("coordinator_running", {})
    if not {"running", "blocked"}.issubset(accounts) or not all(_map(value) for value in (running, blocked, coordinator)):
        return None
    running, blocked, coordinator = running or {}, blocked or {}, coordinator or {}
    index = {}
    for record in records:
        if not isinstance(record, dict) or not _id(record.get("id")) or record["id"] in index:
            return None
        index[record["id"]] = record
    order = snapshot.get("order", list(index))
    if not isinstance(order, list) or not all(_id(value) for value in order) or len(set(order)) != len(order):
        return None
    if set(order) != set(index) or (provider != "claude" and len(order) != 1):
        return None
    offweek = _offweek(now)
    candidates = []
    for position, account in enumerate(order):
        if account in excluded:
            continue
        count = _load_state(account, running, coordinator, blocked, now)
        if count is None:
            continue
        rank = _rank(index[account], position, now, offweek, provider)
        if rank is not None:
            candidates.append((count >= live_cap, count if count >= live_cap else 0, rank, account))
    return min(candidates)[-1] if candidates else None
