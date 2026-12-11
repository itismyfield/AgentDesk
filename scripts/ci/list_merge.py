#!/usr/bin/env python3
"""Git merge driver for keyed repository lists."""

import argparse
from pathlib import Path
import sys

from nextest_removal import parse_justifications
from rust_test_relocations import RELOCATIONS, parse_relocations
from rust_test_sources import WAIT_ALLOWLIST, parse_wait_allowlist
from source_guard_rows import parse_source_guard_rows
from statecharts_tlc import CheckError, EXPECTED_REPO_PATH, expected_rows, parse_expected


EXPECTED = EXPECTED_REPO_PATH
REASONS = "scripts/ci/test-removal-justifications.txt"
SOURCE_GUARDS = "scripts/ci/source_text_guard_allowlist.txt"
LISTS = (EXPECTED, REASONS, SOURCE_GUARDS, RELOCATIONS, WAIT_ALLOWLIST)


class GuardError(ValueError):
    """A list contract or three-way merge violation."""


def data_lines(text: str) -> list[str]:
    return [line for line in text.splitlines() if line.strip() and not line.lstrip().startswith("#")]


def parse(path: str, text: str, source: str) -> dict:
    try:
        if path == EXPECTED:
            parse_expected(text, source)
            return expected_rows(text)
        if path == REASONS:
            return dict(zip(parse_justifications(text, source), data_lines(text), strict=True))
        if path == RELOCATIONS:
            keys = [before[0::2] for before, _ in parse_relocations(text)]
            return dict(zip(keys, data_lines(text), strict=True))
        if path == WAIT_ALLOWLIST:
            keys, findings = parse_wait_allowlist(text)
            rows = dict(zip(keys, data_lines(text), strict=True))
        elif path == SOURCE_GUARDS:
            rows, findings = parse_source_guard_rows(text, source)
        else:
            raise ValueError(f"unknown list {path}")
        if findings:
            raise ValueError("\n".join(findings))
        return rows
    except (CheckError, ValueError) as error:
        raise GuardError(f"{source}: {error}") from error


def key_order(key) -> tuple:
    return (key,) if isinstance(key, str) else tuple(part or "" for part in key)


def merge_rows(base: dict, ours: dict, theirs: dict, source: str) -> dict:
    rows = {}
    for key in sorted(ours.keys() | theirs.keys(), key=key_order):
        before, left, right = base.get(key), ours.get(key), theirs.get(key)
        if before is not None and (left is None or right is None):
            continue
        if left == before:
            rows[key] = right
        elif right == before or left == right:
            rows[key] = left
        else:
            raise GuardError(f"{source}: different edits for {key!r}; resolve the source branches first")
    return rows


def comments(text: str) -> list[str]:
    return [line for line in text.splitlines() if line.lstrip().startswith("#")]


def render(header: list[str], rows: dict) -> str:
    return "".join(f"{line}\n" for line in header + [rows[key] for key in sorted(rows, key=key_order)])


def merge_text(path: str, base: str, ours: str, theirs: str) -> str:
    """Apply deletion precedence and return the validated list in key order."""
    rows = merge_rows(*(parse(path, "\n".join(dict.fromkeys(text.splitlines())), f"{side}:{path}")
                        for side, text in zip(("base", "ours", "theirs"), (base, ours, theirs))), path)
    before, left, right = (list(dict.fromkeys(comments(text))) for text in (base, ours, theirs))
    if left == before:
        header = right
    elif right == before or left == right:
        header = left
    else:
        header = [line for line in before if line in left and line in right]
        header += sorted((set(left) | set(right)) - set(before))
    result = render(header, rows)
    parse(path, result, f"merged:{path}")
    return result


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("base", type=Path)
    parser.add_argument("ours", type=Path)
    parser.add_argument("theirs", type=Path)
    parser.add_argument("path", choices=LISTS)
    args = parser.parse_args()
    try:
        result = merge_text(args.path, *(file.read_text(encoding="utf-8")
                                         for file in (args.base, args.ours, args.theirs)))
        args.ours.write_text(result, encoding="utf-8", newline="\n")
    except (OSError, UnicodeError, GuardError) as error:
        print(f"list merge: {error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
