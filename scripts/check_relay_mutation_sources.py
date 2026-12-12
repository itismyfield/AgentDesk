#!/usr/bin/env python3
"""Report the tested on-disk sources; require HEAD equality in CI."""
from __future__ import annotations

import hashlib
import os
import subprocess
from io import BytesIO
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
SOURCES = (
    "scripts/run_relay_authority_mutations.sh",
    "tests/test_relay_authority_mutations.py",
    "tests/test_relay_authority_mutation_coupling.py",
    "scripts/check_relay_mutation_sources.py",
    "scripts/ci-script-checks.sh",
    "scripts/ci/checks.d/0480-relay-authority-fixed-mutation-gate-5071.sh",
)


def head_hashes() -> dict[str, str]:
    requests = b"".join(f"HEAD:{path}\n".encode() for path in SOURCES)
    try:
        batch = subprocess.run(
            ["git", "cat-file", "--batch"], cwd=ROOT, input=requests, capture_output=True, check=True,
        )
    except (OSError, subprocess.CalledProcessError):
        return {}

    frames = BytesIO(batch.stdout)
    hashes = {}
    for path in SOURCES:
        header = frames.readline()
        if header == f"HEAD:{path} missing\n".encode():
            continue
        try:
            _, kind, length = header.split()
            size = int(length)
        except ValueError:
            break
        if not 0 <= size < len(batch.stdout):
            break
        data = frames.read(size)
        if len(data) != size or frames.read(1) != b"\n":
            break
        if kind == b"blob":
            hashes[path] = hashlib.sha256(data).hexdigest()
    return hashes


def main() -> int:
    verify = os.environ.get("GITHUB_ACTIONS", "false") == "true"
    committed = head_hashes()
    mismatches = []
    for relative in SOURCES:
        actual = hashlib.sha256((ROOT / relative).read_bytes()).hexdigest()
        expected = committed.get(relative, "unavailable")
        print(f"MUTATION_SOURCE path={relative} sha256={actual} head_sha256={expected}", flush=True)
        if actual != expected:
            mismatches.append(relative)
    if verify and mismatches:
        print(f"ERROR mutation sources differ from HEAD: {', '.join(mismatches)}", flush=True)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
