#!/usr/bin/env python3
"""Reject unprotected Rust and TypeScript comments on added diff lines."""

from __future__ import annotations

import argparse
from collections import Counter
import os
import re
import sys

if __package__:
    from .check_comment_only_change import GitError, WORKING_TREE, git, parse_name_status, read_side, resolve_base
    from .strip_comments import ParseError, comment_lines, load_markers, removable_comments
else:
    from check_comment_only_change import GitError, WORKING_TREE, git, parse_name_status, read_side, resolve_base
    from strip_comments import ParseError, comment_lines, load_markers, removable_comments

BASE_REF_ENV = "AGENTDESK_NEW_FILE_COMMENT_RATIO_BASE_REF"
SUFFIXES = (".rs", ".ts", ".tsx")
HUNK = re.compile(r"^@@ -(\d+)(?:,(\d+))? \+(\d+)(?:,(\d+))? @@", re.MULTILINE)


def default_base_ref() -> str:
    configured = os.environ.get(BASE_REF_ENV)
    if configured:
        return configured
    github_base = os.environ.get("GITHUB_BASE_REF")
    if github_base:
        return f"origin/{github_base}"
    try:
        git("rev-parse", "--verify", "origin/main")
    except GitError:
        return "main"
    return "origin/main"


def hunk_lines(start: str, count: str) -> range:
    return range(int(start), int(start) + int(count or "1"))


def check(base_ref: str, head_ref: str) -> int:
    base = resolve_base(base_ref, head_ref)
    diff = ["--find-renames", base]
    if head_ref != WORKING_TREE:
        diff.append(head_ref)
    entries = parse_name_status(git("diff", "--name-status", "-z", *diff))
    if head_ref == WORKING_TREE:
        entries.extend(
            ("A", path, path)
            for path in git("ls-files", "--others", "--exclude-standard", "-z").split("\0")
            if path
        )
    markers = load_markers()
    findings = []
    for status, old_path, path in entries:
        if status == "D" or not path.endswith(SUFFIXES):
            continue
        text = read_side(head_ref, path)
        if text is None:
            raise GitError(f"{path}: could not read head as UTF-8 text")
        comments = list(comment_lines(text, list(removable_comments(text, path, markers))))
        if not comments:
            continue
        if status == "A" or not old_path.endswith(SUFFIXES):
            findings.extend((path, line) for line, _ in comments)
            continue
        paths = [path] if old_path == path else [old_path, path]
        patch = git("--literal-pathspecs", "diff", "--no-ext-diff", "--no-textconv", "--text",
                    "--no-color", "--unified=0", "--inter-hunk-context=0", *diff, "--", *paths)
        hunks = HUNK.findall(patch)
        if not hunks:
            continue
        old = read_side(base, old_path)
        if old is None:
            raise GitError(f"{old_path}: could not read base as UTF-8 text")
        old_comments = list(comment_lines(old, list(removable_comments(old, old_path, markers))))
        for old_start, old_count, new_start, new_count in hunks:
            deleted = hunk_lines(old_start, old_count)
            added = hunk_lines(new_start, new_count)
            previous = Counter(value for line, value in old_comments if line in deleted)
            for line, value in comments:
                if line not in added:
                    continue
                if previous[value]:
                    previous[value] -= 1
                else:
                    findings.append((path, line))

    for path, line in sorted(set(findings)):
        print(f"{path}:{line}: new comment")
    if findings:
        print(f"FAIL: {len(set(findings))} added lines contain unprotected comments")
        return 1
    print("OK: zero unprotected comments on added lines")
    return 0


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--base-ref", help=f"base revision (default: ${BASE_REF_ENV}, $GITHUB_BASE_REF, origin/main)")
    parser.add_argument("--head-ref", default=WORKING_TREE, help="head revision (default: working tree)")
    args = parser.parse_args(argv)
    try:
        return check(args.base_ref or default_base_ref(), args.head_ref)
    except (GitError, OSError, ParseError, ValueError) as error:
        print(f"ERROR: {error}", file=sys.stderr)
        return 2


if __name__ == "__main__":
    raise SystemExit(main())
