"""Shared helpers for maintainability audit checks.

Stdlib-only. No third-party dependencies.
"""

from __future__ import annotations

import re
from contextlib import contextmanager
from hashlib import sha256
from dataclasses import dataclass, field
from pathlib import Path
from typing import Callable, Iterable, Iterator, TypeVar

REPO_ROOT = Path(__file__).resolve().parent.parent.parent
SRC_ROOT = REPO_ROOT / "src"

TEST_FILE_NAMES = {"integration_tests.rs", "tests.rs"}
USE_TREE = re.compile(r"\b(?P<public>pub(?:\s*\([^)]*\))?\s+)?use\s+(?P<tree>[^;]+);")
USE_TOKEN = re.compile(r"\$crate|(?:r#)?[A-Za-z_]\w*|::|[{},*]")

_T = TypeVar("_T")
_RUN_CACHE: dict[tuple, object] | None = None


@contextmanager
def run_cache() -> Iterator[None]:
    """Share whole-tree scans between checks for one harness run.

    The tree must not change inside the block; outside it every call recomputes.
    """

    global _RUN_CACHE
    previous, _RUN_CACHE = _RUN_CACHE, {}
    try:
        yield
    finally:
        _RUN_CACHE = previous


def run_cached(name: str, compute: Callable[[], _T], *key: object) -> _T:
    """Memoize ``compute`` inside :func:`run_cache`; failures are not cached.

    The key includes the scanned roots so a re-pointed REPO_ROOT never reuses a scan.
    Cached values are shared, so callers must store immutable data or hand out copies.
    """

    if _RUN_CACHE is None:
        return compute()
    full_key = (name, REPO_ROOT, SRC_ROOT, *key)
    if full_key not in _RUN_CACHE:
        _RUN_CACHE[full_key] = compute()
    return _RUN_CACHE[full_key]  # type: ignore[return-value]


@dataclass(frozen=True)
class Finding:
    """A single audit hit.

    ``severity`` is one of: ``info``, ``warn``, ``error``. Hard-gated checks
    fail ``scripts/audit_maintainability.py --check`` when a finding is not
    covered by the current baseline.
    """

    rule: str
    severity: str
    file: str
    line: int | None
    message: str
    extra: dict[str, object] = field(default_factory=dict)


def is_test_rs(path: Path) -> bool:
    name = path.name
    return name.endswith("_tests.rs") or name in TEST_FILE_NAMES


def production_rust_files() -> list[Path]:
    return [p for p in _sorted_rust_files() if not is_test_rs(p)]


def all_rust_files() -> list[Path]:
    return list(_sorted_rust_files())


def _sorted_rust_files() -> tuple[Path, ...]:
    return run_cached("rust_files", _walk_rust_files)


def _walk_rust_files() -> tuple[Path, ...]:
    if not SRC_ROOT.is_dir():
        return ()
    return tuple(sorted(p for p in SRC_ROOT.rglob("*.rs") if p.is_file()))


def rel_posix(path: Path) -> str:
    try:
        return path.relative_to(REPO_ROOT).as_posix()
    except ValueError:
        return path.as_posix()


def read_text(path: Path) -> str:
    try:
        return path.read_text(encoding="utf-8")
    except (OSError, UnicodeDecodeError):
        return ""


def line_of(text: str, offset: int) -> int:
    return text.count("\n", 0, offset) + 1


def stable_finding_key(rule: str, file: str, context: str) -> str:
    """Return a line-independent allowlist key for a finding context."""

    normalized = " ".join(context.split())
    digest = sha256(normalized.encode("utf-8")).hexdigest()[:16]
    return f"{file}#{rule}:{digest}"


def is_allowlisted(
    allowlist: set[str],
    file: str,
    line: int | None = None,
    stable_key: str | None = None,
) -> bool:
    """Return true when a finding is covered by a path, line, or stable key."""

    if file in allowlist:
        return True
    if stable_key is not None and stable_key in allowlist:
        return True
    return line is not None and f"{file}:{line}" in allowlist


# Strip ``// ...`` line comments and ``/* ... */`` block comments. Cheap
# heuristic — does not understand strings/raw-strings — but adequate for the
# pattern checks used here.
_LINE_COMMENT = re.compile(r"//[^\n]*")
_BLOCK_COMMENT = re.compile(r"/\*.*?\*/", re.DOTALL)


def strip_rust_comments(text: str) -> str:
    text = _BLOCK_COMMENT.sub(lambda m: "\n" * m.group(0).count("\n"), text)
    text = _LINE_COMMENT.sub("", text)
    return text


def _use_paths(text: str, start: int, end: int) -> Iterable[list[tuple[str, int]]]:
    """Read source paths, carrying group prefixes and skipping alias names."""
    tokens = list(USE_TOKEN.finditer(text, start, end))
    index = 0

    def group(prefix: list[tuple[str, int]]) -> Iterable[list[tuple[str, int]]]:
        nonlocal index
        while index < len(tokens) and tokens[index][0] != "}":
            path = list(prefix)
            while index < len(tokens) and tokens[index][0] not in {"{", "}", ",", "as"}:
                token = tokens[index]
                if token[0] != "::":
                    path.append((token[0].removeprefix("r#"), token.start()))
                index += 1
            if index < len(tokens) and tokens[index][0] == "{":
                index += 1
                yield from group(path)
            else:
                yield path
                if index < len(tokens) and tokens[index][0] == "as":
                    index += 2
            if index < len(tokens) and tokens[index][0] == ",":
                index += 1
        if index < len(tokens):
            index += 1

    yield from group([])
