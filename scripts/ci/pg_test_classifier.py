#!/usr/bin/env python3
"""Classify which library tests need PostgreSQL, from source alone; nothing here runs cargo.

The single source of PG classification: native-OS runs plan only its non-PG tests, and Script checks
fail when part of the tree cannot be analysed.

  classify  PG test IDs with their files, minus the exemptions below; with --list also the non-PG IDs
            of an unfiltered nextest list, which native-OS runs execute without a PG service
"""

from __future__ import annotations

import argparse
import bisect
from dataclasses import dataclass
from functools import lru_cache
import json
import os
from pathlib import Path
import posixpath
import re
import sys
from typing import Iterable

sys.path.insert(0, str(Path(__file__).resolve().parent))
import rust_test_sources  # noqa: E402

# Classifier false positives: exact test ID -> reason. An entry the classifier no longer reports is stale.
EXEMPT = {
    "services::discord::dl_turn_bridge_unix_test_host::resume_pin_tests::c1_actual_postlude_resume_pin_runtime_proof":
        "#5707: passes response=None; the shared fixture never creates or connects PostgreSQL",
    "server::worker_registry::leader_takeover_tests::worker_profile_starts_local_workers_without_spawning_leader_waiters":
        "the lazy pool is never queried; leader workers are rejected and only the DB-free WsBatchFlusher starts",
}
# Findings that mean part of the tree was not analysed; omitted scope must not read as non-PG.
UNANALYZABLE = frozenset({
    "unresolved-external-test-module", "pg-reach-depth-exhausted", "test-not-in-inventory", "unresolved-self-exec",
    "unloaded-workspace-crate", "unresolved-test-support-item",
})


_RAW_STRING_OPEN = re.compile(r'(?:r|br)(#*)"')


_CHAR_LITERAL = re.compile(r"'(?:\\.|[^'\\])'")


class StripState:
    """Cross-line state for Rust comments and string literals."""

    __slots__ = ("block_depth", "in_string", "raw_hashes")

    def __init__(self) -> None:
        self.block_depth = 0
        self.in_string = False
        self.raw_hashes: int | None = None


def strip_rust(source: str) -> str:
    """Blank Rust strings/comments while preserving offsets and newlines."""
    state = StripState()
    out: list[str] = []
    i = 0
    while i < len(source):
        if state.block_depth:
            if source.startswith("/*", i):
                state.block_depth += 1
                out.extend("  ")
                i += 2
            elif source.startswith("*/", i):
                state.block_depth -= 1
                out.extend("  ")
                i += 2
            else:
                out.append("\n" if source[i] == "\n" else " ")
                i += 1
            continue
        if state.raw_hashes is not None:
            closer = '"' + "#" * state.raw_hashes
            if source.startswith(closer, i):
                state.raw_hashes = None
                out.extend(" " * len(closer))
                i += len(closer)
            else:
                out.append("\n" if source[i] == "\n" else " ")
                i += 1
            continue
        if state.in_string:
            if source[i] == "\\" and i + 1 < len(source):
                out.extend(" \n" if source[i + 1] == "\n" else "  ")
                i += 2
            else:
                if source[i] == '"':
                    state.in_string = False
                out.append("\n" if source[i] == "\n" else " ")
                i += 1
            continue

        if source.startswith("//", i):
            end = source.find("\n", i)
            if end < 0:
                out.extend(" " * (len(source) - i))
                break
            out.extend(" " * (end - i))
            i = end
            continue
        if source.startswith("/*", i):
            state.block_depth = 1
            out.extend("  ")
            i += 2
            continue
        raw = _RAW_STRING_OPEN.match(source, i)
        if raw:
            state.raw_hashes = len(raw.group(1))
            out.extend(" " * (raw.end() - i))
            i = raw.end()
            continue
        if source[i] == '"' or source.startswith('b"', i):
            width = 2 if source[i] == "b" else 1
            state.in_string = True
            out.extend(" " * width)
            i += width
            continue
        if source[i] == "'":
            char = _CHAR_LITERAL.match(source, i)
            if char:
                out.extend(" " * (char.end() - i))
                i = char.end()
                continue
        out.append(source[i])
        i += 1
    return "".join(out)


SEEDS = (
    "TestPostgresDb", "DispatchPostgresTestDb", "PgRecoveryTestDatabase",
    "PgPool", "connect_and_migrate", "create_test_database",
    "connect_test_pool", "PostgresTestLifecycleGuard", "lock_test_lifecycle",
)


CONNECT_SEEDS = tuple(seed for seed in SEEDS if seed != "PgPool")


def _seed_pattern(seed: str) -> re.Pattern[str]:
    """Match exact type seeds and supported function-name suffix variants."""
    suffix = r"[A-Za-z0-9_]*" if seed in {
        "connect_and_migrate",
        "connect_test_pool",
        "lock_test_lifecycle",
    } else ""
    return re.compile(rf"\b{re.escape(seed)}{suffix}\b")


SEED_PATTERNS = tuple(_seed_pattern(seed) for seed in SEEDS)


CONNECT_SEED_PATTERNS = tuple(_seed_pattern(seed) for seed in CONNECT_SEEDS)


PG_REACH_MAX_DEPTH = 16


@dataclass(frozen=True)
class PgInventory:
    tests: dict[str, str]

    @property
    def files(self) -> set[str]:
        return set(self.tests.values())

    @property
    def modules(self) -> set[str]:
        return {name.rpartition("::")[0] for name in self.tests}


@dataclass(frozen=True)
class Finding:
    kind: str
    source: str
    detail: str


@dataclass(frozen=True)
class ModuleRange:
    start: int
    end: int
    name: str
    is_test: bool


_ATTR_MOD = re.compile(
    r"(?P<attrs>(?:#\s*\[[^\]]*\]\s*)+)"
    r"(?:(?:pub(?:\s*\([^)]*\))?)\s+)?"
    r"mod\s+(?P<name>[A-Za-z_][A-Za-z0-9_]*)\s*(?P<term>[{;])",
    re.MULTILINE,
)


_MOD = re.compile(r"\bmod\s+(?P<name>[A-Za-z_][A-Za-z0-9_]*)\s*(?P<term>[{;])")


_CFG_TEST = re.compile(r"#\s*\[\s*cfg\s*\([^\]]*\btest\b[^\]]*\)\s*\]")


_PATH_ATTR = re.compile(r'#\s*\[\s*path\s*=\s*"(?P<path>[^"]+)"\s*\]')


_ATTR_FN = re.compile(
    r"(?P<attrs>(?:#\s*\[[^\]]*\]\s*)+)"
    r"(?:(?:pub(?:\s*\([^)]*\))?)\s+)?"
    r"(?:async\s+)?(?:unsafe\s+)?fn\s+(?P<name>[A-Za-z_][A-Za-z0-9_]*)",
    re.MULTILINE,
)


_TEST_ATTR = re.compile(
    r"#\s*\[\s*(?:(?:tokio|async_std|actix_rt)::)?test\b(?:\([^\]]*\))?\s*\]"
)


_STRUCT = re.compile(r"\bstruct\s+([A-Za-z_][A-Za-z0-9_]*)\b")


_IMPL = re.compile(r"\bimpl(?:\s*<[^>{}]*>)?\s+(?:[^{}]*?\s+for\s+)?([A-Za-z_][A-Za-z0-9_]*)\b[^{};]*\{")


_FN = re.compile(r"\b(?:async\s+)?(?:unsafe\s+)?fn\s+(?P<name>[A-Za-z_][A-Za-z0-9_]*)")


_CALL = re.compile(
    r"(?<![.:])\b(?P<path>[A-Za-z_][A-Za-z0-9_]*(?:::[A-Za-z_][A-Za-z0-9_]*)*)\s*!?\s*\("
)


_UFCS_CALL = re.compile(
    r"<\s*(?P<type>[A-Za-z_][A-Za-z0-9_]*(?:::[A-Za-z_][A-Za-z0-9_]*)*)"
    r"\s+as\s+[A-Za-z_][A-Za-z0-9_]*(?:::[A-Za-z_][A-Za-z0-9_]*)*\s*>"
    r"\s*::\s*(?P<method>[A-Za-z_][A-Za-z0-9_]*)\s*\("
)


_BARE_REFERENCE = re.compile(
    r"(?<![.:])\b(?P<name>[A-Za-z_][A-Za-z0-9_]*)\b(?!\s*::)"
)


_USE = re.compile(r"\buse\s+(?P<path>[^;]+);")


