#!/usr/bin/env python3
"""Git merge driver for keyed repository lists."""

import argparse
from io import BytesIO
from pathlib import Path
import subprocess
import sys
import tarfile
from tempfile import TemporaryDirectory

from nextest_removal import judge_justifications, parse_justifications
from rust_test_relocations import RELOCATIONS, parse_relocations
from rust_test_sources import platform_tests
from source_guard_rows import parse_source_guard_rows
from wait_allow_entries import LIST as WAIT_ALLOWLIST, parse_merge_rows


REASONS = "scripts/ci/test-removal-justifications.txt"
SOURCE_GUARDS = "scripts/ci/source_text_guard_allowlist.txt"
LISTS = (REASONS, SOURCE_GUARDS, RELOCATIONS, WAIT_ALLOWLIST)


class GuardError(ValueError):
    """A list contract or three-way merge violation."""


def data_lines(text: str) -> list[str]:
    return [line for line in text.splitlines() if line.strip() and not line.lstrip().startswith("#")]


def parse(path: str, text: str, source: str) -> dict:
    try:
        if path == REASONS:
            return dict(zip(parse_justifications(text, source), data_lines(text), strict=True))
        if path == RELOCATIONS:
            keys = [before[0::2] for before, _ in parse_relocations(text)]
            return dict(zip(keys, data_lines(text), strict=True))
        if path == WAIT_ALLOWLIST:
            rows, findings = parse_merge_rows(text)
        elif path == SOURCE_GUARDS:
            rows, findings = parse_source_guard_rows(text, source)
        else:
            raise ValueError(f"unknown list {path}")
        if findings:
            raise ValueError("\n".join(findings))
        return rows
    except ValueError as error:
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


def landed_rows(rows, inputs):
    parser = argparse.ArgumentParser(add_help=False, allow_abbrev=False)
    parser.add_argument("--worktree", type=Path, default=Path.cwd())
    root = parser.parse_known_args()[0].worktree.resolve()

    def git(*args):
        return subprocess.check_output(["git", "-C", str(root), *args], stderr=subprocess.PIPE)

    if not (root / "Cargo.toml").is_file():
        return set()
    try:
        pending = root / git("rev-parse", "--git-path", "MERGE_HEAD").decode().strip()
        parents = ("HEAD", "MERGE_HEAD") if pending.is_file() else ("HEAD^1", "HEAD^2")
        ancestor, = git("merge-base", "--all", *parents).decode().splitlines()
        if any(git("show", f"{ref}:{REASONS}").decode() != text
               for ref, text in zip((ancestor, *parents), inputs, strict=True)):
            return set()
        new, _, _ = platform_tests(root)
        old = new
        sources = ("*Cargo.toml", "*.rs")
        if git("diff", "--name-only", ancestor, "--", *sources):
            with TemporaryDirectory() as directory:
                with tarfile.open(fileobj=BytesIO(git("archive", ancestor, "--", *sources))) as archive:
                    archive.extractall(directory, filter="data")
                old, _, _ = platform_tests(Path(directory))
    except (OSError, subprocess.CalledProcessError, tarfile.TarError, ValueError):
        return set()
    present = {p: old[p][0] | new[p][0] for p in old.keys() & new.keys()}
    removed = {p: old[p][0] - new[p][0] for p in present}
    return judge_justifications(rows, {}, removed, present, old["linux"][0], new["linux"][0])[2]


def merge_text(path: str, base: str, ours: str, theirs: str) -> str:
    """Apply deletion precedence and return the validated list in key order."""
    inputs = base, ours, theirs
    rows = merge_rows(*(parse(path, "\n".join(dict.fromkeys(text.splitlines())), f"{side}:{path}")
                        for side, text in zip(("base", "ours", "theirs"), inputs)), path)
    before, left, right = (list(dict.fromkeys(comments(text))) for text in inputs)
    if left == before:
        header = right
    elif right == before or left == right:
        header = left
    else:
        header = [line for line in before if line in left and line in right]
        header += sorted((set(left) | set(right)) - set(before))
    result = render(header, rows)
    parse(path, result, f"merged:{path}")
    if path == REASONS and not base == ours == theirs:
        for key in landed_rows(rows, inputs):
            del rows[key]
        return render(header, rows)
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
