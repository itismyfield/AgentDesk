import datetime as dt
import json
from pathlib import Path
import time
import urllib.parse
import urllib.request

if __package__:
    from .tui_relay import http_auth
else:
    from tui_relay import http_auth

KST = dt.timezone(dt.timedelta(hours=9))


def exhausted(base_url, provider, channel_id, now=None, *, format_reset=dt.datetime.isoformat):
    try:
        path = Path.home() / ".adk/e2e-continuous/provider-pause.json"
        pause = json.loads(path.read_text(encoding="utf-8"))[provider]
        until = dt.datetime.fromisoformat(pause["until"].replace("Z", "+00:00"))
        reason = " ".join(pause["reason"].split())
        if until.tzinfo is not None and reason and until.timestamp() > (time.time() if now is None else now):
            return f"{provider} paused: {reason} reset={format_reset(until.astimezone(KST))}"
    except (AttributeError, KeyError, OSError, OverflowError, RuntimeError, TypeError, ValueError):
        pass
    query = urllib.parse.urlencode({"channel_id": channel_id})
    try:
        request = urllib.request.Request(base_url.rstrip("/") + "/api/rate-limits?" + query,
                                         headers=http_auth.request_headers(base_url, {}))
        with urllib.request.urlopen(request, timeout=5) as response:
            payload = json.load(response)
        profiles = payload.get("channel_profiles", {}).get(provider)
        entries = payload.get("providers")
    except (OSError, ValueError, AttributeError):
        return None
    if not isinstance(profiles, list) or not profiles or not isinstance(entries, list):
        return None
    now = time.time() if now is None else now
    first = None
    for profile in profiles:
        if not isinstance(profile, str) or not profile:
            return None
        entry = next((row for row in entries if isinstance(row, dict) and row.get("provider") == provider
                      and row.get("profile_id") == profile), None)
        if not entry or entry.get("stale") is not False:
            return None
        for bucket in entry.get("buckets") if isinstance(entry.get("buckets"), list) else []:
            if not isinstance(bucket, dict):
                continue
            remaining, reset = bucket.get("remaining"), bucket.get("reset")
            if type(remaining) is int and remaining == 0 and type(reset) is int and reset > now:
                if first is None:
                    first = bucket
                break
        else:
            return None
    reset_at = dt.datetime.fromtimestamp(first["reset"], KST)
    return f"{provider} {first.get('name')} reset={format_reset(reset_at)}"
