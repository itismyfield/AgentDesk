from __future__ import annotations

import argparse
import json
import os
import sys
from pathlib import Path
from tempfile import TemporaryDirectory

ROOT = Path(__file__).resolve().parents[1]
if str(ROOT / "scripts") not in sys.path:
    sys.path.insert(0, str(ROOT / "scripts"))

from audit_maintainability.rust_accessor_scan import call_arguments, inert_tokens, production_inventory
from rust_lex import pairs, tokens
from ratchet_admission import _git_text, comparison_base

BASELINE = "scripts/try_get_swallow_baseline.json"
SWALLOWS = {"map_or", "map_or_default", "map_or_else", "ok", "unwrap_or", "unwrap_or_default", "unwrap_or_else"}
TERMINALS = {
    "err", "expect", "expect_err", "unwrap", "unwrap_err", "unwrap_unchecked", "unwrap_err_unchecked",
    "transpose", "into_iter", "iter", "iter_mut",
}


def group_ends(values, matched, inert):
    calls = set()
    for i, value in enumerate(values):
        if i in inert:
            continue
        if value.isidentifier() and value not in {"if", "while", "match", "return", "break", "in", "yield"}:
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
    offsets = {t.start for t in production if t.kind == "ident" and t.value == "try_get"}
    if not offsets:
        pairs([t for t in production if t.kind == "punct"])
        return []
    ts = tokens(text)
    if {t.start for t in ts if t.value == "try_get" and t.start in offsets} != offsets:
        raise ValueError("unmatched production try_get offset")
    matched = pairs(ts)
    values = [t.value for t in ts]
    inert = inert_tokens(values, matched)
    groups = group_ends(values, matched, inert)
    return [
        t.line for i, t in enumerate(ts)
        if i not in inert and t.start in offsets and t.kind == "code" and t.value == "try_get"
        and swallows(values, matched, groups, i)
    ]


def collect(root: Path = ROOT) -> dict[str, list[int]]:
    root = root.resolve()
    inventory = production_inventory(root)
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


def base_count(root: Path, ref: str | None, *, allow_pr_head: bool = False) -> int | None:
    if ref is not None and not ref.strip():
        raise ValueError("empty comparison base ref")
    commit, error = comparison_base(root, local_ref=ref, allow_pr_head=allow_pr_head)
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
    parser = argparse.ArgumentParser(description="Ratchet production try_get call chains that discard errors",
                                     allow_abbrev=False)
    parser.add_argument("--base-ref", default=os.environ.get("TEST_LANE_BASELINE_REF"))
    parser.add_argument("--prune", action="store_true", help="lower a stale count without admitting growth")
    args = parser.parse_args(argv)
    try:
        baseline_path = root / BASELINE
        baseline = parse_baseline(baseline_path.read_text(encoding="utf-8"))
        previous = base_count(root, args.base_ref, allow_pr_head=args.prune)
        raised = previous is not None and baseline > previous
        hits = collect(root)
        actual = sum(map(len, hits.values()))
        if args.prune and not raised and actual < baseline:
            with TemporaryDirectory(dir=baseline_path.parent) as directory:
                temporary = Path(directory) / baseline_path.name
                data = {"schema_version": 1, "count": actual}
                temporary.write_text(json.dumps(data, indent=2) + "\n", encoding="utf-8")
                temporary.chmod(baseline_path.stat().st_mode)
                temporary.replace(baseline_path)
            baseline = actual
    except (OSError, ValueError, RuntimeError) as exc:
        print(f"try_get swallow ratchet ERROR: {exc}", file=sys.stderr)
        return 1
    problems = []
    if actual > baseline:
        problems.append("propagate try_get errors instead of adding fallback chains")
    elif actual < baseline:
        problems.append(f"lower {BASELINE} to {actual}")
    if raised:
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
