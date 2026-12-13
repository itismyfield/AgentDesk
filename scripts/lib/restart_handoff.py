import json
import re
import sys
from pathlib import Path


def inflight(root, provider, channel):
    if not re.fullmatch(r"[a-zA-Z0-9_-]+", provider) or not channel.isdecimal():
        raise ValueError("invalid restart destination")
    path = root / "runtime" / "discord_inflight" / provider / f"{int(channel)}.json"
    return json.loads(path.read_text())


def origin(root, provider, channel):
    try:
        generation = int((root / "runtime" / "generation").read_text())
    except (OSError, ValueError):
        return
    try:
        row = inflight(root, provider, channel)
        nonce = row.get("turn_nonce") if isinstance(row, dict) else None
    except (OSError, ValueError):
        nonce = None
    if not isinstance(nonce, str) or not re.fullmatch(r"[a-zA-Z0-9-]+", nonce):
        nonce = ""
    print(f"{generation}:{nonce}")


def reclaimable(root, artifact, nonce):
    fields = {}
    for line in Path(artifact).read_text().splitlines():
        key, _, value = line.partition("=")
        if key in fields:
            return False
        fields[key] = value
    if not any(key.startswith("report_") for key in fields):
        return True
    if fields.get("nonce") != nonce:
        return False
    provider = fields["report_provider"]
    channel = fields["report_channel"]
    generation = int(fields["report_generation"])
    turn = fields["report_turn"]
    try:
        row = inflight(root, provider, channel)
    except FileNotFoundError:
        return True
    if row["provider"] != provider or row["channel_id"] != int(channel):
        return False
    attempt = row.get("restart_attempt")
    if attempt is None:
        return True
    if not isinstance(attempt, str) or not isinstance(row["turn_nonce"], str):
        return False
    if type(row["restart_generation"]) is not int:
        return False
    return (attempt, row["turn_nonce"], row["restart_generation"]) != (nonce, turn, generation)


if __name__ == "__main__":
    action, directory, first, second = sys.argv[1:]
    if action == "origin":
        origin(Path(directory), first, second)
    else:
        try:
            sys.exit(0 if reclaimable(Path(directory), first, second) else 1)
        except (OSError, ValueError, KeyError, TypeError, AttributeError):
            sys.exit(1)
