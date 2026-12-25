"""Track unevaluated deploys by scenario and cell. Exit 3 from the third consecutive skip."""

from __future__ import annotations

import argparse
import fcntl
import json
import os
import sys
import tempfile
from pathlib import Path


def record(state: Path, key: str, *, skipped: bool) -> int:
    state.parent.mkdir(parents=True, exist_ok=True)
    with state.with_name(state.name + ".lock").open("a") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX)
        return _record_locked(state, key, skipped=skipped)


def _record_locked(state: Path, key: str, *, skipped: bool) -> int:
    try:
        counts = json.loads(state.read_text(encoding="utf-8"))
    except (OSError, ValueError):
        counts = {}
    if not isinstance(counts, dict):
        counts = {}
    previous = counts.get(key)
    count = (previous if type(previous) is int and previous > 0 else 0) + 1 if skipped else 0
    if count == 0 and key not in counts:
        return 0
    counts[key] = count
    fd, tmp = tempfile.mkstemp(prefix=state.name + ".", dir=state.parent)
    try:
        with os.fdopen(fd, "w", encoding="utf-8") as handle:
            json.dump(counts, handle, sort_keys=True)
        os.replace(tmp, state)
    except BaseException:
        Path(tmp).unlink(missing_ok=True)
        raise
    return count


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("outcome", choices=("skipped", "evaluated"))
    parser.add_argument("--state", required=True)
    parser.add_argument("--scenario", required=True)
    parser.add_argument("--cell", required=True)
    args = parser.parse_args(argv)
    try:
        count = record(Path(args.state), f"{args.scenario}:{args.cell}", skipped=args.outcome == "skipped")
    except OSError as error:
        print(f"skip streak state unavailable: {error}", file=sys.stderr)
        return 1
    print(count)
    return 3 if count >= 3 else 0


if __name__ == "__main__":
    sys.exit(main())
