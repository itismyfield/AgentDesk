"""Same-response attribution for bounded preflight diagnostics."""

import datetime as dt
import re
from collections import defaultdict
from urllib.parse import unquote_to_bytes


PREFIX = "turn_presence_unknown"
ATOM = re.compile(r"[a-z][a-z0-9_]*\Z")
GROUP = re.compile(r"turn_presence_unknown:(claude|codex):(~|(?:[A-Za-z0-9_.-]|%[0-9A-F]{2})+):"
                   r"([a-z][a-z0-9_]*):([a-z][a-z0-9_]*):([1-9][0-9]*):(0|[1-9][0-9]*)\Z")
STAMP = re.compile(r"\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d(?:\.\d+)?(?:Z|[+-]\d\d:\d\d)\Z")
QUEUE_REASON = re.compile(r"provider:([a-z0-9_-]+):pending_queue_depth:([1-9][0-9]*)\Z")
CHANNEL_NUMBER = r"[1-9][0-9]{0,19}"
WRITER_ALARM = re.compile(rf"tui_o:([a-z][a-z0-9_]*):({CHANNEL_NUMBER})")
RELAY_VERDICT = re.compile(
    rf"relay_verdict_(unknown|degraded|transport_unknown|unreachable)_(?:claude|codex|antigravity)_({CHANNEL_NUMBER})")
OUTPUT_STALL = re.compile(
    rf"o_stall:(?:o_delivery_stalled|o_drained_turn_open|o_unwitnessed):(?:claude|codex|antigravity):({CHANNEL_NUMBER})")


def unknown_family(reason):
    return isinstance(reason, str) and reason.startswith(PREFIX)


def agent_component(value):
    if value is None:
        return "~"
    return "".join(chr(b) if 65 <= b <= 90 or 97 <= b <= 122 or 48 <= b <= 57 or b in b"_.-"
                   else f"%{b:02X}" for b in value.encode("utf-8"))


def channel_id(value):
    if type(value) is str and re.fullmatch(CHANNEL_NUMBER, value):
        value = int(value)
    return value if type(value) is int and 0 < value < 2**64 else None


def _presence_owners(body):
    """Join every reported group to its channel ids in the same response."""
    reasons = body.get("degraded_reasons")
    if not isinstance(reasons, list) or any(not isinstance(r, str) for r in reasons):
        return {}, "Unknown reasons must be a string array"
    groups = [r for r in reasons if unknown_family(r)]
    rows = body.get(PREFIX)
    if not groups and not rows:
        return {}, None
    if not isinstance(rows, list) or not rows or not groups:
        return {}, "Unknown target/detail missing or invalid"
    expected, actual, seen = {}, defaultdict(list), set()
    try:
        for group in groups:
            match = GROUP.fullmatch(group)
            if match is None:
                return {}, "Unknown group malformed"
            provider, agent, reason, leaf, count, age = match.groups()
            decoded = None if agent == "~" else unquote_to_bytes(agent).decode("utf-8")
            if agent_component(decoded) != agent or int(age) < 60:
                return {}, "Unknown group is not canonical"
            key = (provider, agent, reason, leaf)
            if key in expected:
                return {}, "Unknown group duplicated"
            expected[key] = (group, int(count), int(age))
        for row in rows:
            if not isinstance(row, dict):
                return {}, "Unknown detail row malformed"
            channel, provider, agent = row["channel_id"], row["provider"], row["agent_id"]
            reason, leaf, age, stamp = row["reason"], row["hold_leaf"], row["elapsed_secs"], row["unknown_since"]
            if type(channel) is not int or channel_id(channel) is None or channel in seen:
                return {}, "Unknown detail channel invalid or duplicated"
            seen.add(channel)
            if (provider not in ("claude", "codex") or not isinstance(reason, str) or not ATOM.fullmatch(reason)
                    or (leaf is not None and (not isinstance(leaf, str) or not ATOM.fullmatch(leaf)))
                    or (agent is not None and not isinstance(agent, str)) or agent == ""
                    or type(age) is not int or age < 60):
                return {}, "Unknown detail fields invalid"
            if not isinstance(stamp, str) or not STAMP.fullmatch(stamp) or dt.datetime.fromisoformat(stamp).utcoffset() is None:
                return {}, "Unknown detail timestamp invalid"
            actual[(provider, agent_component(agent), reason, leaf or "none")].append((channel, age))
    except (KeyError, TypeError, ValueError, UnicodeError):
        return {}, "Unknown detail/group invalid"
    if actual.keys() != expected.keys() or any(
        len(actual[key]) != count or max(age for _, age in actual[key]) != max_age
        for key, (_, count, max_age) in expected.items()
    ):
        return {}, "Unknown group/detail mismatch"
    return {group: {channel for channel, _ in actual[key]} for key, (group, _, _) in expected.items()}, None


def _queue_owners(body, provider, count):
    """Attribute the provider sum only when the detail mailboxes account for every queued input."""
    boxes = body.get("mailboxes")
    if not isinstance(boxes, list):
        return set()
    depths = {}
    for box in boxes:
        if not isinstance(box, dict) or not isinstance(box.get("provider"), str) or not box["provider"]:
            return set()
        if box["provider"] != provider:
            continue
        channel, depth = channel_id(box.get("channel_id")), box.get("queue_depth")
        if channel is None or channel in depths or type(depth) is not int or depth < 0:
            return set()
        depths[channel] = depth
    if str(sum(depths.values())) != count:
        return set()
    return {channel for channel, depth in depths.items() if depth}


def _scope(target, channels):
    if target is None or not channels or None in channels:
        return "unknown"
    return "target" if target in channels else "foreign"


def classify_degraded_reasons(body, target_channel):
    """Return matching text, bounded code and scope for node reasons and cell alarms."""
    reasons = body.get("degraded_reasons")
    if not isinstance(reasons, list):
        return []
    target = channel_id(target_channel)
    presence, presence_error = _presence_owners(body)
    classifications = []
    for reason in reasons:
        channels = set()
        code = "unclassified"
        if not isinstance(reason, str):
            reason = None
        elif unknown_family(reason):
            code, channels = PREFIX, presence.get(reason, set())
        elif match := WRITER_ALARM.fullmatch(reason):
            code = "tui_o:reader_retention_stalled" if match[1] == "reader_retention_stalled" else "tui_o"
            channels = {channel_id(match[2])}
        elif match := RELAY_VERDICT.fullmatch(reason):
            code = "relay_verdict_unknown" if match[1] == "unknown" else "relay_verdict"
            channels = {channel_id(match[2])}
        elif match := OUTPUT_STALL.fullmatch(reason):
            code, channels = "o_stall", {channel_id(match[1])}
        elif match := QUEUE_REASON.fullmatch(reason):
            code, channels = "pending_queue_depth", _queue_owners(body, *match.groups())
        elif reason.startswith("herdr_") and ATOM.fullmatch(reason):
            code = "herdr"
        classifications.append((reason, code, _scope(target, channels)))
    if presence_error and body.get(PREFIX) and not any(unknown_family(r) for r in reasons):
        classifications.append((None, PREFIX, "unknown"))
    if "e2e_cells" in body:
        cells = body["e2e_cells"]
        alarms = cells.get("alarms") if isinstance(cells, dict) else None
        for alarm in alarms if isinstance(alarms, list) else [None]:
            channel = None
            if isinstance(alarm, dict) and isinstance(alarm.get("kind"), str) and ATOM.fullmatch(alarm["kind"]):
                channel = channel_id(alarm.get("channel_id"))
            classifications.append((None, "e2e_cell_alarm", _scope(target, {channel})))
    return classifications