_CONST = re.compile(r"\b(?:const|static)\s+(?:mut\s+)?(?P<name>[A-Za-z_][A-Za-z0-9_]*)\s*:")


# An item-level macro invocation: the items it makes are invisible to this classifier.
_ITEM_MACRO = re.compile(r"(?<![\w:!#])[A-Za-z_][A-Za-z0-9_]*(?:::[A-Za-z_][A-Za-z0-9_]*)*\s*!\s*[({\[]")


# Keywords the call pattern can match before a parenthesis (`for (a, b) in`, `match (x, y)`).
_KEYWORDS = frozenset({"as", "async", "await", "fn", "for", "if", "impl", "in", "let", "loop", "match", "move",
                       "mut", "ref", "return", "unsafe", "where", "while", "yield", "dyn", "box", "else"})


# Items that never reach PG but must resolve, so a test-support path naming one is not unanalysable.
_TYPE_ITEM = re.compile(r"\b(?:enum|trait|type|union|macro_rules\s*!)\s*(?P<name>[A-Za-z_][A-Za-z0-9_]*)")


# A test that re-runs the test binary with `--exact` runs the tests it names there, so their PG need is its own.
_SELF_EXEC = re.compile(r"\bcurrent_exe\b")


_STRING_LITERAL = re.compile(r'"((?:\\.|[^"\\])*)"')


_ID_PATH = re.compile(r"[A-Za-z_][A-Za-z0-9_]*(?:::[A-Za-z_][A-Za-z0-9_]*)*")


# libtest names each test thread after its test, so a child named by the current thread is the test itself.
_OWN_THREAD = re.compile(r"\bthread::current\s*\(\s*\)")


@lru_cache(maxsize=128)
def _matching_brace_cached(clean: str, opening: int) -> int:
    depth = 0
    for index in range(opening, len(clean)):
        if clean[index] == "{":
            depth += 1
        elif clean[index] == "}":
            depth -= 1
            if depth == 0:
                return index
    raise ValueError(f"unclosed brace at byte {opening}")


def _matching_brace(clean: str, opening: int, counter: list[int] | None = None) -> int:
    """Return a brace boundary while caching repeated ownership lookups."""
    if counter is not None:
        counter[0] += 1
    return _matching_brace_cached(clean, opening)


def _opening_brace(clean: str, start: int) -> int | None:
    brace = clean.find("{", start)
    semicolon = clean.find(";", start)
    if brace < 0 or (semicolon >= 0 and semicolon < brace):
        return None
    return brace


def _function_body_opening(clean: str, start: int) -> int | None:
    """Find a function body brace without mistaking const-generic braces for it."""
    angle_depth = 0
    paren_depth = 0
    bracket_depth = 0
    index = start
    while index < len(clean):
        char = clean[index]
        if char == "<":
            angle_depth += 1
        elif char == ">" and angle_depth:
            angle_depth -= 1
        elif char == "(" and angle_depth == 0:
            paren_depth += 1
        elif char == ")" and paren_depth:
            paren_depth -= 1
        elif char == "[" and angle_depth == 0 and paren_depth == 0:
            bracket_depth += 1
        elif char == "]" and bracket_depth:
            bracket_depth -= 1
        elif char == ";" and angle_depth == 0 and paren_depth == 0 and bracket_depth == 0:
            return None
        elif char == "{" and angle_depth == 0 and paren_depth == 0 and bracket_depth == 0:
            return index
        index += 1
    return None


def _edge_boundary(clean: str, opening: int, counter: list[int] | None = None) -> str:
    """Return exactly one caller body, excluding adjacent functions/items."""
    return clean[opening:_matching_brace(clean, opening, counter) + 1]


def _mask_nested_items(
    body: str, counter: list[int] | None = None
) -> str:
    """Blank block-local functions/impls so their seeds do not taint a test; a fn keeps `fn name` so a call to
    it still reads as bound."""
    spans: list[tuple[int, int]] = []
    for pattern in (_FN, _IMPL):
        for match in pattern.finditer(body):
            opening = match.end() - 1 if pattern is _IMPL else _function_body_opening(body, match.end())
            if opening is None:
                continue
            spans.append((match.start() if pattern is _IMPL else match.end(), _matching_brace(body, opening, counter) + 1))
    masked = list(body)
    for start, end in spans:
        masked[start:end] = ("\n" if char == "\n" else " " for char in masked[start:end])
    return "".join(masked)


def _impl_method_bodies(body: str, counter: list[int] | None = None) -> list[str]:
    """Collect method bodies, retaining calls but masking block-local items."""
    methods: list[str] = []
    end = 0
    for match in _FN.finditer(body):
        if match.start() < end:
            continue
        opening = _function_body_opening(body, match.end())
        if opening is None:
            continue
        end = _matching_brace(body, opening, counter) + 1
        methods.append(_mask_nested_items(body[opening:end], counter))
    return methods


def _argument_spans(clean: str, opening: int) -> list[tuple[int, int]]:
    """Split delimited arguments without splitting nested expressions."""
    closers = {"(": ")", "[": "]", "{": "}"}
    stack, spans, start = [closers[clean[opening]]], [], opening + 1
    for offset in range(start, len(clean)):
        char = clean[offset]
        if char in closers:
            stack.append(closers[char])
        elif char == stack[-1]:
            stack.pop()
            if not stack:
                return [*spans, (start, offset)]
        elif char == "," and len(stack) == 1:
            spans.append((start, offset))
            start = offset + 1
    return []


def _parameters(clean: str, start: int, body: int) -> tuple[str | None, ...]:
    depth = 0
    for offset in range(start, body):
        char = clean[offset]
        if char == "<":
            depth += 1
        elif char == ">" and depth:
            depth -= 1
        elif char == "(" and not depth:
            params = []
            for left, right in _argument_spans(clean, offset):
                if clean[left:right].strip():
                    name = re.match(r"\s*(?:mut\s+)?([A-Za-z_][A-Za-z0-9_]*)\s*:", clean[left:right])
                    params.append(name[1] if name else None)
            return tuple(params)
    return ()


def _exact_targets(clean: str, raw: str) -> list[tuple[str, int]]:
    targets = []
    for call in re.finditer(r"\.\s*args\s*\(\s*\[", clean):
        args = _argument_spans(clean, call.end() - 1)
        for index, (left, right) in enumerate(args):
            if raw[left:right].strip() != '"--exact"':
                continue
            candidates = [i for i in (index + 1, index - 1) if 0 <= i < len(args)]
            target = next((args[i] for i in candidates if not raw[slice(*args[i])].strip().startswith('"--')), None)
            targets.append((raw[slice(*target)], left) if target else ("", left))
    return targets


def _transitive_closure(
    referenced: set[tuple[tuple[str, ...], str, str]],
    seeded: set[tuple[tuple[str, ...], str, str]],
    edges: dict[
        tuple[tuple[str, ...], str, str],
        set[tuple[tuple[str, ...], str, str]],
    ],
    max_depth: int = PG_REACH_MAX_DEPTH,
) -> bool | None:
    """Whether a module-scoped helper reaches a PG seed within ``max_depth``.

    ``None`` means call paths were left unexplored at the depth limit, which
    is not evidence that the test needs no PG."""
    frontier = set(referenced)
    seen: set[tuple[tuple[str, ...], str, str]] = set()
    for _depth in range(max_depth):
        if frontier & seeded:
            return True
        seen.update(frontier)
        frontier = {
            target
            for caller in frontier
            for target in edges.get(caller, set())
            if target not in seen
        }
    if frontier & seeded:
        return True
    return None if frontier else False


def _module_ranges(
    source: str, clean: str, counter: list[int] | None = None
) -> list[ModuleRange]:
    attrs = {match.start("name"): match.group("attrs") for match in _ATTR_MOD.finditer(clean)}
    ranges: list[ModuleRange] = []
    for match in _MOD.finditer(clean):
        if match.group("term") != "{":
            continue
        opening = match.end() - 1
        ranges.append(ModuleRange(
            opening, _matching_brace(clean, opening, counter), match.group("name"),
            bool(_CFG_TEST.search(attrs.get(match.start("name"), ""))),
        ))
    return ranges


def _scope_at(offset: int, ranges: Iterable[ModuleRange]) -> tuple[str, ...]:
    containing = [item for item in ranges if item.start < offset < item.end]
    return tuple(item.name for item in sorted(containing, key=lambda item: item.start))


