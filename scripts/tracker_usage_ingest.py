import argparse
import json
import os
import plistlib
import re
import stat
import subprocess
import sys
import time
import urllib.error
import urllib.parse
import urllib.request
from pathlib import Path
from xml.parsers.expat import ExpatError

PROVIDERS = {"claude_code": "claude", "codex": "codex"}
WINDOWS = {
    "claude": {"session", "weekly", "weekly_opus", "weekly_fable"},
    "codex": {"session", "weekly"},
}


def checked_pairs(pairs):
    result = dict(pairs)
    if len(pairs) != len(result):
        raise ValueError("duplicate JSON key")
    return result


def decode_json(raw):
    return json.loads(raw, object_pairs_hook=checked_pairs)


def timestamp(value):
    if type(value) is not int or not 0 < value < 2**63:
        raise ValueError("invalid timestamp")
    return value


def windows_for(account, provider, captured):
    windows = account["windows"]
    if not isinstance(windows, list) or not windows:
        raise ValueError("missing windows")
    result = {}
    for window in windows:
        key = window["key"]
        pct = window.get("remainingPct")
        reset = window.get("resetsAtMillis")
        if not isinstance(key, str) or not key.strip() or key in result:
            raise ValueError("invalid or duplicate window key")
        if key not in WINDOWS[provider]:
            continue
        if pct is not None and (type(pct) not in (int, float) or not 0 <= pct <= 100):
            raise ValueError("invalid remaining percentage")
        if pct is not None and reset is not None and reset <= captured:
            raise ValueError("window expired before capture")
        result[key] = {"key": key, "remaining_pct": pct,
                       "resets_at_millis": timestamp(reset) if reset is not None else None}
    if not any(row["remaining_pct"] is not None for row in result.values()):
        raise ValueError("no measured supported window")
    return list(result.values())


def read_accounts(raw):
    prefs = plistlib.loads(raw)
    data = prefs.get("menubar.lastKnownSnapshot") if isinstance(prefs, dict) else None
    if not isinstance(data, bytes):
        raise ValueError("missing plist Data snapshot")
    snapshot = decode_json(data)
    if not isinstance(snapshot, dict):
        raise ValueError("invalid snapshot")
    if type(snapshot["schemaVersion"]) is not int or snapshot["schemaVersion"] != 1:
        raise ValueError("unsupported snapshot version")
    accounts = snapshot["providers"]
    if not isinstance(accounts, dict):
        raise ValueError("invalid snapshot accounts")
    return accounts


