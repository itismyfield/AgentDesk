import json


class ForeignOwner(RuntimeError):
    pass


def hc_endpoint(runtime_root, channel_id, detail=None):
    root = runtime_root / "session_hosts_approval"
    pending = root / "pending"
    if pending.exists() and pending.read_bytes() != b"committed":
        raise ValueError("session host approval pending")
    snapshot = json.loads((root / "current.json").read_text(encoding="utf-8"))
    if snapshot.get("schema") != 1:
        raise ValueError("unknown session host approval schema")
    projection = snapshot["projection"]
    core = projection["hosts"].get("herdr_core", {})
    key = core.get("channels", {}).get(str(channel_id))
    if not key:
        raise ValueError(f"channel={channel_id} 채널의 엔진이 hc 가 아님")
    node = core.get("endpoints", {}).get(key, {}).get("execution_node")
    if not node or not projection.get("local_node"):
        raise ValueError("hc endpoint binding unavailable")
    if node.strip() != projection["local_node"]:
        raise ForeignOwner(f"channel={channel_id} hc endpoint on another node")
    if detail is not None and detail.get("session_cores", {}).get(f"hc/{key}") != "reachable":
        raise ValueError("hc endpoint unreachable")
    return key


def configured_channel(channel_id, configured_channels):
    target = str(channel_id)
    if (not target.isascii() or not target.isdecimal()
            or int(target) <= 0 or str(int(target)) != target):
        raise ValueError("reset target channel is unreadable")
    if (not isinstance(configured_channels, list)
            or any(not isinstance(value, str) or not value.isascii() or not value.isdecimal()
                   or int(value) <= 0 or str(int(value)) != value
                   for value in configured_channels)):
        raise ValueError("Herdr channels mapping unreadable; reset refused")
    return target in configured_channels


def preserve_herdr_session(*, channel_id, configured_channels, log):
    if configured_channel(channel_id, configured_channels):
        log("skipped: configured channel is owned by Herdr")
        return True
    return False
