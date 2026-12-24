#!/usr/bin/env python3
"""Decide mechanically whether a change touches only Rust comments.

Usage: ``check_comment_only_change.py <base-ref> [head-ref]``

For every changed ``.rs`` file the two sides are reduced to a normal form that
drops comments, collapses code whitespace to single spaces, and keeps string,
raw-string and char literal bytes verbatim. The verdict is byte equality of
those normal forms, so the answer does not move with line numbers, indentation
or where a comment sat on its line. On a mismatch, the trusted base may be
formatted after stripping comments; only formatter-produced trailing commas
in plain enum record variants are accepted. Other code changes, literal
changes and file additions/deletions fail with the first divergent line.

Declared holes: whitespace outside literals is not compared, so a pure blank
line or indentation reflow also reads as comment-only (``cargo fmt --check``
covers that); CR/LF inside a multi-line literal is normalised to LF; and the
lexer is lexical, so it does not expand macros or read ``include!`` targets.

``binary_sha256`` equality is not a usable substitute: ``unwrap``/``expect``/
``panic!`` bake ``file:line`` into ``Location``, so deleting a comment line
always moves the binary.
"""

from __future__ import annotations

import argparse
import bisect
import re
import subprocess
import sys
from collections.abc import Iterable
from io import BytesIO
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

from rust_lex import COMMENT, SPACE, StripState, lex_segments, pairs, tokens  # noqa: E402

REPO_ROOT = Path(__file__).resolve().parent.parent
WORKING_TREE = "<working tree>"


class GitError(RuntimeError):
    pass


def git(*args: str, binary: bool = False, input_bytes: bytes | None = None) -> str | bytes:
    result = subprocess.run(
        ["git", "-C", str(REPO_ROOT), *args],
        check=False,
        capture_output=True,
        input=input_bytes,
    )
    if result.returncode != 0:
        raise GitError(
            f"git {' '.join(args)} failed: "
            f"{result.stderr.decode('utf-8', 'replace').strip()}"
        )
    return result.stdout if binary else result.stdout.decode("utf-8")


def normalize(text: str) -> tuple[str, list[int], list[int]]:
    """Return the comment-free normal form plus an offset -> source line map."""

    state = StripState()
    pieces: list[str] = []
    starts: list[int] = []
    lines: list[int] = []
    width = 0
    pending_space = False

    def emit(chunk: str, lineno: int) -> None:
        nonlocal width
        pieces.append(chunk)
        starts.append(width)
        lines.append(lineno)
        width += len(chunk)

    for lineno, line in enumerate(text.splitlines(), start=1):
        for kind, chunk in lex_segments(line, state):
            if kind in (COMMENT, SPACE):
                pending_space = True
                continue
            if pending_space and pieces:
                emit(" ", lineno)
            pending_space = False
            emit(chunk, lineno)
        if state.in_string or state.raw_hashes is not None:
            emit("\n", lineno)
            pending_space = False
        else:
            pending_space = True
    return "".join(pieces), starts, lines


def line_at(offset: int, starts: list[int], lines: list[int]) -> int:
    if not starts:
        return 0
    return lines[max(0, bisect.bisect_right(starts, offset) - 1)]


def source_line(text: str, lineno: int) -> str:
    rows = text.splitlines()
    if 1 <= lineno <= len(rows):
        return rows[lineno - 1].strip()
    return "<end of file>"


def first_divergence(base_text: str, head_text: str) -> tuple[int, int] | None:
    base_norm, base_starts, base_lines = normalize(base_text)
    head_norm, head_starts, head_lines = normalize(head_text)
    if base_norm == head_norm:
        return None
    limit = min(len(base_norm), len(head_norm))
    offset = limit
    for index in range(limit):
        if base_norm[index] != head_norm[index]:
            offset = index
            break
    return (
        line_at(offset, base_starts, base_lines),
        line_at(offset, head_starts, head_lines),
    )


