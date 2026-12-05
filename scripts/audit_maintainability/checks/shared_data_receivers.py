"""Cap the number of production functions with an explicit `&SharedData` parameter.

Count named declarations once per source location across workspace crate roots.
Qualified paths, lifetimes, and mutable references count. Type aliases, wrappers,
implicit self receivers, return types, and macro expansions are outside this census.
Use --count to measure the ceiling after removing receivers and lower max_functions.
"""

from __future__ import annotations

import argparse
from itertools import chain
import json
import os
from pathlib import Path
import re
import sys

if __package__ in (None, ""):
    sys.path.insert(0, str(Path(__file__).resolve().parents[2]))

from audit_maintainability.checks.module_layer_gate import _git, resolve_base
from audit_maintainability.rust_accessor_scan import pairs, production_walk, tokens

BASELINE = Path("scripts/audit_maintainability/baselines/shared_data_receivers.json")
DIRECT_REFERENCE = re.compile(r"& (?:' \w+ )?(?:mut )?(?::: )?(?:\w+ :: )*SharedData")


def _top_level(source, delimiters, start, end):
    """Visit signature tokens outside nested groups and generic arguments."""
    angle_depth = 0
    index = start
    while index < end:
        value = source[index].value
        if not angle_depth:
            yield index
        if index in delimiters:
            index = delimiters[index] + 1
            continue
        if value == "<":
            angle_depth += 1
        elif value == ">" and angle_depth:
            angle_depth -= 1
        index += 1


def _is_direct_reference(source, delimiters, start, end, production):
    # A parenthesized type retains its meaning, while a tuple keeps its comma.
    while delimiters.get(start) == end - 1 and source[start].value == "(":
        start += 1
        end -= 1
    if start >= end or source[end - 1].start not in production:
        return False
    parameter_type = " ".join(token.value for token in source[start:end])
    return DIRECT_REFERENCE.fullmatch(parameter_type) is not None


def _has_receiver(source, delimiters, opener, production):
    close = delimiters[opener]
    colon = None
    for index in chain(_top_level(source, delimiters, opener + 1, close), (close,)):
        value = source[index].value
        if value == ":":
            colon = index
        elif value in {",", ")"}:
            if colon is not None and _is_direct_reference(
                source, delimiters, colon + 1, index, production
            ):
                return True
            colon = None
    return False


def _after_function_name(text, source, index):
    # The shared lexer can split non-ASCII names. Read the identifier from its
    # source offset and advance past all tokens belonging to that spelling.
    start = source[index].start
    if text.startswith("r#", start):
        start += 2
    end = start
    while end < len(text) and ("a" + text[end]).isidentifier():
        end += 1
    if not text[start:end].isidentifier():
        return len(source)
    while index < len(source) and source[index].start < end:
        index += 1
    return index


def _count_file(path, production_tokens):
    # The module walk gives us exact production offsets. Use the complete lexer
    # for signature punctuation, which the walk's module tokenizer can omit.
    production = {token.start for token in production_tokens if token.kind == "ident"
                  and token.value in {"fn", "SharedData"}}
    text = path.read_text(encoding="utf-8")
    source = tokens(text)
    delimiters = pairs(source)
    count = 0
    for index in range(len(source) - 2):
        token = source[index]
        if token.value != "fn" or token.start not in production:
            continue
        opener = _after_function_name(text, source, index + 1)
        if opener == len(source):
            continue
        if source[opener].value == "<":
            header = _top_level(source, delimiters, opener, len(source))
            next(header)  # Skip the opening `<` of the generic parameter list.
            opener = next(header, len(source))
        if (
            opener in delimiters and source[opener].value == "("
            and _has_receiver(source, delimiters, opener, production)
        ):
            count += 1
    return count


def count_receivers(repo):
    scanned = production_walk(repo)
    if not scanned.roots:
        raise ValueError("no Rust crate roots found")
    if scanned.error is not None:
        raise scanned.error
    if scanned.failures and scanned.failures[-1]:
        raise ValueError("; ".join(scanned.failures[-1]))
    counts = []
    for path, production in scanned.inventory.source_tokens.items():
        if production and any(token.kind == "ident" and token.value == "SharedData" for token in production):
            count = _count_file(path, production)
            if count:
                counts.append(count)
    return sum(counts), len(counts)


def _parse_baseline(text):
    data = json.loads(text)
    count = data.get("max_functions") if isinstance(data, dict) else None
    if type(count) is not int or count < 0:
        raise ValueError(f"{BASELINE} must set max_functions to a nonnegative integer")
    return count


def _limit(repo):
    limit = _parse_baseline((repo / BASELINE).read_text(encoding="utf-8"))
    base = resolve_base(repo, os.environ)["base"]
    if _git(repo, "ls-tree", base, "--", BASELINE.as_posix()):
        previous = _parse_baseline(_git(repo, "show", f"{base}:{BASELINE.as_posix()}"))
        if limit > previous:
            raise ValueError(f"baseline increased from {previous} to {limit} against the base commit")
    return limit


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--repo", type=Path, default=Path(__file__).resolve().parents[3])
    parser.add_argument("--count", action="store_true", help="measure the current tree without checking the baseline")
    args = parser.parse_args(argv)
    try:
        limit = None if args.count else _limit(args.repo)
        count, files = count_receivers(args.repo)
        print(f"SharedData direct receivers: {count} functions in {files} files")
        if limit is not None and count > limit:
            raise ValueError(f"{count} functions exceed the baseline of {limit}; pass narrower inputs")
    except (OSError, ValueError) as exc:
        print(f"SharedData receiver ratchet: {exc}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
