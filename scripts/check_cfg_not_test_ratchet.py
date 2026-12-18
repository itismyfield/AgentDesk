from __future__ import annotations

import argparse
import json
import os
from collections import Counter
from itertools import product
from pathlib import Path, PurePosixPath
from tempfile import TemporaryDirectory

from ci.rust_include_reads import git_bytes, read_blobs
from rust_lex import CODE, LITERAL, ParseError, literal_content, pairs, tokens

ROOT = Path(__file__).resolve().parents[1]
BASELINE = "scripts/cfg_not_test_baseline.json"
TEST = ("test", None)
SUPPORT = ("feature", "test-support")
BUILDS = ((True, False), (False, True), (True, True))


def arguments(words, ends, start, end):
    args = []
    item = index = start
    while index < end:
        if words[index].kind == CODE and words[index].value == ",":
            if item == index:
                raise ParseError("empty cfg argument")
            args.append((item, index))
            item = index + 1
        index = ends.get(index, index) + 1
    if item < end:
        args.append((item, end))
    return args


def predicate(words, ends, start, end):
    name = words[start].value
    size = end - start
    if words[start].kind != CODE or not name.isidentifier():
        raise ParseError("expected cfg predicate name")
    if size == 1:
        return ("literal", name == "true") if name in {"true", "false"} else ("atom", (name, None))
    if size == 3 and words[start + 1].value == "=" and words[start + 2].kind == LITERAL:
        return ("atom", (name, literal_content(words[start + 2].value, strict=True)))
    if words[start + 1].value == "(" and ends.get(start + 1) == end - 1:
        if name not in {"all", "any", "not"}:
            return ("atom", (name, tuple((word.kind, word.value) for word in words[start + 2:end - 1])))
        children = tuple(predicate(words, ends, *arg) for arg in arguments(words, ends, start + 2, end - 1))
        if name != "not" or len(children) == 1:
            return (name, children)
    raise ParseError("invalid cfg predicate")


def attribute(words, ends, start, end):
    name = words[start].value
    if words[start].kind != CODE or name not in {"cfg", "cfg_attr"}:
        return ("literal", True)
    if start + 1 >= end or words[start + 1].value != "(" or ends.get(start + 1) != end - 1:
        raise ParseError("invalid cfg attribute")
    args = arguments(words, ends, start + 2, end - 1)
    if not args or (name == "cfg" and len(args) != 1):
        raise ParseError("invalid cfg attribute arguments")
    condition = predicate(words, ends, *args[0])
    if name == "cfg":
        return condition
    gates = tuple(attribute(words, ends, *arg) for arg in args[1:])
    return ("any", (("not", (condition,)), ("all", gates)))


def atoms(gate):
    operation, value = gate
    if operation == "atom":
        yield value
    elif operation != "literal":
        for child in value:
            yield from atoms(child)


def active(gate, values):
    operation, value = gate
    if operation == "atom":
        return values[value]
    if operation == "literal":
        return value
    children = (active(child, values) for child in value)
    if operation == "not":
        return not next(children)
    return all(children) if operation == "all" else any(children)


def excludes_testing(gate):
    predicates = set(atoms(gate))
    if not predicates.intersection({TEST, SUPPORT}):
        return False
    other = sorted(predicates - {TEST, SUPPORT}, key=repr)
    if len(other) > 12:
        raise ParseError("too many independent cfg predicates to classify")
    for bits in product((False, True), repeat=len(other)):
        values = dict(zip(other, bits))
        values[TEST] = values[SUPPORT] = False
        if not active(gate, values):
            continue
        for test, support in BUILDS:
            values[TEST], values[SUPPORT] = test, support
            if not active(gate, values):
                return True
    return False


def attribute_at(words, ends, index):
    if index + 2 >= len(words) or words[index].kind != CODE or words[index].value != "#":
        return None
    inner = words[index + 1].value == "!"
    opening = index + 1 + int(inner)
    if words[opening].value != "[":
        return None
    return opening, ends[opening], inner


def sites(source):
    if "cfg" not in source or ("not" not in source and "cfg_attr" not in source):
        return []
    words = tokens(source)
    ends = pairs(words)
    found = []
    index = 0
    while index < len(words):
        if words[index].value == "stringify" and index + 2 in ends and words[index + 1].value == "!":
            index = ends[index + 2] + 1
            continue
        span = attribute_at(words, ends, index)
        if span is None:
            index += 1
            continue
        inner = span[2]
        gates = []
        first = None
        while span is not None and span[2] == inner:
            opening, end, inner = span
            if opening + 1 < end and words[opening + 1].value in {"cfg", "cfg_attr"}:
                first = first or words[index].line
                gates.append(attribute(words, ends, opening + 1, end))
            index = end + 1
            span = attribute_at(words, ends, index)
        if gates and excludes_testing(("all", tuple(gates))):
            found.append(first)
    return found


