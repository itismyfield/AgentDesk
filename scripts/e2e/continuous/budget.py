"""Per-provider daily budget reserved under the channel lock before any provider turn.

An unset limit or an unmeasured reservation refuses the run: unset is not unlimited.
A provider whose limit names `rolling_requests` counts requests and wall time over the last 24 hours
instead; its ledger survives processes, midnights and heads, and only scheduled runs spend the limit.
"""

import calendar
from contextlib import contextmanager
import fcntl
import math
import time

from .channel_lock import private_dir
from .store import read_json, write_json

FIELDS = ("turns", "tokens", "time_s")
ROLLING_FIELDS = ("requests", "time_s")
WINDOW_S = 86400


def day(now):
    return time.strftime("%Y-%m-%d", time.gmtime(now))


def _path(state_dir, when):
    return state_dir / "budget" / f"{when}.json"


def rolling(cap):
    return isinstance(cap, dict) and "rolling_requests" in cap


def _rolling_path(state_dir):
    return state_dir / "budget" / "rolling.json"


def charged(state_dir, when, run_id):
    """The reservation held for run_id in either ledger, or None."""
    return read_json(_path(state_dir, when), {}).get(run_id) or read_json(_rolling_path(state_dir), {}).get(run_id)


def reserved(state_dir, when, run_id):
    return charged(state_dir, when, run_id) is not None


def configured(limits, amounts):
    for provider, need in sorted(amounts.items()):
        cap = limits.get(provider, {})
        fields, scope = (ROLLING_FIELDS, "rolling") if rolling(cap) else (FIELDS, "daily")
        for field in fields:
            wanted = need.get(field) if isinstance(need, dict) else None
            limit = cap.get(f"{scope}_{field}") if isinstance(cap, dict) else None
            if type(wanted) not in (int, float) or not math.isfinite(wanted) or wanted <= 0:
                return f"{provider} {field} reservation is unmeasured"
            if type(limit) not in (int, float) or not math.isfinite(limit) or limit < 0:
                return f"{provider} {scope} {field} limit is unset"
    return None


def window(state_dir, now):
    """Rolling-ledger rows of the last 24 hours, oldest first."""
    rows = read_json(_rolling_path(state_dir), {})
    return sorted(((run_id, row) for run_id, row in rows.items() if isinstance(row, dict)
                   and type(row.get("at")) in (int, float) and now - WINDOW_S < row["at"] <= now),
                  key=lambda item: item[1]["at"])


@contextmanager
def _rolling_locked(state_dir):
    """Serialise every read-modify-write of the rolling ledger across processes (agy tick, runner, release host)."""
    with open(private_dir(state_dir / "budget") / "rolling.lock", "a") as handle:
        fcntl.flock(handle, fcntl.LOCK_EX)
        yield


def tally(state_dir, run_id, kind, amounts, now):
    """Record an attempt that a scheduled limit does not gate (deploy, HTTP acceptance) for the total count."""
    with _rolling_locked(state_dir):
        _tally(state_dir, run_id, kind, amounts, now)


def _tally(state_dir, run_id, kind, amounts, now):
    rows = {key: row for key, row in read_json(_rolling_path(state_dir), {}).items()
            if not isinstance(row, dict) or type(row.get("at")) not in (int, float) or row["at"] > now - 2 * WINDOW_S}
    rows[run_id] = {"at": now, "kind": kind, **amounts}
    write_json(_rolling_path(state_dir), rows)


