#!/usr/bin/env python3
"""Refresh the protected body hashes after review or landing regeneration."""

import json
from pathlib import Path
import sys

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from check_legacy_supervision_census import PROTECTED_HASHES, measure_protected


def main() -> int:
    root = Path.cwd()
    try:
        result = json.dumps(measure_protected(root), indent=2, sort_keys=True) + "\n"
        (root / PROTECTED_HASHES).write_text(result, encoding="utf-8", newline="\n")
    except (OSError, ValueError) as error:
        print(error, file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