def _inside_test_region(offset: int, ranges: Iterable[ModuleRange], external: bool) -> bool:
    return external or any(item.is_test and item.start < offset < item.end for item in ranges)


def _module_level(clean: str, ranges: list[ModuleRange]):
    """Predicate: an offset sits directly in a module (or an item macro there), not in a fn, impl, trait or block."""
    opens = [match.start() for match in re.finditer(r"\{", clean)]
    closes = [match.start() for match in re.finditer(r"\}", clean)]
    macros = [(match.end() - 1, _matching_brace(clean, match.end() - 1)) for match in re.finditer(r"!\s*\{", clean)]

    def module_level(offset: int) -> bool:
        depth = bisect.bisect(opens, offset) - bisect.bisect(closes, offset)
        return depth - sum(start < offset < end for start, end in macros) == len(_scope_at(offset, ranges))
    return module_level


def _in_scope(clean: str, start: int, offset: int, stops: str = "") -> bool:
    """Whether ``offset`` is reached from ``start`` without leaving the enclosing group or crossing a stop at depth 0."""
    depth = 0
    for char in clean[start:offset]:
        if char in "([{":
            depth += 1
        elif char in ")]}":
            depth -= 1
            if depth < 0:
                return False
        elif depth == 0 and char in stops:
            return False
    return True


def _block_holds(clean: str, offset: int, later: int) -> bool:
    """Whether the block holding ``later`` also holds the earlier ``offset``."""
    depth = lowest = 0
    for char in clean[offset:later]:
        depth += (char in "([{") - (char in ")]}")
        lowest = min(lowest, depth)
    return depth == lowest


def _scan_to(clean: str, start: int, stops: str) -> int:
    """Offset of the first stop at depth 0 from ``start``, or the end."""
    depth = 0
    for index in range(start, len(clean)):
        char = clean[index]
        if char in stops and depth == 0:
            return index
        if char in "([{":
            depth += 1
        elif char in ")]}":
            depth -= 1
            if depth < 0:
                return index
    return len(clean)


_IN = re.compile(r"\bin\b")


_BLOCK_EXPRESSION = re.compile(r"\b(?:match|if|else|loop|while|for|unsafe|async|move|const)\b")


def _body_brace(clean: str, start: int) -> int | None:
    """The `{` opening an `if let`/`while let`/`for` body whose scrutinee starts at ``start``, or None when the
    first brace at depth 0 might still belong to the scrutinee (a block, `match`, closure or operator)."""
    brace = _scan_to(clean, start, "{")
    scrutinee = clean[start:brace].strip()
    if brace >= len(clean) or clean[brace] != "{" or not scrutinee or _BLOCK_EXPRESSION.search(scrutinee) \
            or not (scrutinee[-1].isalnum() or scrutinee[-1] in "_)]?"):
        return None
    return brace


_BINDER = re.compile(r"\b(?P<kw>(?:if|while)\s+let|let|for)\b|(?P<closure>(?:^|[=(,{;]|\bmove|\breturn)\s*\|)|=>")


_ATTRIBUTE = re.compile(r"#!?\s*\[")


def _in_attribute(clean: str, offset: int) -> bool:
    """Whether ``offset`` is inside a `#[…]` / `#![…]` attribute."""
    start = max((match.end() for match in _ATTRIBUTE.finditer(clean, 0, offset)), default=None)
    return start is not None and _in_scope(clean, start, offset)


def _bound_at(clean: str, name: str, offset: int) -> bool:
    """Whether a pattern binds ``name`` with a scope covering ``offset``: `let`, `if/while let`, `for`, a
    closure parameter, or a match arm. A name in the binding's own initializer is not bound by it."""
    named = re.compile(rf"(?<![.:\w]){re.escape(name)}\b(?!\s*(?:\(|::|!|\{{))")
    for item in re.finditer(rf"\bfn\s+{re.escape(name)}\b", clean):
        # A block-local fn is visible in its whole block, before or after its declaration.
        if item.start() < offset and _in_scope(clean, item.start(), offset):
            return True
        if item.start() > offset and _block_holds(clean, offset, item.start()):
            return True
    for match in _BINDER.finditer(clean, 0, offset):
        if match.group("kw"):
            keyword = match.group("kw")
            if keyword == "for":
                end = _IN.search(clean, match.end(), offset)
                if not end:
                    continue
                pattern, block = clean[match.end():end.start()], _body_brace(clean, end.end())
            else:
                equals = _scan_to(clean, match.end(), "=;")
                pattern = clean[match.end():equals]
                block = equals if clean[equals:equals + 1] == ";" else _scan_to(clean, equals + 1, ";") \
                    if keyword == "let" else _body_brace(clean, equals + 1)
            if block is not None and named.search(pattern) and block < offset and _in_scope(clean, block + 1, offset):
                return True
        elif match.group("closure"):
            end = clean.find("|", match.end(), offset)
            if end >= 0 and named.search(clean[match.end():end]) and _in_scope(clean, end + 1, offset, ",;"):
                return True
        else:
            arm = max(clean.rfind(",", 0, match.start()), clean.rfind("{", 0, match.start()))
            if named.search(clean[arm + 1:match.start()]) and _in_scope(clean, match.end(), offset, ","):
                return True
    return False


def _external_test_files(repo_root: Path, inventory: rust_test_sources.Inventory,
                         counter: list[int] | None = None, findings: list[Finding] | None = None) -> set[Path]:
    declarations: dict[Path, list[tuple[Path | None, bool, Finding]]] = {}
    targets: set[Path] = set()
    for path in sorted(inventory.modules):
        source = path.read_text("utf-8")
        clean = strip_rust(source)
        ranges = _module_ranges(source, clean, counter)
        attributes = {match.start("name"): match for match in _ATTR_MOD.finditer(clean)}
        children = declarations.setdefault(path.resolve(), [])
        directories = inventory.module_dirs.get(path.resolve(), {
            rust_test_sources.module_directory(path, crate_root=path.name in {"lib.rs", "main.rs"}),
        })
        for match in _MOD.finditer(clean):
            if match.group("term") != ";":
                continue
            attributed = attributes.get(match.start("name"))
            attrs = attributed.group("attrs") if attributed else ""
            is_test = bool(_CFG_TEST.search(attrs)) or _inside_test_region(match.start(), ranges, False)
            path_attr = re.search(r"#\s*\[\s*path\s*=", attrs)
            redirect = _PATH_ATTR.match(source, attributed.start("attrs") + path_attr.start(), attributed.end("attrs")) if path_attr else None
            parents = _scope_at(match.start(), ranges)
            location = attributed.start() if attributed else match.start()
            line = source.count("\n", 0, location) + 1
            for directory in sorted(directories):
                base = directory.joinpath(*parents)
                if redirect:
                    candidates = ((base if parents else path.parent) / redirect.group("path"),)
                else:
                    name = match.group("name")
                    candidates = (base / f"{name}.rs", base / name / "mod.rs")
                target = next((candidate.resolve() for candidate in candidates if candidate.is_file()), None)
                if target and not target.is_relative_to(repo_root):
                    target = None
                tried = ", ".join(Path(os.path.relpath(candidate, repo_root)).as_posix() for candidate in candidates)
                finding = Finding("unresolved-external-test-module", f"{path.relative_to(repo_root).as_posix()}:{line}", f"mod {match.group('name')}; did not resolve inside repository; tried: {tried}")
                children.append((target, is_test, finding))
                if is_test:
                    if target:
                        targets.add(target)
                    elif findings is not None:
                        findings.append(finding)
    pending = list(targets)
    while pending:
        for target, is_test, finding in declarations.get(pending.pop(), []):
            if target and target not in targets:
                targets.add(target)
                pending.append(target)
            elif target is None and not is_test and findings is not None:
                findings.append(finding)
    return targets


def _use_tree_entries(raw: str) -> list[str]:
    """Flatten a `use` tree into `path` / `path as alias` entries; nested groups and `self` included."""
    text = raw.strip()
    opening = text.find("{")
    if opening < 0 or not text.endswith("}"):
        return [text]
    prefix = text[:opening].strip()
    if prefix and not prefix.endswith("::"):
        return [text]
    prefix = prefix[:-2].strip()
    items, depth, start = [], 0, opening + 1
    for index in range(opening + 1, len(text) - 1):
        depth += {"{": 1, "}": -1}.get(text[index], 0)
        if depth < 0:
            return [text]
        if text[index] == "," and depth == 0:
            items.append(text[start:index])
            start = index + 1
    if depth:
        return [text]
    items.append(text[start:len(text) - 1])
    entries = []
    for item in filter(None, (item.strip() for item in items)):
        for entry in _use_tree_entries(item):
            path, separator, alias = entry.partition(" as ")
            path = path.strip()
            full = prefix if path == "self" else f"{prefix}::{path}" if prefix else path
            entries.append(f"{full} as {alias.strip()}" if separator else full)
    return entries