def enum_field_ends(ts) -> set[int]:
    values = [t.value for t in ts]
    matched = pairs(ts)
    reverse = {end: start for start, end in matched.items()}
    ends, i = set(), 0
    while i < len(values):
        if values[i] == "enum" and values[i + 2:i + 3] == ["{"]:
            start = i - int(i > 0 and values[i - 1] == "pub")
            if start and values[start - 1] == "]":
                opening = reverse[start - 1]
                derives = "".join(values[opening + 1:start - 1])
                names = "Clone|Copy|Debug|PartialEq|Eq|Hash|PartialOrd|Ord|Default"
                if re.fullmatch(rf"derive\((?:{names})(?:,(?:{names}))*,?\)", derives):
                    start = opening - 1
            if not start or values[start - 1] in {";", "}"}:
                j, stop, candidates = i + 3, matched[i + 2], set()
                while j < stop and values[j].isidentifier():
                    k = j + 1
                    if values[k] in {"{", "("}:
                        end = matched[k]
                        if values[k] == "{" and not {"#", "!"}.intersection(values[k + 1:end]):
                            candidates.add(end)
                        k = end + 1
                    if k != stop and values[k] != ",":
                        break
                    j = k + int(k < stop)
                if j == stop:
                    ends.update(candidates)
        i = matched.get(i, i) + 1
    return ends


def rustfmt_equivalent(base_text: str, head_text: str) -> bool:
    try:
        state = StripState()
        stripped = "".join(re.sub(r"[^\r\n]", " ", part) if kind == COMMENT else part
                           for line in base_text.splitlines(keepends=True) for kind, part in lex_segments(line, state))
        original = tokens(base_text)
        allowed = enum_field_ends(original)
        if not allowed:
            return False
        formatted = subprocess.run(["rustfmt", "--edition", "2024", "--config", "skip_children=true"],
                                   cwd=REPO_ROOT, input=stripped, text=True, capture_output=True,
                                   check=True, timeout=30).stdout
        if first_divergence(formatted, head_text) is not None:
            return False
        tokens(head_text)
        rewritten = tokens(formatted)
        j, inserted = 0, set()
        for i, token in enumerate(original):
            if i in allowed and rewritten[j].value == ",":
                inserted.add(rewritten[j].start)
                j += 1
            if (token.kind, token.value) != (rewritten[j].kind, rewritten[j].value):
                return False
            j += 1
        without_commas = "".join(c for k, c in enumerate(formatted) if k not in inserted)
        return bool(inserted) and j == len(rewritten) and first_divergence(base_text, without_commas) is None
    except (OSError, ValueError, IndexError, KeyError, subprocess.SubprocessError):
        return False


def parse_name_status(payload: str) -> list[tuple[str, str, str]]:
    fields = [field for field in payload.split("\0") if field != ""]
    entries: list[tuple[str, str, str]] = []
    index = 0
    while index < len(fields):
        status = fields[index]
        index += 1
        if status[:1] in ("R", "C"):
            entries.append((status[:1], fields[index], fields[index + 1]))
            index += 2
        else:
            entries.append((status[:1], fields[index], fields[index]))
            index += 1
    return entries


def commit_diff(base: str, head: str) -> tuple[list[tuple[str, str, str]], dict[str, tuple[str, str]]]:
    payload = git("diff", "--raw", "--no-abbrev", "--find-renames", "-z", base, head, "--")
    fields = iter(payload.split("\0"))
    entries = []
    sides = {}
    for header in fields:
        if not header:
            break
        _, _, base_oid, head_oid, status = header.split()
        status = status[0]
        old_path = next(fields)
        new_path = next(fields) if status in ("R", "C") else old_path
        entries.append((status, old_path, new_path))
        if status not in ("A", "D", "R", "C") and new_path.endswith(".rs"):
            sides[new_path] = (base_oid, head_oid)
    return entries, sides


def decode_source(raw: bytes) -> str | None:
    try:
        return raw.decode("utf-8")
    except UnicodeDecodeError:
        return None


def read_blobs(oids: Iterable[str]) -> dict[str, str | None]:
    requested = dict.fromkeys(
        oid for oid in oids if re.fullmatch(r"(?:[0-9a-f]{40}|[0-9a-f]{64})", oid)
    )
    if not requested:
        return {}
    requests = "".join(f"{oid}\n" for oid in requested).encode("ascii")
    try:
        frames = BytesIO(git("cat-file", "--batch", binary=True, input_bytes=requests))
    except GitError:
        return {}

    blobs = {}
    for oid in requested:
        header = frames.readline()
        if not header.endswith(b"\n"):
            return {}
        fields = header.split()
        expected = oid.encode("ascii")
        if fields == [expected, b"missing"]:
            continue
        if len(fields) != 3 or fields[0] != expected or not fields[2].isdigit():
            return {}
        try:
            size = int(fields[2])
            raw = frames.read(size)
        except (ValueError, OverflowError):
            return {}
        if len(raw) != size or frames.read(1) != b"\n":
            return {}
        if fields[1] == b"blob":
            blobs[oid] = decode_source(raw)
    return blobs if not frames.read(1) else {}