def reserve(state_dir, limits, amounts, run_id, now):
    """Record `amounts` for run_id and return None, or return why the day's budget cannot hold them."""
    if refused := configured(limits, amounts):
        return refused
    spans = [provider for provider in amounts if rolling(limits.get(provider))]
    if spans:
        with _rolling_locked(state_dir):
            for provider in sorted(spans):
                recent = [row.get(provider, {}) for _, row in window(state_dir, now) if row.get("kind") == "scheduled"]
                for field in ROLLING_FIELDS:
                    used, limit = sum(row.get(field) or 0 for row in recent), limits[provider][f"rolling_{field}"]
                    if used + amounts[provider][field] > limit:
                        return f"{provider} rolling 24h {field} budget exhausted ({used}+{amounts[provider][field]}>{limit})"
            _tally(state_dir, run_id, "scheduled", {provider: dict(amounts[provider]) for provider in spans}, now)
    amounts = {provider: need for provider, need in amounts.items() if provider not in spans}
    if not amounts:
        return None
    ledger = read_json(_path(state_dir, day(now)), {})
    for provider, need in sorted(amounts.items()):
        cap = limits.get(provider) if isinstance(limits, dict) else None
        for field in FIELDS:
            wanted = need.get(field) if isinstance(need, dict) else None
            if type(wanted) not in (int, float) or wanted <= 0:
                return f"{provider} {field} reservation is unmeasured"
            limit = cap.get(f"daily_{field}") if isinstance(cap, dict) else None
            if type(limit) not in (int, float):
                return f"{provider} daily {field} limit is unset"
            used = sum(row.get(provider, {}).get(field, 0) for row in ledger.values())
            if used + wanted > limit:
                return f"{provider} daily {field} budget exhausted ({used}+{wanted}>{limit})"
    ledger[run_id] = amounts
    write_json(_path(state_dir, day(now)), ledger)
    return None


def settle(state_dir, when, run_id, actual):
    """Replace reserved amounts with measured ones; an unknown (None) amount keeps the reservation.

    Only a measured overrun pauses the provider, until the next ledger day; unknown usage does not.
    """
    if run_id not in read_json(_path(state_dir, when), {}) and run_id in read_json(_rolling_path(state_dir), {}):
        with _rolling_locked(state_dir):
            ledger = read_json(_rolling_path(state_dir), {})
            for provider, used in actual.items():
                for field in ROLLING_FIELDS:
                    if used.get(field) is not None and isinstance(ledger.get(run_id, {}).get(provider), dict):
                        ledger[run_id][provider][field] = used[field]
            write_json(_rolling_path(state_dir), ledger)
        return
    path = _path(state_dir, when)
    ledger = read_json(path, {})
    row = ledger.get(run_id)
    if row is None:
        return
    for provider, used in actual.items():
        for field in (*FIELDS, "tokens_basis"):
            if used.get(field) is not None and provider in row:
                row[provider][field] = used[field]
        if used.get("over_budget"):
            paused = read_json(state_dir / "budget" / "paused.json", {})
            paused[provider] = {"run_id": run_id, "until": calendar.timegm(time.strptime(when, "%Y-%m-%d")) + 86400}
            write_json(state_dir / "budget" / "paused.json", paused)
    write_json(path, ledger)


def active_pauses(state_dir, now, prune=False):
    """Pauses whose `until` is still ahead; expired and legacy run_id-only entries are ignored, and dropped on prune."""
    path = state_dir / "budget" / "paused.json"
    paused = read_json(path, {})
    entries = paused.items() if isinstance(paused, dict) else ()
    active = {provider: entry for provider, entry in entries
              if isinstance(entry, dict) and type(entry.get("until")) in (int, float) and entry["until"] > now}
    if prune and active != paused:
        write_json(path, active)
    return active


class TurnGuard:
    """Driver contract: reserve a bounded token request immediately before each native turn."""
    def __init__(self, remaining):
        self.remaining = dict(remaining)
        self.deadline = remaining.get("deadline", time.monotonic() + remaining["time_s"])
        self.started = 0
        self.pending = None

    def start(self, max_tokens):
        if (self.pending is not None or type(max_tokens) is not int or max_tokens <= 0
                or self.remaining["turns"] < 1 or self.remaining["tokens"] < max_tokens
                or time.monotonic() >= self.deadline):
            return False
        self.remaining["turns"] -= 1
        self.remaining["tokens"] -= max_tokens
        self.pending = max_tokens
        self.started += 1
        return True

    def finish(self, tokens):
        if self.pending is None:
            raise ValueError("no native turn reserved")
        if type(tokens) is int and 0 <= tokens <= self.pending:
            self.remaining["tokens"] += self.pending - tokens
            self.pending = None
