#!/usr/bin/env python3
"""Require SystemRoot after env_clear in children that set AGENTDESK_API_URL.

Windows nightly Full tests failed four cli::args loopback tests because
isolated_cli cleared SystemRoot. Winsock needs that variable. The error asks
the helper to pass SystemRoot through after env_clear.
"""

from __future__ import annotations

import argparse
from pathlib import Path
import re
import sys

ENV_CLEAR = re.compile(r"\.env_clear\(\)")
API_URL = re.compile(r"AGENTDESK_API_URL")
SYSTEM_ROOT = re.compile(r"SystemRoot")
CHAIN_END = re.compile(r"\.(?:output|spawn|status)\s*\(")
MAX_CHAIN_LINES = 40


def command_chain(lines: list[str], start: int) -> str:
    chunk: list[str] = []
    for line in lines[start : start + MAX_CHAIN_LINES]:
        chunk.append(line)
        if CHAIN_END.search(line):
            break
    return "\n".join(chunk)


def violations(root: Path) -> list[str]:
    found: list[str] = []
    src = root / "src"
    if not src.is_dir():
        return found
    for path in sorted(src.rglob("*.rs")):
        lines = path.read_text(encoding="utf-8").splitlines()
        for index, line in enumerate(lines):
            if not ENV_CLEAR.search(line):
                continue
            chain = command_chain(lines, index)
            if API_URL.search(chain) and not SYSTEM_ROOT.search(chain):
                rel = path.relative_to(root).as_posix()
                found.append(
                    f"{rel}:{index + 1}: env_clear child that sets AGENTDESK_API_URL "
                    "must pass SystemRoot after env_clear (Winsock on Windows)"
                )
    return found


def check(root: Path) -> int:
    found = violations(root)
    if found:
        print("Windows env_clear SystemRoot check failed:", file=sys.stderr)
        for item in found:
            print(item, file=sys.stderr)
        return 1
    print("Windows env_clear SystemRoot check passed")
    return 0


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--repo-root", type=Path, default=Path(__file__).resolve().parents[1])
    return check(parser.parse_args().repo_root)


if __name__ == "__main__":
    raise SystemExit(main())
