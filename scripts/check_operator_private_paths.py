#!/usr/bin/env python3
"""Keep operator-private routine scripts out of the Git index."""

from __future__ import annotations

import argparse
import json
import os
from pathlib import Path
import subprocess
import sys


def check(root: Path) -> int:
    try:
        result = subprocess.run(
            ["git", "-C", str(root), "ls-files", "--full-name", "-z", "--",
             ":(top,literal)routines"], capture_output=True, check=True,
        )
    except (OSError, subprocess.CalledProcessError) as error:
        detail = (error.stderr.decode(errors="replace").strip()
                  if isinstance(error, subprocess.CalledProcessError) else str(error))
        print(f"operator private paths: cannot inspect Git index: {detail}", file=sys.stderr)
        return 2
    paths = [os.fsdecode(path) for path in result.stdout.split(b"\0") if path]
    if paths:
        print("operator-private routines/ must not be tracked:", file=sys.stderr)
        for path in paths:
            print(json.dumps(path), file=sys.stderr)
        return 1
    print("operator private paths check passed")
    return 0


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--repo-root", type=Path, default=Path(__file__).resolve().parents[1])
    return check(parser.parse_args().repo_root)


if __name__ == "__main__":
    raise SystemExit(main())