def workspace_dependencies(
    repo_root: Path, binary: str, libraries: dict[str, tuple[Path, rust_test_sources.Inventory]]
) -> dict[str, rust_test_sources.Inventory]:
    """Crate name -> inventory of every workspace library ``binary`` can name, re-exports followed transitively.

    The name is the Cargo dependency key as Rust code names it (`-` read as `_` before keys are compared);
    the package name only links the inventory."""
    names = {}
    for manifest, cargo in rust_test_sources.workspace_packages(repo_root.resolve()):
        tables = [cargo, *cargo.get("target", {}).values()]
        names[cargo.get("package", {}).get("name", "agentdesk")] = {
            (key.replace("-", "_"), dep.get("package", key)) for table in tables
            for kind in ("dependencies", "dev-dependencies")
            for key, dep in table.get(kind, {}).items() if isinstance(dep, dict) and "path" in dep}
    seen, pending = {}, [*names.get(binary, ())]
    while pending:
        key, name = pending.pop()
        if key in seen and seen[key] != name:
            raise ValueError(f"dependency key {key} names both {seen[key]} and {name}; crate-local aliases are not modelled")
        if name in libraries and name != binary and key not in seen:
            seen[key] = name
            pending.extend(names.get(name, ()))
    return {key: libraries[name][1] for key, name in sorted(seen.items())}


