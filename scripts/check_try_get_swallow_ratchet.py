from __future__ import annotations

import argparse
import json
import os
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
if str(ROOT / "scripts") not in sys.path:
    sys.path.insert(0, str(ROOT / "scripts"))

from audit_maintainability.rust_accessor_scan import call_arguments, pairs, production_walk, tokens
from ci.rust_test_sources import INERT_MACROS
from ratchet_admission import _git_text, comparison_base
from rust_lex import StripState, lex_segments

BASELINE = "scripts/try_get_swallow_baseline.json"
SWALLOWS = {"ok", "unwrap_or", "unwrap_or_default", "unwrap_or_else"}
TERMINALS = {
    "err", "expect", "expect_err", "unwrap", "unwrap_err", "unwrap_unchecked", "unwrap_err_unchecked",
    "map_or", "map_or_else", "map_or_default", "transpose", "into_iter", "iter", "iter_mut",
}
GROUP_KEYWORDS = {"if", "while", "match", "return", "break", "in", "yield"}


def group_ends(values, matched, inert):
    calls = set()
    for i, value in enumerate(values):
        if i in inert:
            continue
        if value.isidentifier() and value not in GROUP_KEYWORDS:
            if values[i + 1:i + 2] == ["!"]:
                calls.add(i + 2)
            elif (opening := call_arguments(values, i)) is not None:
                calls.add(opening)
        elif value in {")", "]", "}", "?"}:
            calls.add(i + 1)
    return {end for start, end in matched.items() if values[start] == "(" and start not in calls}


def swallows(values, matched, groups, index):
    opening = call_arguments(values, index)
    if opening is None:
        return False
    if matched[opening] == opening + 1 and (not index or values[index - 1] != "."):
        return False
    cursor = matched[opening] + 1
    while cursor < len(values):
        if cursor in groups:
            cursor += 1
            continue
        if values[cursor] != "." or cursor + 1 >= len(values):
            break
        method = values[cursor + 1]
        opening = call_arguments(values, cursor + 1)
        if opening is None or method in TERMINALS:
            break
        if method in SWALLOWS:
            return True
        cursor = matched[opening] + 1
    return False


def sites(text, production):
    state = StripState()
    for line in text.splitlines(keepends=True):
        lex_segments(line, state)
    if state.in_string or state.raw_hashes is not None or state.block_depth:
        raise ValueError("unterminated Rust comment or string")
    offsets = {t.start for t in production if t.kind == "ident" and t.value == "try_get"}
    if not offsets:
        pairs([t for t in production if t.kind == "punct"])
        return []
    ts = tokens(text)
    candidates = {t.start: i for i, t in enumerate(ts) if t.kind == "code" and t.value == "try_get"}
    if offsets - candidates.keys():
        raise ValueError("unmatched production try_get offset")
    matched = pairs(ts)
    values = [t.value for t in ts]
    inert = {i for start, name in enumerate(values)
             if name in INERT_MACROS and values[start + 1:start + 2] == ["!"] and start + 2 in matched
             for i in range(start, matched[start + 2] + 1)}
    groups = group_ends(values, matched, inert)
    return [ts[i].line for start, i in candidates.items()
            if start in offsets and i not in inert and swallows(values, matched, groups, i)]


def collect(root: Path = ROOT) -> dict[str, list[int]]:
    root = root.resolve()
    scanned = production_walk(root)
    if not scanned.roots:
        raise ValueError("no Rust crate roots found")
    if scanned.error is not None:
        raise ValueError(f"Rust production walk failed: {scanned.error}") from scanned.error
    if scanned.failures[-1]:
        raise ValueError("; ".join(scanned.failures[-1]))
    inventory = scanned.inventory
    if not inventory.sources:
        raise ValueError("no Rust production sources found")
    for diagnostic in inventory.unreadable:
        if not diagnostic.endswith(" uncertain test-only range: generic field boundary is uncertain"):
            raise ValueError(diagnostic)
    if inventory.unreadable:
        print(f"try_get: production walker used generic-field fallback {len(inventory.unreadable)} time(s)",
              file=sys.stderr)
    found = {}
    for path, production in sorted(inventory.source_tokens.items()):
        if production is None:
            continue
        rel = path.relative_to(root).as_posix()
        try:
            lines = sites(inventory.source_texts[path], production)
        except ValueError as exc:
            raise ValueError(f"{rel}: {exc}") from exc
        if lines:
            found[rel] = lines
    return found


def parse_baseline(text: str) -> int:
    def unique(items):
        if len(dict(items)) != len(items):
            raise ValueError("duplicate baseline key")
        return dict(items)

    data = json.loads(text, object_pairs_hook=unique)
    if (not isinstance(data, dict) or set(data) != {"schema_version", "count"}
            or type(data["schema_version"]) is not int or data["schema_version"] != 1
            or type(data["count"]) is not int or data["count"] < 0):
        raise ValueError(f"{BASELINE} requires schema_version 1 and a nonnegative integer count")
    return data["count"]


def base_count(root: Path, ref: str | None) -> int | None:
    if ref is not None and not ref.strip():
        raise ValueError("empty comparison base ref")
    commit, error = comparison_base(root, local_ref=ref)
    if not commit or error:
        raise ValueError(error or "missing comparison base")
    text, exists = _git_text(root, commit, BASELINE)
    if not exists:
        return None
    try:
        return parse_baseline(text)
    except ValueError as exc:
        raise ValueError(f"{commit}:{BASELINE}: {exc}") from exc


def main(argv=None, root: Path = ROOT) -> int:
    parser = argparse.ArgumentParser(description="Ratchet production try_get call chains that discard errors")
    parser.add_argument("--base-ref", default=os.environ.get("TEST_LANE_BASELINE_REF"))
    args = parser.parse_args(argv)
    try:
        baseline = parse_baseline((root / BASELINE).read_text(encoding="utf-8"))
        previous = base_count(root, args.base_ref)
        hits = collect(root)
    except (OSError, ValueError) as exc:
        print(f"try_get swallow ratchet ERROR: {exc}", file=sys.stderr)
        return 1
    actual = sum(map(len, hits.values()))
    problems = []
    if actual > baseline:
        problems.append("propagate try_get errors instead of adding fallback chains")
    elif actual < baseline:
        problems.append(f"lower {BASELINE} to {actual}")
    if previous is not None and baseline > previous:
        problems.append("baseline cannot increase")
    status = "FAIL" if problems else "PASS"
    print(f"try_get swallow ratchet {status}: actual={actual} baseline={baseline} "
          f"base={previous if previous is not None else 'initial'}")
    for problem in problems:
        print(problem)
    if actual > baseline:
        for path, lines in hits.items():
            print(f"{path}:{','.join(map(str, lines))}")
    return int(bool(problems))


if __name__ == "__main__":
    raise SystemExit(main())