def read_side(rev: str, path: str) -> str | None:
    if rev == WORKING_TREE:
        candidate = REPO_ROOT / path
        if not candidate.is_file():
            return None
        raw = candidate.read_bytes()
    else:
        try:
            raw = git("show", f"{rev}:{path}", binary=True)
        except GitError:
            return None
    return decode_source(raw)


def resolve_base(base_ref: str, head_ref: str) -> str:
    head = "HEAD" if head_ref == WORKING_TREE else head_ref
    return git("merge-base", base_ref, head).strip()


def check(base_ref: str, head_ref: str, allow_non_rust: bool) -> int:
    base = resolve_base(base_ref, head_ref)
    if head_ref == WORKING_TREE:
        entries = parse_name_status(git("diff", "--name-status", "--find-renames", "-z", base))
        # git diff omits untracked files. Treat them as additions, keeping
        # Git's ignore rules and NUL-delimited paths intact.
        entries.extend(
            ("A", path, path)
            for path in git("ls-files", "--others", "--exclude-standard", "-z").split("\0")
            if path
        )
    else:
        entries, sides = commit_diff(base, head_ref)
        blobs = read_blobs(oid for pair in sides.values() for oid in pair)

    rust = [entry for entry in entries if entry[2].endswith(".rs")]
    other = [entry for entry in entries if not entry[2].endswith(".rs")]
    failures: list[str] = []

    for status, old_path, new_path in rust:
        if status == "A":
            failures.append(f"{new_path}: added file (no base side to compare)")
            continue
        if status == "D":
            failures.append(f"{old_path}: deleted file (no head side to compare)")
            continue
        if status in ("R", "C"):
            failures.append(f"{old_path} -> {new_path}: renamed or copied, not a comment edit")
            continue
        if head_ref == WORKING_TREE:
            base_text = read_side(base, old_path)
            head_text = read_side(head_ref, new_path)
        else:
            base_oid, head_oid = sides[new_path]
            base_text, head_text = blobs.get(base_oid), blobs.get(head_oid)
        if base_text is None or head_text is None:
            failures.append(f"{new_path}: could not read both sides as UTF-8 text")
            continue
        divergence = first_divergence(base_text, head_text)
        if divergence is None or rustfmt_equivalent(base_text, head_text):
            continue
        base_line, head_line = divergence
        failures.append(
            f"{new_path}: code differs after comment removal\n"
            f"    base {base}:{base_line}: {source_line(base_text, base_line)}\n"
            f"    head {head_ref}:{head_line}: {source_line(head_text, head_line)}"
        )

    if other and not allow_non_rust:
        for status, _old, new_path in other:
            failures.append(f"{new_path}: non-Rust change ({status}); pass --allow-non-rust to ignore")

    print(f"base: {base_ref} -> {base}")
    print(f"head: {head_ref}")
    print(f"changed Rust files: {len(rust)}")
    if failures:
        print("")
        print(f"NOT a comment-only change ({len(failures)} finding(s)):")
        for failure in failures:
            print(f"  {failure}")
        return 1
    print("OK: every changed Rust file is byte-identical after comment and verified rustfmt trailing comma normalization")
    return 0


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("base_ref", help="base revision (merge-base is computed against it)")
    parser.add_argument("head_ref", nargs="?", default=WORKING_TREE, help="head revision (default: working tree)")
    parser.add_argument("--allow-non-rust", action="store_true", help="do not fail on changed non-Rust files")
    args = parser.parse_args(argv)
    try:
        return check(args.base_ref, args.head_ref, args.allow_non_rust)
    except GitError as error:
        print(f"ERROR: {error}", file=sys.stderr)
        return 2


if __name__ == "__main__":
    raise SystemExit(main())