def discover_pg_inventory(
    repo_root: Path, findings: list[Finding] | None = None, *, inventory: rust_test_sources.Inventory | None = None,
    dependencies: dict[str, rust_test_sources.Inventory] | None = None, workspace_crates: Iterable[str] = (),
) -> PgInventory:
    """Discover PG tests with a deliberately bounded Rust call model.

    Supported indirect references are bare/free-function calls, fully-qualified
    free functions, single- and multi-segment associated calls, and UFCS calls of
    the form ``<Type as Trait>::method()``. Names resolve through nested ``use …::*``
    globs and ``use`` re-exports, and a path starting at a child module is relative to it.
    Test and helper bodies use the same reference extractor and both mask
    block-local functions and impls. A test that re-runs the test binary
    (``current_exe`` with ``--exact``) needs PG when a test named by a string
    literal it reaches does; naming no resolvable test is an unanalysable finding.

    Self-exec evidence follows named associated and Self:: calls with call-local
    string arguments; unrelated impl methods lend no raw literals.

    Out of scope are block-local call graphs, value-receiver dispatch and PG method
    dispatch (PG reach treats an impl as one type-level item), plus UFCS
    receivers containing generic, tuple, reference, or ``dyn`` type syntax. A
    real Rust parser would be required to cover those forms without broad false
    positives. Only files the lib root reaches (mod, ``#[path]``, ``include!``)
    take part, under the module path that walk gives them; workspace crates the lib
    depends on lend their items under ``<crate>::…`` so a fixture re-exported across a
    crate boundary is followed, and a path into a workspace crate that was not loaded
    is an unanalysable finding. A reference that reaches test support (``cfg(test)`` or
    test files) yet resolves nowhere is an unanalysable finding too, decided once per
    reference in ``settle()``. ``#[ignore]`` tests
    remain selection/debt because their execution belongs to the ignore ledger.
    """
    repo_root = repo_root.resolve()
    _matching_brace_cached.cache_clear()
    brace_counter = [0]
    if inventory is None:
        inventory = rust_test_sources.lib_inventory(repo_root)
    external_tests = _external_test_files(repo_root, inventory, brace_counter, findings)
    dependencies = dependencies or {}
    # A path into a workspace crate whose items were not loaded would otherwise read as non-PG.
    unloaded = set(workspace_crates) - set(dependencies)
    # Test-support modules (cfg(test) or test files) of every loaded crate; see support_gap().
    test_modules: set[tuple[str, ...]] = set()
    # (module, name) -> namespaces ("value", "type") of the module-level items a loaded file declares, test or
    # production; methods, nested fns and block items are not module items.
    declared: dict[tuple[tuple[str, ...], str], set[str]] = {}
    # Test-support modules whose exports include macro-made items.
    opaque_modules: set[tuple[str, ...]] = set()
    # (unloaded last-flag, *path) -> (first test or "", reason, evidence kind); filled only by settle().
    unresolved_hits: dict[tuple, tuple[str, str, str]] = {}
    reaching = [""]
    for dependency in dependencies.values():
        external_tests |= _external_test_files(repo_root, dependency, brace_counter)
    declared_tests = set(inventory.tests)
    item_bodies: dict[tuple[tuple[str, ...], str, str], str] = {}
    impl_methods: dict[tuple[tuple[str, ...], str, str], list[str]] = {}
    # Unstripped item text and file, read only for the test IDs a self-exec names.
    item_raw: dict[tuple[tuple[str, ...], str, str], list[tuple[str, str]]] = {}
    raw_bodies: dict[tuple[tuple[str, ...], str, str], list[str]] = {}
    raw_parameters: dict[tuple[tuple[str, ...], str, str], list[tuple[str | None, ...]]] = {}
    seeded: set[tuple[tuple[str, ...], str, str]] = set()
    records: list[tuple[str, str, tuple[str, ...], str, str, int]] = []
    use_aliases: dict[tuple[str, ...], dict[str, tuple[str, ...]]] = {}
    wildcard_uses: dict[tuple[str, ...], list[tuple[str, ...]]] = {}
    # Every module the walk reaches; a path's first segment naming a child of the current module is relative.
    known_modules: set[tuple[str, ...]] = {base for bases in inventory.modules.values() for base in bases}
    module_uses: list[tuple[tuple[str, ...], str]] = []

    def absolute_path(module: tuple[str, ...], raw: str) -> tuple[str, ...]:
        parts = tuple(part for part in raw.strip().split("::") if part)
        if not parts:
            return ()
        if parts[0] == "crate":
            return (*module[:1], *parts[1:]) if module[:1] and module[0] in dependencies else parts[1:]
        if parts[0] == "self":
            return (*module, *parts[1:])
        if parts[0] == "super":
            drop = 0
            while drop < len(parts) and parts[drop] == "super":
                drop += 1
            return (*module[: max(0, len(module) - drop)], *parts[drop:])
        if (*module, parts[0]) in known_modules:
            return (*module, *parts)
        return parts

    def import_bindings(module: tuple[str, ...], raw: str):
        for entry in _use_tree_entries(raw):
            target_text, separator, alias = entry.partition(" as ")
            target = absolute_path(module, target_text)
            if target:
                yield alias.strip() if separator else target[-1], target

    def nested(offset: int, ranges: Iterable[tuple[int, int]]) -> bool:
        return any(start < offset < end for start, end in ranges)

    def seed_match(body: str) -> bool:
        # Keep the cheap prefilter confined to seed discovery. Edge and test-body
        # extraction below always inspect their complete brace-bounded bodies.
        return any(seed in body for seed in CONNECT_SEEDS) and any(
            pattern.search(body) for pattern in CONNECT_SEED_PATTERNS
        )

    # Files the lib does not compile lend nothing; a file reached as several modules is read once per module.
    reached = sorted((path, base) for path, bases in inventory.modules.items() for base in bases)
    reached += sorted((path, (crate, *base)) for crate, dependency in dependencies.items()
                      for path, bases in dependency.modules.items() for base in bases)
    known_modules.update((crate, *base) for crate, dependency in dependencies.items()
                         for bases in dependency.modules.values() for base in bases)
    for path, reached_base in reached:
        source = path.read_text("utf-8")
        clean = strip_rust(source)
        ranges = _module_ranges(source, clean, brace_counter)
        external = path.resolve() in external_tests
        rel = path.relative_to(repo_root).as_posix()
        # A dependency's own tests belong to its binary; it only lends items here.
        lent = reached_base[:1] != () and reached_base[0] in dependencies

        def logical_at(*tail: str, reached_base=reached_base) -> tuple[str, ...]:
            return (*reached_base, *tail)

        known_modules.update(logical_at(*_scope_at(item.start + 1, ranges)) for item in ranges)
        module_level = _module_level(clean, ranges)
        for pattern, namespaces in ((_FN, ("value",)), (_CONST, ("value",)), (_STRUCT, ("value", "type")),
                                    (_TYPE_ITEM, ("type",))):
            for match in pattern.finditer(clean):
                if module_level(match.start()) and not match.group(0).startswith("macro_rules"):
                    declared.setdefault((logical_at(*_scope_at(match.start(), ranges)), match.group(1)),
                                        set()).update(namespaces)
        test_modules.update({logical_at()} if external else set())
        test_modules.update(logical_at(*_scope_at(item.start + 1, ranges)) for item in ranges
                            if _inside_test_region(item.start + 1, ranges, external))
        if lent and not external and not _CFG_TEST.search(clean):
            # A dependency file with no test region lends only its re-exports.
            module_uses.extend((logical_at(*_scope_at(use.start(), ranges)), use.group("path"))
                               for use in _USE.finditer(clean))
            continue

        fn_ranges: list[tuple[int, int, re.Match[str], int]] = []
        for match in _FN.finditer(clean):
            opening = _function_body_opening(clean, match.end())
            if opening is not None:
                fn_ranges.append(
                    (match.start(), _matching_brace(clean, opening, brace_counter), match, opening)
                )
        impl_ranges: list[tuple[int, int]] = []
        for match in _IMPL.finditer(clean):
            opening = match.end() - 1
            impl_ranges.append(
                (match.start(), _matching_brace(clean, opening, brace_counter))
            )

        for match in _ITEM_MACRO.finditer(clean):
            statement_start = clean[:match.start()].rstrip()[-1:] in ("", ";", "{", "}", "]")
            if statement_start and _inside_test_region(match.start(), ranges, external) and not nested(
                    match.start(), [(a, b) for a, b, _, _ in fn_ranges]) and not nested(match.start(), impl_ranges):
                opaque_modules.add(logical_at(*_scope_at(match.start(), ranges)))

        test_name_offsets = {
            match.start("name")
            for match in _ATTR_FN.finditer(clean)
            if _TEST_ATTR.search(match.group("attrs"))
        }

        for use in _USE.finditer(clean):
            if nested(use.start(), ((start, end) for start, end, _, _ in fn_ranges)) or nested(
                use.start(), impl_ranges
            ):
                continue
            module_uses.append((logical_at(*_scope_at(use.start(), ranges)), use.group("path")))

        all_fn_ranges = [(start, end) for start, end, _, _ in fn_ranges]
        for start, end, match, opening in fn_ranges:
            if match.start("name") in test_name_offsets:
                continue
            other_fns = ((outer_start, outer_end) for outer_start, outer_end in all_fn_ranges if outer_start != start)
            if nested(start, other_fns) or nested(start, impl_ranges) or not _inside_test_region(start, ranges, external):
                continue
            module = logical_at(*_scope_at(start, ranges))
            key = (module, match.group("name"), "fn")
            body = _edge_boundary(clean, opening, brace_counter)
            item_bodies[key] = body
            item_raw[key] = [(source[opening:opening + len(body)], rel)]
            raw_bodies[key] = [_mask_nested_items(body, brace_counter)]
            raw_parameters[key] = [_parameters(clean, match.end(), opening)]
            if seed_match(body):
                seeded.add(key)

        for match in _STRUCT.finditer(clean):
            if not module_level(match.start()) or not _inside_test_region(match.start(), ranges, external):
                continue
            opening = _function_body_opening(clean, match.end())
            if opening is None:
                continue
            body = _edge_boundary(clean, opening, brace_counter)
            module = logical_at(*_scope_at(match.start(), ranges))
            key = (module, match.group(1), "struct")
            item_bodies[key] = body
            if seed_match(body):
                seeded.add(key)
        for match in _IMPL.finditer(clean):
            if not _inside_test_region(match.start(), ranges, external):
                continue
            if nested(match.start(), all_fn_ranges):
                continue
            opening = match.end() - 1
            body = _edge_boundary(clean, opening, brace_counter)
            module = logical_at(*_scope_at(match.start(), ranges))
            key = (module, match.group(1), "impl")
            methods = _impl_method_bodies(body, brace_counter)
            impl_methods.setdefault(key, []).extend(methods)
            item_bodies[key] = "\n".join(impl_methods[key])
            for method_start, method_end, method, method_opening in fn_ranges:
                if not opening < method_start < opening + len(body):
                    continue
                if nested(method_start, ((a, b) for a, b in all_fn_ranges if a != method_start)):
                    continue
                method_key = (module, match.group(1), "method:" + method.group("name"))
                method_body = clean[method_opening:method_end + 1]
                item_raw.setdefault(method_key, []).append((source[method_opening:method_end + 1], rel))
                raw_bodies.setdefault(method_key, []).append(_mask_nested_items(method_body, brace_counter))
                raw_parameters.setdefault(method_key, []).append(_parameters(clean, method.end(), method_opening))
            if any(seed_match(method) for method in methods):
                seeded.add(key)

        for match in _TYPE_ITEM.finditer(clean):
            if module_level(match.start()) and _inside_test_region(match.start(), ranges, external):
                item_bodies.setdefault((logical_at(*_scope_at(match.start(), ranges)), match.group("name"), "type"), "")
        for match in _CONST.finditer(clean):
            if not module_level(match.start()) or not _inside_test_region(match.start(), ranges, external):
                continue
            end = clean.find(";", clean.find("=", match.end()))
            if end < 0:
                continue
            key = (logical_at(*_scope_at(match.start(), ranges)), match.group("name"), "const")
            item_bodies[key] = clean[match.start():end + 1]
            item_raw[key] = [(source[match.start():end + 1], rel)]
            raw_bodies[key] = [item_bodies[key]]
            raw_parameters[key] = [()]

        for match in _ATTR_FN.finditer(clean):
            if lent or not _TEST_ATTR.search(match.group("attrs")):
                continue
            opening = _function_body_opening(clean, match.end())
            if opening is None:
                continue
            body = _edge_boundary(clean, opening, brace_counter)
            logical = logical_at(*_scope_at(match.start(), ranges), match.group("name"))
            name = "::".join(logical)
            # Reaching an external file through a cfg(test) declaration already
            # proves that its direct tests are part of the library test target.
            if name in declared_tests or external:
                line = clean.count("\n", 0, match.start("name")) + 1
                records.append((name, rel, logical[:-1], body, source[opening:opening + len(body)], line))
            elif findings is not None:
                # A recognised test in a file the lib walk reached must be listed, else it would run as non-PG.
                findings.append(Finding(
                    "test-not-in-inventory", name,
                    f"{path.relative_to(repo_root).as_posix()}: a test the root inventory does not list"))

    # Bound once every module is known, so a relative `use child::item` resolves under its module.
    for module, raw in module_uses:
        for binding, target in import_bindings(module, raw):
            if binding == "*":
                wildcard_uses.setdefault(module, []).append(target[:-1])
            else:
                use_aliases.setdefault(module, {})[binding] = target

    by_path: dict[tuple[tuple[str, ...], str], set[tuple[tuple[str, ...], str, str]]] = {}
    for key in item_bodies:
        module, name, _ = key
        by_path.setdefault((module, name), set()).add(key)

    glob_closure: dict[tuple[str, ...], list[tuple[str, ...]]] = {}

    def glob_bases(module: tuple[str, ...], local_wildcards=()) -> list[tuple[str, ...]]:
        """Modules a bare name can come from through `use …::*`, followed through the globs they hold."""
        if not local_wildcards and module in glob_closure:
            return glob_closure[module]
        seen, pending = [], [*wildcard_uses.get(module, []), *local_wildcards]
        while pending:
            # A glob source may itself be a named re-export (`pub use a as b; pub use self::b::*;`).
            base = canonical_module(pending.pop(0))
            if base not in seen:
                seen.append(base)
                pending.extend(wildcard_uses.get(base, []))
        if not local_wildcards:
            glob_closure[module] = seen
        return seen

    def direct_bases(module: tuple[str, ...], local_wildcards=()) -> list[tuple[str, ...]]:
        """The modules a module's own `use …::*` names; an item lookup recurses into each for the rest."""
        return list(dict.fromkeys(map(canonical_module, (*wildcard_uses.get(module, []), *local_wildcards))))

    # Per path: (items, unresolved evidence, names a declared item that is not indexed). Evidence is
    # (path, kind) and becomes a problem only in settle().
    lookup_memo: dict[tuple[str, ...], tuple[frozenset, frozenset, bool]] = {}
    # One frame per reference being resolved: [evidence, resolved to a declared item].
    traces: list[list] = []

    def declares(module: tuple[str, ...], name: str, namespace: str | None) -> bool:
        """Whether a module-level item of ``namespace`` (any when None) has this name."""
        found = declared.get((module, name), set())
        return bool(found) if namespace is None else namespace in found

    def support_gap(target: tuple[str, ...], namespace: str | None) -> str | None:
        """Why a path no re-export rewrites stays unresolved, when it reaches test support; else None.

        "declared": the path runs through a type, so it names an associated item; "opaque": the module's
        exports are not fully visible (item macros, glob of an unknown module); "missing": a fully visible
        module lacks the name."""
        module, name = target[:-1], target[-1]
        if target in known_modules:
            return None
        for cut in range(2, len(target)):
            prefix = target[:cut]
            if prefix not in known_modules and declares(prefix[:-1], prefix[-1], None):
                # Through a type: an associated item. Through a value only: Rust looks the head up in the
                # type namespace, so the path names something else (`uuid::Uuid` beside a `fn uuid`).
                return "declared" if declares(prefix[:-1], prefix[-1], "type") else None
        if not any(module[:cut] in test_modules for cut in range(1, len(module) + 1)):
            return None
        if module in opaque_modules or any(source not in known_modules for source in glob_bases(module)):
            return "opaque"
        return "missing"

    def lookup(target: tuple[str, ...], probe: bool = False, namespace: str | None = None
               ) -> set[tuple[tuple[str, ...], str, str]]:
        """Items at a path; its unresolved evidence joins the current trace. A glob probe may find the name
        elsewhere, so a visible module merely lacking it is no evidence."""
        found, evidence, known = lookup_items(target, namespace)
        if traces:
            traces[-1][1] |= known
            traces[-1][0].update((path, "dead" if not probe and kind in ("missing", "opaque") else kind)
                                 for path, kind in evidence if not (probe and kind == "missing"))
        return set(found)

    def lookup_items(target: tuple[str, ...], namespace: str | None = None, hops: int = 8
                     ) -> tuple[frozenset, frozenset, bool]:
        """Items at a path, following `use` re-exports of the path or of any module it passes through."""
        memo = (target, namespace, hops)
        if memo in lookup_memo:
            return lookup_memo[memo]
        lookup_memo[memo] = (frozenset(), frozenset(), False)
        found, evidence, known = set(by_path.get((target[:-1], target[-1]), set())), set(), False
        if target[0] in unloaded:
            evidence.add((target, "unloaded"))
        if not found and namespace == "type" and target in known_modules:
            # A module fills the type namespace only; a value of the same name is still looked up.
            lookup_memo[memo] = (frozenset(), frozenset(), False)
            return lookup_memo[memo]
        # The module's own item or named import shadows its globs.
        known = not found and declares(target[:-1], target[-1], namespace)
        shadowed = known or target[-1] in use_aliases.get(target[:-1], {}) or any(key[2] != "impl" for key in found)
        if not shadowed and hops and len(target) > 1:
            # `pub use other::module::*` re-exports every item of that module under this path; each direct
            # source is looked up in turn, so its own named imports shadow its globs, and keeps its evidence.
            bases = direct_bases(target[:-1])
            for base in bases:
                items, more, was_known = lookup_items((*base, target[-1]), namespace, hops - 1)
                found |= items
                known |= was_known
                evidence |= more
            if not found and not known and any(base not in known_modules for base in bases):
                # The name may come from a glob source that was not loaded; only an opaque source still counts.
                evidence = {(path, kind) for path, kind in evidence if kind != "missing"}
        if not found and not known and hops:
            # Each prefix may pass through a named re-export or a `use …::*` of the module above it.
            for cut in range(len(target), 0, -1):
                head = target[:cut]
                reexport = use_aliases.get(head[:-1], {}).get(head[-1])
                heads = [reexport] if reexport and reexport != head else []
                if not heads and cut < len(target):
                    # Globs count only where no named import of this segment shadows them.
                    heads = [(*base, head[-1]) for base in glob_bases(head[:-1])
                             if (*base, head[-1]) in known_modules or head[-1] in use_aliases.get(base, {})
                             or base[:1] and base[0] in unloaded]
                for rewritten in heads:
                    if rewritten[:1] not in known_modules and rewritten[0] not in {*dependencies, *unloaded}:
                        # A named import of an external crate's item binds the name outside this index.
                        known = True
                        continue
                    items, more, was_known = lookup_items((*rewritten, *target[cut:]), namespace, hops - 1)
                    found |= items
                    known |= was_known
                    # A re-export naming the item itself claims it exists, so its absence is definite.
                    named = rewritten == reexport and cut == len(target)
                    evidence.update((path, "dead" if named and kind in ("missing", "opaque") else kind)
                                    for path, kind in more)
                if heads:
                    break
            else:
                gap = support_gap(target, namespace)
                known = gap == "declared"
                if gap and not known:
                    evidence.add((target, gap))
        # A resolved path has nothing unresolved left to report.
        lookup_memo[memo] = (frozenset(found), frozenset() if found or known else frozenset(evidence), known)
        return lookup_memo[memo]

    def resolve(module: tuple[str, ...], raw: str, local_aliases=None, local_wildcards=(), namespace=None
                ) -> set[tuple[tuple[str, ...], str, str]]:
        bindings = {**use_aliases.get(module, {}), **(local_aliases or {})}
        if "::" in raw:
            parts = tuple(part for part in raw.split("::") if part)
            alias = bindings.get(parts[0]) if parts else None
            target = (*alias, *parts[1:]) if alias else absolute_path(module, raw)
            return lookup(target, namespace=namespace) if target else set()
        if raw in (local_aliases or {}):
            return lookup(local_aliases[raw], namespace=namespace)
        targets = set(by_path.get((module, raw), set()))
        alias = bindings.get(raw)
        if alias:
            targets.update(lookup(alias, namespace=namespace))
        if alias or declares(module, raw, namespace) or any(key[2] != "impl" for key in targets):
            # The module's own item or named import shadows its globs; an `impl` block declares no name.
            return targets
        for base in direct_bases(module, local_wildcards):
            targets.update(lookup((*base, raw), probe=True, namespace=namespace))
        return targets

    def canonical_module(path: tuple[str, ...], hops: int = 8) -> tuple[str, ...]:
        """The declared module a path names once the named re-exports along it are followed."""
        while hops and path and path not in known_modules:
            hops -= 1
            for cut in range(len(path), 0, -1):
                reexport = use_aliases.get(path[:cut - 1], {}).get(path[cut - 1])
                if reexport and reexport != path[:cut]:
                    path = (*reexport, *path[cut:])
                    break
            else:
                break
        return path

    def settle(module: tuple[str, ...], raw: str, targets, local_aliases=None, local_wildcards=(), call=None) -> None:
        """The one place an unresolved reference becomes a problem: it reached test support yet resolved nowhere.

        Opaque evidence from a glob counts only for a bare call the caller neither binds nor can name otherwise,
        since such a module cannot show which names it exports; the fix is to import the name explicitly."""
        evidence, known = traces.pop()
        if targets or known:
            return
        sources = (module, *glob_bases(module, local_wildcards)) if call is not None else ()
        if call is not None and "::" not in raw and raw not in _KEYWORDS and raw != "drop" and raw not in call[1] \
                and not raw[:1].isupper() and raw not in (local_aliases or {}) and not any(
                declares(source, raw, "value") or raw in use_aliases.get(source, {}) for source in sources) \
                and not _in_attribute(call[0], call[2]) and not _bound_at(call[0], raw, call[2]):
            # `call` is (calling body, its parameters, call offset); a name the caller binds in scope, declares
            # as a value, imports by name, or uses as an attribute is not the glob's.
            opaque = "may be made by a macro in this wildcard-imported test-support module; import it by name"
        else:
            opaque = None
        for path, kind in sorted(evidence):
            if kind == "unloaded":
                reason = "names a workspace crate whose items were not loaded"
            elif kind == "opaque" and opaque:
                reason = opaque
            elif kind == "dead":
                owner = "a dependency's" if path[0] in dependencies else "a"
                reason = f"names {owner} test-support item the classifier cannot resolve"
            else:
                continue
            unresolved_hits.setdefault((kind != "unloaded", *path), (reaching[0], reason, kind))

    def resolve_call(
        module: tuple[str, ...], raw: str, local_aliases=None, local_wildcards=(), methods=False
    ) -> set[tuple[tuple[str, ...], str, str]]:
        """Resolve a free call or one whole associated-call receiver path.

        ``crate::support::h()`` resolves to the fully-qualified free function,
        while ``a::b::TestDatabase::create()`` falls back to resolving the whole
        ``a::b::TestDatabase`` receiver. Individual qualifier segments are never
        reinterpreted in the caller's module.
        """
        targets = set(resolve(module, raw, local_aliases, local_wildcards, "value"))
        receiver, separator, method = raw.rpartition("::")
        if separator and not targets:
            owners = resolve(module, receiver, local_aliases, local_wildcards, "type")
            # A resolved receiver settles the reference even when the method is not indexed.
            if traces:
                traces[-1][1] |= bool(owners)
            if methods:
                targets.update((owner[0], owner[1], "method:" + method) for owner in owners
                               if (owner[0], owner[1], "method:" + method) in item_raw)
            else:
                targets.update(owners)
        return targets

    def body_references(
        module: tuple[str, ...], body: str, *, methods=False, self_type=None, call_sites=None, context=None,
        bound=frozenset(),
    ) -> set[tuple[tuple[str, ...], str, str]]:
        """Resolve body-local imports without leaking aliases into sibling tests."""
        local_aliases = {"Self": (*module, self_type)} if self_type else {}
        local_wildcards = []
        visible = list(body)
        for use in _USE.finditer(body if context is None else context):
            for binding, target in import_bindings(module, use.group("path")):
                if binding == "*":
                    local_wildcards.append(target[:-1])
                else:
                    local_aliases[binding] = target
            if context is None:
                visible[use.start():use.end()] = " " * (use.end() - use.start())
        body = "".join(visible)
        calls = list(_CALL.finditer(body))
        ufcs_calls = list(_UFCS_CALL.finditer(body))
        occupied = [match.span() for match in (*calls, *ufcs_calls)]
        targets = set()
        for call in (*calls, *ufcs_calls):
            traces.append([set(), False])
            if call.re is _UFCS_CALL and not methods:
                path = call.group("type")
                found = resolve(module, path, local_aliases, local_wildcards, "type")
            else:
                path = call.group("path") if call.re is _CALL else call.group("type") + "::" + call.group("method")
                found = resolve_call(module, path, local_aliases, local_wildcards, methods)
            settle(module, path, found, local_aliases, local_wildcards,
                   (body, bound, call.start()) if call.re is _CALL and "!" not in call.group(0) else None)
            targets.update(found)
            if call_sites is not None:
                call_sites.extend((target, call.end() - 1) for target in found if target in item_raw)
        for mention in _BARE_REFERENCE.finditer(body):
            if not any(start <= mention.start() < end for start, end in occupied):
                traces.append([set(), False])
                found = resolve(module, mention.group("name"), local_aliases, local_wildcards)
                settle(module, mention.group("name"), found)
                targets.update(found)
        return targets

    parameters_of: dict[tuple[tuple[str, ...], str], frozenset[str]] = {}
    for other, params in raw_parameters.items():
        parameters_of[other[:2]] = parameters_of.get(other[:2], frozenset()) | {n for names in params for n in names if n}
    edges: dict[tuple[tuple[str, ...], str, str], set[tuple[tuple[str, ...], str, str]]] = {}
    for key, body in item_bodies.items():
        if key[2] not in {"fn", "impl"}:
            continue
        bodies = impl_methods[key] if key[2] == "impl" else [_mask_nested_items(body, brace_counter)]
        bound = parameters_of.get(key[:2], frozenset())
        edges[key] = {target for caller_body in bodies for target in body_references(key[0], caller_body, bound=bound)}

    raw_edges, raw_calls = {}, {}
    for key, bodies in raw_bodies.items():
        raw_edges[key] = set()
        for index, body in enumerate(bodies):
            sites = []
            raw_edges[key].update(body_references(key[0], body, methods=True,
                self_type=key[1] if key[2].startswith("method:") else None, call_sites=sites,
                bound=frozenset(name for name in raw_parameters[key][index] if name)))
            raw_calls[key, index] = sites

    def reached_items(referenced, graph=edges) -> set[tuple[tuple[str, ...], str, str]]:
        seen, frontier = set(), set(referenced)
        for _depth in range(PG_REACH_MAX_DEPTH):
            frontier -= seen
            if not frontier:
                break
            seen |= frontier
            frontier = {target for caller in frontier for target in graph.get(caller, set())}
        return seen

    files_of: dict[str, set[str]] = {}
    by_last: dict[str, set[str]] = {}
    for test_id, sites in inventory.tests.items():
        files_of[test_id] = {posixpath.normpath(site.rpartition(":")[0].replace("\\", "/")) for site, _cfg in sites}
        by_last.setdefault(test_id.rpartition("::")[2], set()).add(test_id)

    def named_tests(literal: str, files: set[str]) -> set[str]:
        """Test IDs a string names: the whole ID, the ID under a crate prefix, or its tail in a nearby file."""
        parts = literal.split("::")
        for start in range(min(2, len(parts))):
            candidate = "::".join(parts[start:])
            if candidate in declared_tests:
                return {candidate}
        tail = "::".join(parts[-2:]) if len(parts) > 1 else parts[-1]
        hits = {test_id for test_id in by_last.get(parts[-1], ()) if test_id == tail or test_id.endswith("::" + tail)}
        return hits if len(parts) > 1 else {test_id for test_id in hits if files_of.get(test_id, set()) & files}

    method_exec = {key for key, bodies in raw_bodies.items() if key[2].startswith("method:")
                     and any(_SELF_EXEC.search(body) and '"--exact"' in item_raw[key][i][0]
                             for i, body in enumerate(bodies))}
    method_needed = set(method_exec)
    value_calls = {key: re.compile(rf"\.\s*{re.escape(key[2].removeprefix('method:'))}\s*\(") for key in method_exec}
    reverse = {}
    for caller, targets in raw_edges.items():
        for target in targets:
            reverse.setdefault(target, set()).add(caller)
    pending = list(method_needed)
    while pending:
        for caller in reverse.get(pending.pop(), set()) - method_needed:
            method_needed.add(caller)
            pending.append(caller)

    def literal_tests(text: str, files: set[str]) -> set[str]:
        return {test for literal in _STRING_LITERAL.findall(text)
                for token in _ID_PATH.findall(literal) for test in named_tests(token, files)}

    def unresolved_method_target(module, body, raw, root_sites, root_refs, reached, files, test_name) -> bool:
        """Prove each reached method's exact argument in its own call context."""
        owners = {(key[0], key[1]) for key in root_refs | reached}
        bodies = [body, *(text for key in reached for text in raw_bodies.get(key, ()))]
        # Value-receiver dispatch is not modelled; possible self-exec must remain unresolved.
        if any(owner[:2] in owners and any(pattern.search(text) for text in bodies)
               for owner, pattern in value_calls.items()):
            return True
        if not root_refs & method_needed:
            return False

        def node(key, index):
            return (key[0], raw_bodies[key][index], item_raw[key][index][0]) if key else (module, body, raw)

        def argument_tests(expression, key, index, values, position, seen=frozenset()):
            identity = (key, index, expression, position)
            if identity in seen or len(seen) >= PG_REACH_MAX_DEPTH:
                return set()
            seen = seen | {identity}
            scope, clean, source = node(key, index)
            locals_ = {}
            for binding in re.finditer(r"\b(?:let|const|static)\s+(?:mut\s+)?(\w+)\b[^;={}]*=", clean[:position]):
                end = clean.find(";", binding.end(), position)
                if end >= 0:
                    locals_[binding[1]] = (source[binding.end():end], binding.start())

            def value(name):
                if name in locals_:
                    text, before = locals_[name]
                    return argument_tests(text, key, index, values, before, seen)
                return values.get(name, set())

            simple = re.fullmatch(r"\s*&?\s*([A-Za-z_][A-Za-z0-9_]*)\s*", expression)
            if simple and (simple[1] in locals_ or simple[1] in values):
                return value(simple[1])
            hits = literal_tests(expression, files)
            for mention in _BARE_REFERENCE.finditer(strip_rust(expression)):
                if mention["name"] in locals_ or mention["name"] in values:
                    hits.update(value(mention["name"]))
            refs = body_references(scope, strip_rust(expression), methods=True, context=clean,
                self_type=key[1] if key and key[2].startswith("method:") else None)
            texts = [expression, *(text for target in reached_items(refs, raw_edges)
                                   for text, _ in item_raw.get(target, ()))]
            for text in texts:
                hits.update(literal_tests(text, files))
                if _OWN_THREAD.search(strip_rust(text)):
                    hits.add(test_name)
            return hits

        pending, seen = [(None, 0, {}, 0)], set()
        while pending:
            key, index, values, depth = pending.pop()
            identity = (key, index, tuple(sorted((p, tuple(sorted(v))) for p, v in values.items())))
            if identity in seen:
                continue
            seen.add(identity)
            scope, clean, source = node(key, index)
            if key and key[2].startswith("method:") and _SELF_EXEC.search(clean) and '"--exact"' in source:
                exact = _exact_targets(clean, source)
                if not exact or any(not argument_tests(expr, key, index, values, pos) for expr, pos in exact):
                    return True
            sites = raw_calls[key, index] if key else root_sites
            refs = raw_edges.get(key, set()) if key else root_refs
            if depth >= PG_REACH_MAX_DEPTH and refs & method_needed:
                return True
            called = set()
            for target, opening in sites:
                called.add(target)
                if target not in method_needed:
                    continue
                args = [argument_tests(source[left:right], key, index, values, opening)
                        for left, right in _argument_spans(clean, opening)]
                for child, params in enumerate(raw_parameters[target]):
                    bound = {param: args[i] if i < len(args) else set()
                             for i, param in enumerate(params) if param is not None}
                    pending.append((target, child, bound, depth + 1))
            for target in (refs - called) & method_needed:
                for child in range(len(item_raw.get(target, ()))):
                    pending.append((target, child, {}, depth + 1))
        return False

    tests: dict[str, str] = {}
    children: dict[str, set[str]] = {}
    for name, path, module, body, raw, line in records:
        reaching[0] = name
        visible_body = _mask_nested_items(body, brace_counter)
        direct = any(pattern.search(visible_body) for pattern in SEED_PATTERNS)
        referenced = body_references(module, visible_body)
        indirect = _transitive_closure(referenced, seeded, edges)
        sites = []
        raw_refs = body_references(module, visible_body, methods=True, call_sites=sites)
        reached = reached_items(raw_refs, raw_edges)
        reach = [text for key in reached for text in item_raw.get(key, ())]
        texts = [(raw, path), *reach]
        files = {file for _, file in texts}
        unresolved = unresolved_method_target(module, visible_body, raw, sites, raw_refs, reached, files, name)
        if unresolved or _SELF_EXEC.search(visible_body) or any(_SELF_EXEC.search(strip_rust(text)) for text, _ in reach):
            if unresolved or any('"--exact"' in text for text, _ in texts):
                named = {test_id for text, _ in texts for test_id in literal_tests(text, files)}
                if any(_OWN_THREAD.search(strip_rust(text)) for text, _ in texts):
                    named.add(name)
                if named:
                    children[name] = named - {name}
                    if findings is not None:
                        findings.append(Finding("self-exec", f"{path}:{line}", " ".join([name, *sorted(children[name])])))
                if findings is not None and (not named or unresolved):
                    findings.append(Finding(
                        "unresolved-self-exec", f"{path}:{line}",
                        f"{name} re-runs the test binary with --exact but a child target cannot be resolved"))
        if direct or indirect:
            tests[name] = path
        elif indirect is None and findings is not None:
            findings.append(Finding(
                "pg-reach-depth-exhausted",
                name,
                f"{path}: helper calls continue past the call-depth limit, so "
                "whether this test needs PG is undecided",
            ))
    if findings is not None:
        findings.extend(Finding("unloaded-workspace-crate" if kind == "unloaded" else "unresolved-test-support-item",
                                reacher or "helper", f"{'::'.join(key[1:])}: {reason}")
                        for key, (reacher, reason, kind) in sorted(unresolved_hits.items()))
    # A self-exec parent needs PG when a test it runs does; repeat until stable so cycles settle.
    paths = {name: path for name, path, *_rest in records}
    changed = True
    while changed:
        changed = False
        for parent, named in children.items():
            if parent not in tests and named & set(tests):
                tests[parent] = paths[parent]
                changed = True
    cache_info = _matching_brace_cached.cache_info()
    if findings is not None:
        findings.append(Finding(
            "operation-counter",
            "discover_pg_inventory",
            f"_matching_brace calls={brace_counter[0]} "
            f"cache_hits={cache_info.hits} cache_misses={cache_info.misses}",
        ))
    _matching_brace_cached.cache_clear()
    return PgInventory(tests)


