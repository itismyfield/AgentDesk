import json
import time
from pathlib import Path
from typing import Any, Callable


def _json_int(value: Any, minimum: int = 1) -> int | None:
    if type(value) is not int:
        return None
    return value if value >= minimum else None


def _expected_id(value: Any) -> int | None:
    if (
        not isinstance(value, str)
        or not value
        or not value.isascii()
        or not value.isdecimal()
    ):
        return None
    parsed = int(value, 10)
    return parsed if parsed >= 1 else None


def _identity_string(value: Any) -> bool:
    return isinstance(value, str) and bool(value.strip())


def _invalid_query() -> dict[str, Any]:
    return {
        "status": "failed",
        "reason": (
            "invalid query identity: provider must be a nonempty string and "
            "channel_id/message_id must be nonzero ASCII decimal strings; "
            "expected_kind must be body, tool or tool_result"
        ),
    }


def _scan_o_ledger(o_store_root: Path, *, provider: str, channel_id: int,
                   message_id: int, expected_kind: str) -> dict[str, Any]:
    ledger = o_store_root / str(channel_id) / "ledger.jsonl"
    try:
        lines = ledger.read_text(encoding="utf-8").splitlines()
    except FileNotFoundError:
        lines = []
    except (OSError, UnicodeError) as error:
        return {"status": "unevaluable", "reason": f"O ledger unavailable: {error}"}
    prepared: dict[int, dict[str, Any]] = {}
    matches: list[tuple[int, dict[str, Any] | None]] = []
    malformed = 0
    for line in lines:
        try:
            entry = json.loads(line)["entry"]
        except (ValueError, KeyError, TypeError):
            entry = None
        if not isinstance(entry, dict):
            malformed += 1
            continue
        kind, serial = entry.get("type"), _json_int(entry.get("serial"), 0)
        if serial is None:
            continue
        if kind == "prepared":
            prepared[serial] = entry
        elif kind == "posted" and _json_int(entry.get("msg_id")) == message_id:
            matches.append((serial, prepared.get(serial)))
    if len(matches) != 1:
        reason = f"expected one O ledger posted record, found {len(matches)}"
        if malformed:
            reason += f"; malformed_lines={malformed}"
        return {"status": "failed", "reason": reason, "o_posted_records": len(matches)}
    serial, piece = matches[0]
    unit = piece.get("unit_key") if piece is not None else None
    if not (
        isinstance(unit, dict)
        and _json_int(unit.get("channel_id")) == channel_id
        and _identity_string(unit.get("provider"))
        and unit.get("provider") == provider
    ):
        return {"status": "failed", "reason": "O posted record lacks a prepared unit for this channel"}
    if unit.get("kind") != expected_kind:
        return {"status": "failed", "reason": "O prepared unit kind differs from expected kind",
                "expected_kind": expected_kind, "unit_kind": unit.get("kind")}
    return {
        "status": "evaluated",
        "reason": "O ledger posted record observed",
        "ledger": str(ledger),
        "serial": serial,
        "unit_kind": unit.get("kind"),
        "response_message_id": str(message_id),
    }


def _scan(runtime_root: Path, *, provider: str, channel_id: int,
          message_id: int, expected_kind: str) -> dict[str, Any]:
    result = _scan_o_ledger(runtime_root.parent / "o_store", provider=provider, channel_id=channel_id,
                            message_id=message_id, expected_kind=expected_kind)
    result["output_owner"] = "o"
    return result


def scan_records(runtime_root: Path, *, provider: str, channel_id: str,
                 message_id: str, expected_kind: str = "body") -> dict[str, Any]:
    channel, message = _expected_id(channel_id), _expected_id(message_id)
    if (not _identity_string(provider) or channel is None or message is None
            or expected_kind not in ("body", "tool", "tool_result")):
        return _invalid_query()
    return _scan(runtime_root, provider=provider, channel_id=channel, message_id=message,
                 expected_kind=expected_kind)


def poll_records(
    runtime_root: Path, *, provider: str, channel_id: str, message_id: str,
    expected_kind: str = "body",
    timeout_s: float = 15.0,
    interval_s: float = 0.25,
    monotonic: Callable[[], float] = time.monotonic,
    sleep: Callable[[float], None] = time.sleep,
) -> dict[str, Any]:
    started = monotonic()
    deadline = started + max(timeout_s, 0.0)
    channel, message = _expected_id(channel_id), _expected_id(message_id)
    if (not _identity_string(provider) or channel is None or message is None
            or expected_kind not in ("body", "tool", "tool_result")):
        result = _invalid_query()
        result["elapsed_s"] = round(monotonic() - started, 3)
        return result
    result = _scan(runtime_root, provider=provider, channel_id=channel, message_id=message,
                   expected_kind=expected_kind)
    while result["status"] != "evaluated" and monotonic() < deadline:
        sleep(min(interval_s, max(0.0, deadline - monotonic())))
        result = _scan(runtime_root, provider=provider, channel_id=channel, message_id=message,
                       expected_kind=expected_kind)
    result["elapsed_s"] = round(monotonic() - started, 3)
    return result
