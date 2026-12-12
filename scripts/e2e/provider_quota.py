import datetime as dt
import json
import time
import urllib.request

KST = dt.timezone(dt.timedelta(hours=9))


def exhausted(base_url, provider, now=None):
    try:
        with urllib.request.urlopen(base_url.rstrip("/") + "/api/rate-limits", timeout=5) as response:
            entries = json.load(response).get("providers")
    except (OSError, ValueError, AttributeError):
        return None
    now = time.time() if now is None else now
    for entry in entries if isinstance(entries, list) else []:
        if not isinstance(entry, dict) or entry.get("provider") != provider or entry.get("stale") is not False:
            continue
        for bucket in entry.get("buckets") if isinstance(entry.get("buckets"), list) else []:
            if not isinstance(bucket, dict):
                continue
            remaining, reset = bucket.get("remaining"), bucket.get("reset")
            if type(remaining) is int and remaining == 0 and type(reset) is int and reset > now:
                return f"{provider} {bucket.get('name')} reset={dt.datetime.fromtimestamp(reset, KST).isoformat()}"
    return None
