#!/usr/bin/env python3
"""Keep repo-root agent contract files out of the Git index.

AgentDesk tracks no CLAUDE.md or AGENTS.md. Those files were committed and later
deleted; a tracked copy becomes a second instruction source beside the Obsidian
prompts named in docs/source-of-truth.md.
"""

from __future__ import annotations

import argparse
import json
import os
from pathlib import Path
import subprocess
import sys

CONTRACT_NAMES = frozenset({"CLAUDE.md", "AGENTS.md"})


def tracked_contract_files(root: Path) -> list[str]:
    result = subprocess.run(
        ["git", "-C", str(root), "ls-files", "--full-name", "-z"],
        capture_output=True,
        check=True,
    )
    paths = [os.fsdecode(path) for path in result.stdout.split(b"\0") if path]
    return [path for path in paths if Path(path).name in CONTRACT_NAMES]


def check(root: Path) -> int:
    try:
        paths = tracked_contract_files(root)
    except (OSError, subprocess.CalledProcessError) as error:
        detail = (
            error.stderr.decode(errors="replace").strip()
            if isinstance(error, subprocess.CalledProcessError)
            else str(error)
        )
        print(f"repo agent contract files: cannot inspect Git index: {detail}", file=sys.stderr)
        return 2
    if paths:
        print(
            "tracked CLAUDE.md or AGENTS.md is forbidden; keep agent instructions in the Obsidian prompts:",
            file=sys.stderr,
        )
        for path in paths:
            print(json.dumps(path), file=sys.stderr)
        return 1
    print("repo agent contract files check passed")
    return 0


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--repo-root", type=Path, default=Path(__file__).resolve().parents[1])
    return check(parser.parse_args().repo_root)


if __name__ == "__main__":
    raise SystemExit(main())