def source_sites(sources):
    found = {}
    for path, source in sources.items():
        try:
            if lines := sites(source):
                found[path] = lines
        except (ParseError, RecursionError) as error:
            raise ValueError(f"{path}: {error}") from error
    return found


def valid_source_path(path):
    name = PurePosixPath(path)
    return (name.parts[:1] == ("src",) and name.suffix == ".rs" and ".." not in name.parts
            and path == name.as_posix() and not any(ord(c) < 32 for c in path))


def unique_entries(pairs_list):
    data = dict(pairs_list)
    if len(data) != len(pairs_list):
        raise ValueError(f"duplicate path in {BASELINE}")
    return data


def parse_baseline(text):
    data = json.loads(text, object_pairs_hook=unique_entries)
    if not isinstance(data, dict) or any(
        not valid_source_path(path) or type(count) is not int or count < 1 for path, count in data.items()
    ):
        raise ValueError(f"invalid per-file counts in {BASELINE}")
    return Counter(data)


def admitted(root, ref):
    sha = git_bytes(str(root), "rev-parse", "--verify", "--end-of-options", f"{ref}^{{commit}}").decode().strip()
    if git_bytes(str(root), "ls-tree", "--name-only", sha, "--", BASELINE).strip():
        return parse_baseline(git_bytes(str(root), "show", f"{sha}:{BASELINE}"))
    entries = git_bytes(str(root), "ls-tree", "-r", "-z", "--full-tree", sha, "--", "src").decode().split("\0")
    files = []
    for entry in filter(None, entries):
        meta, path = entry.split("\t", 1)
        if not path.endswith(".rs"):
            continue
        if not valid_source_path(path) or meta.split()[0] not in {"100644", "100755"}:
            raise ValueError(f"not a tracked Rust source file: {path}")
        files.append(path)
    if not files:
        raise ValueError(f"missing Rust source in {ref}")
    return Counter({path: len(lines) for path, lines in source_sites(read_blobs(str(root), sha, files)).items()})


def findings(current, baseline, previous, *, require_fresh):
    for path in sorted(current.keys() | baseline.keys()):
        lines = current.get(path, [])
        count, cap = len(lines), baseline[path]
        if count > cap:
            coordinates = ",".join(map(str, lines))
            yield f"{path}:{coordinates}: production-only cfg increased {cap} -> {count}"
        elif require_fresh and count < cap:
            yield f"{path}: stale production-only cfg baseline {cap} -> {count}"
    for path in sorted(baseline - previous):
        yield f"{path}: production-only cfg baseline increased {previous[path]} -> {baseline[path]}"


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--base-ref", default=os.environ.get("TEST_LANE_BASELINE_REF") or "HEAD^1")
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--measure", action="store_true")
    mode.add_argument("--prune", action="store_true", help="lower stale per-file counts without admitting growth")
    args = parser.parse_args()
    try:
        paths = sorted((ROOT / "src").rglob("*.rs"))
        if not paths:
            raise ValueError("missing Rust source")
        sources = {}
        for path in paths:
            if path.is_symlink():
                raise ValueError(f"not a regular Rust source file: {path.relative_to(ROOT)}")
            sources[path.relative_to(ROOT).as_posix()] = path.read_text(encoding="utf-8")
        current = source_sites(sources)
        counts = Counter({path: len(lines) for path, lines in current.items()})
        if args.measure:
            print(json.dumps(counts, sort_keys=True, indent=2))
            return 0
        path = ROOT / BASELINE
        baseline = parse_baseline(path.read_text(encoding="utf-8"))
        previous = admitted(ROOT, args.base_ref)
        if args.prune and baseline <= previous and baseline - counts:
            baseline &= counts
            with TemporaryDirectory(dir=path.parent) as directory:
                temporary = Path(directory) / path.name
                temporary.write_text(json.dumps(baseline, sort_keys=True, indent=2) + "\n", encoding="utf-8")
                temporary.chmod(path.stat().st_mode)
                temporary.replace(path)
        errors = list(findings(current, baseline, previous,
                               require_fresh=os.environ.get("GFP_EVENT_NAME") != "pull_request"))
    except (OSError, ValueError, RuntimeError) as error:
        print(f"production-only cfg ratchet ERROR: {error}")
        return 1
    print(f"production-only cfg ratchet {'FAIL' if errors else 'PASS'}: {counts.total()}/{baseline.total()}")
    if errors:
        print(*errors, sep="\n")
        if baseline - counts:
            print("After removing gates, lower counts with python3 scripts/check_cfg_not_test_ratchet.py --prune")
    return int(bool(errors))


if __name__ == "__main__":
    raise SystemExit(main())
