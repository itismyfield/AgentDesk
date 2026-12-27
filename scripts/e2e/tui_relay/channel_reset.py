from typing import Any


class ForeignOwner(RuntimeError):
    pass


def target_writer_rows(detail: dict[str, Any], *, provider: str, channel_id: str) -> list[dict[str, Any]] | None:
    """The target channel's tui_o writer readiness rows; None when health detail omits the list."""
    writers = detail.get("tui_o_writer_readiness") if isinstance(detail, dict) else None
    if not isinstance(writers, list):
        return None
    return [row for row in writers if isinstance(row, dict) and row.get("provider") == provider
            and str(row.get("channel_id")) == str(channel_id)]


def hc_endpoint(detail, provider, channel_id):
    rows = target_writer_rows(detail, provider=provider, channel_id=channel_id)
    host = rows[0].get("session_host") if rows and len(rows) == 1 else None
    if not isinstance(host, dict) or host.get("engine") != "hc":
        raise ValueError(f"channel={channel_id} 채널의 엔진이 hc 가 아님")
    key = host.get("endpoint")
    if not key or not host.get("node") or type(host.get("local")) is not bool:
        raise ValueError("hc endpoint binding unavailable")
    if not host["local"]:
        raise ForeignOwner(f"channel={channel_id} hc endpoint on another node")
    if detail.get("session_cores", {}).get(f"hc/{key}") != "reachable":
        raise ValueError("hc endpoint unreachable")


def configured_channel(channel_id, configured_channels):
    target = str(channel_id)
    if (not target.isascii() or not target.isdecimal()
            or int(target) <= 0 or str(int(target)) != target):
        raise ValueError("reset target channel is unreadable")
    if (not isinstance(configured_channels, list)
            or any(not isinstance(value, str) or not value.isascii() or not value.isdecimal()
                   or int(value) <= 0 or str(int(value)) != value
                   for value in configured_channels)):
        raise ValueError("the session host channels mapping unreadable; reset refused")
    return target in configured_channels


def preserve_hosted_session(*, channel_id, configured_channels, log):
    if configured_channel(channel_id, configured_channels):
        log("skipped: configured channel is owned by the session host")
        return True
    return False