def active_slot(cswap):
    try:
        listing = subprocess.run([str(cswap), "list", "--json"], check=True, timeout=30,
                                 env={"HOME": str(Path.home()), "PATH": "/opt/homebrew/bin:/usr/bin:/bin"},
                                 stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
        slot = decode_json(listing.stdout)["activeAccountNumber"]
        if type(slot) is not int:
            raise ValueError("no active managed account")
        return slot
    except (OSError, subprocess.SubprocessError, ValueError, KeyError, TypeError):
        print("tracker ingest: active cswap account unavailable", file=sys.stderr)
        return None


def payloads(raw, mapping, observed, cswap=None):
    if not isinstance(mapping, dict) or not mapping:
        raise ValueError("invalid account mapping")
    targets = set()
    slots = set()
    for account_id, target in mapping.items():
        if (not isinstance(account_id, str) or not account_id.strip() or not isinstance(target, list) or len(target) not in (2, 3)
                or not all(isinstance(x, str) and x.strip() and x == x.strip() for x in target[:2])):
            raise ValueError("invalid account mapping")
        if (target[0] not in WINDOWS or not re.fullmatch(r"[a-z][a-z0-9_-]{0,63}", target[1])
                or tuple(target[:2]) in targets):
            raise ValueError("unsupported provider or duplicate target")
        targets.add(tuple(target[:2]))
        for slot in target[2:]:
            if target[0] != "claude" or type(slot) is not int or slot < 1 or slot in slots:
                raise ValueError("invalid or duplicate cswap account number")
            slots.add(slot)
    if slots and ("claude", "default") in targets:
        raise ValueError("claude default follows the active cswap account")
    try:
        accounts = read_accounts(raw)
    except (ValueError, KeyError, TypeError, plistlib.InvalidFileException, ExpatError):
        accounts = {}
        print("tracker ingest: snapshot unavailable", file=sys.stderr)
    active = active_slot(cswap) if slots else None
    active_report = {}
    result = []
    for account_id, (provider, profile_id, *slot) in mapping.items():
        report = {"provider": provider, "profile_id": profile_id, "observed_at_millis": observed}
        try:
            account = accounts[account_id]
            if PROVIDERS.get(account["providerId"]) != provider:
                raise ValueError("provider does not match the mapping")
            captured = timestamp(account["capturedAtMillis"])
            if not 0 <= observed - captured < 1_800_000:
                raise ValueError("capture outside the freshness window")
            report.update(captured_at_millis=captured, windows=windows_for(account, provider, captured))
        except (ValueError, KeyError, TypeError, AttributeError):
            report["available"] = False
        result.append(report)
        if slot == [active]:
            active_report = report
    if slots:
        result.append({"provider": "claude", "profile_id": "default",
                       "observed_at_millis": observed, "available": False})
        if "windows" in active_report:
            result.append({**active_report, "profile_id": "default", "observed_at_millis": observed + 1})
    return result


def read_token(path):
    fd = os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
    with os.fdopen(fd, encoding="ascii") as handle:
        info = os.fstat(handle.fileno())
        if not stat.S_ISREG(info.st_mode) or info.st_uid != os.getuid() or info.st_mode & 0o077:
            raise ValueError("token file must be private and owned by the current user")
        token = handle.read(4097).strip()
    if not token or len(token) > 4096 or any(not 33 <= ord(c) <= 126 for c in token):
        raise ValueError("invalid token")
    return token


class NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, req, fp, code, msg, headers, newurl):
        return None


def post_snapshots(base_url, token, snapshots):
    url = urllib.parse.urlsplit(base_url)
    loopback = url.hostname in ("127.0.0.1", "::1", "localhost")
    if (not url.hostname or url.username is not None or url.password is not None
            or url.path not in ("", "/") or url.query or url.fragment
            or (url.scheme != "https" and not (url.scheme == "http" and loopback))):
        raise ValueError("endpoint must be an HTTPS origin or an HTTP loopback origin")
    headers = {"Content-Type": "application/json"}
    if token is not None:
        headers["Authorization"] = f"Bearer {token}"
    elif not loopback:
        print("tracker ingest: a remote HTTPS server requires --token-file", file=sys.stderr)
        return 1
    endpoint = url._replace(path="/api/rate-limits/ingest").geturl()
    opener = urllib.request.build_opener(urllib.request.ProxyHandler({}), NoRedirect())
    failures = 0
    for snapshot in snapshots:
        request = urllib.request.Request(endpoint, data=json.dumps(snapshot, allow_nan=False).encode(),
                                         headers=headers)
        try:
            with opener.open(request, timeout=10) as response:
                if not 200 <= response.status < 300:
                    failures += 1
        except urllib.error.HTTPError as error:
            error.close()
            failures += 1
            print(f"tracker ingest: rejected by endpoint (HTTP {error.code})", file=sys.stderr)
        except (OSError, ValueError):
            failures += 1
            print("tracker ingest: could not reach endpoint", file=sys.stderr)
    return failures


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--plist", required=True, type=Path)
    parser.add_argument("--mapping", required=True, type=Path)
    parser.add_argument("--token-file", type=Path)
    parser.add_argument("--server", required=True)
    parser.add_argument("--cswap", type=Path, default=Path.home() / ".local/bin/cswap")
    args = parser.parse_args()
    try:
        mapping = decode_json(args.mapping.read_bytes())
        token = read_token(args.token_file) if args.token_file is not None else None
        try:
            raw = args.plist.read_bytes()
        except OSError:
            raw = None
        snapshots = payloads(raw, mapping, time.time_ns() // 1_000_000, args.cswap)
        return int(post_snapshots(args.server, token, snapshots) != 0)
    except (OSError, ValueError, KeyError, TypeError, plistlib.InvalidFileException, ExpatError):
        print("tracker ingest: could not read inputs or validate endpoint", file=sys.stderr)
        return 1


if __name__ == "__main__":
    raise SystemExit(main())