def classify(repo_root: Path, exempt: dict[str, str] | None = None, *,
             inventory: rust_test_sources.Inventory | None = None,
             dependencies: dict[str, rust_test_sources.Inventory] | None = None,
             workspace_crates: Iterable[str] | None = None) -> tuple[dict[str, str], list[str]]:
    """(active PG test -> file, problems); problems make the classification unusable."""
    exempt = EXEMPT if exempt is None else exempt
    findings: list[Finding] = []
    libraries = rust_test_sources.lib_tests_by_binary(repo_root) if inventory is None or workspace_crates is None else {}
    if workspace_crates is None:
        workspace_crates = {name.replace("-", "_") for name in libraries}
        workspace_crates |= {key for binary in libraries for key in workspace_dependencies(repo_root, binary, libraries)}
    if inventory is None:
        primary = next(iter(libraries), None)
        inventory = libraries[primary][1] if primary else None
        if dependencies is None and primary:
            dependencies = workspace_dependencies(repo_root, primary, libraries)
    inventory = discover_pg_inventory(repo_root, findings, inventory=inventory, dependencies=dependencies,
                                      workspace_crates=workspace_crates)
    problems = [f"{f.kind}: {f.source}: {f.detail}" for f in findings if f.kind in UNANALYZABLE]
    problems += [f"stale exemption: {name} is no longer classified as PG"
                 for name in sorted(set(exempt) - set(inventory.tests))]
    return {name: path for name, path in inventory.tests.items() if name not in exempt}, problems


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[1])
    parser.add_argument("--repo-root", type=Path, default=Path(__file__).resolve().parents[2])
    sub = parser.add_subparsers(dest="command", required=True)
    c = sub.add_parser("classify")
    c.add_argument("--json-out", required=True)
    c.add_argument("--list", help="unfiltered `cargo nextest list --message-format json` to split")
    args = parser.parse_args(argv)
    repo_root = args.repo_root.resolve()
    problems = []
    try:
        libraries = rust_test_sources.lib_tests_by_binary(repo_root)
        if not libraries:
            raise ValueError("no library sources")
    except (OSError, ValueError) as exc:
        print(f"ERROR {exc}", file=sys.stderr)
        return 1
    primary = next(iter(libraries))
    pg_by_binary = {}
    try:
        crates = {name.replace("-", "_") for name in libraries}
        crates |= {key for binary in libraries for key in workspace_dependencies(repo_root, binary, libraries)}
    except ValueError as exc:
        print(f"ERROR {exc}", file=sys.stderr)
        return 1
    for binary, (_, inventory) in libraries.items():
        pg, errors = classify(repo_root, EXEMPT if binary == primary else {}, inventory=inventory,
                              dependencies=workspace_dependencies(repo_root, binary, libraries),
                              workspace_crates=crates)
        pg_by_binary[binary] = dict(sorted(pg.items()))
        problems.extend(f"{binary}: {error}" if len(libraries) > 1 else error for error in errors)
    result = {"pg": pg_by_binary[primary], "pg_by_binary": pg_by_binary,
              "exempt": dict(sorted(EXEMPT.items())), "problems": problems}
    if args.list:
        try:
            listed = rust_test_sources.listed_lib_cases(args.list)
            if set(listed) != set(libraries):
                raise ValueError(f"lib suite selection mismatch: source={sorted(libraries)}, nextest={sorted(listed)}")
        except (OSError, ValueError) as exc:
            problems.append(f"nextest list: {exc}")
        else:
            non_pg = sorted((binary, name) for binary, cases in listed.items() for name in cases
                            if name not in pg_by_binary[binary])
            result["non_pg"] = [name for binary, name in non_pg if binary == primary]
            result["non_pg_ids"] = non_pg
    Path(args.json_out).write_text(json.dumps(result, indent=1) + "\n")
    for line in problems:
        print(f"ERROR {line}", file=sys.stderr)
    print(f"{sum(map(len, pg_by_binary.values()))} PG tests; {len(problems)} problem(s)")
    return 1 if problems else 0


if __name__ == "__main__":
    sys.exit(main())
