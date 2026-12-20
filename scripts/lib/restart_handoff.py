import re
import sys
from pathlib import Path


def origin(root, provider, channel):
    try:
        generation = int((root / "runtime" / "generation").read_text())
    except (OSError, ValueError):
        return
    if re.fullmatch(r"[a-zA-Z0-9_-]+", provider) and channel.isdecimal() and generation >= 0:
        print(generation)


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
    if not (re.fullmatch(r"[a-zA-Z0-9_-]+", provider) and channel.isdecimal()
            and re.fullmatch(r"[a-zA-Z0-9_-]+", nonce)
            and fields["report_generation"].isdecimal() and fields["report_message"].isdecimal()):
        return False
    path = root / "runtime" / "discord_restart_reports" / provider / f"{int(channel)}.{nonce}.json"
    try:
        path.lstat()
    except FileNotFoundError:
        return True
    return False


if __name__ == "__main__":
    action, directory, first, second = sys.argv[1:]
    if action == "origin":
        origin(Path(directory), first, second)
    else:
        try:
            sys.exit(0 if reclaimable(Path(directory), first, second) else 1)
        except (OSError, ValueError, KeyError, TypeError, AttributeError):
            sys.exit(1)
