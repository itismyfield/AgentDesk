#!/usr/bin/env python3
"""Ratchet Rust dead-code suppressions, including unused/warnings groups."""
import argparse
import json
import os
import re
from collections import Counter
from pathlib import Path
import subprocess
import sys
from tempfile import TemporaryDirectory

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT))
from scripts.check_clippy_allow_ratchet import neutralize_source, rust_attributes, suppression_bodies
BASELINE = ROOT / "scripts/dead_code_allow_occurrences.json"
INNER_BASELINE = ROOT / "scripts/dead_code_inner_allow_occurrences.json"
TOKEN = re.compile(r"(?<![\w:])(?:dead_code|unused|warnings)\b")


def counts(text):
    cleaned, ambiguous = neutralize_source(text)
    attributes, broken = rust_attributes(cleaned)
    total = inner = 0
    for attribute in attributes:
        if "allow" not in attribute and "expect" not in attribute:
            continue
        bodies, bad = suppression_bodies(attribute)
        broken |= bad
        n = sum(bool(TOKEN.search(body)) for body in bodies)
        total += n
        inner += n if attribute.startswith("#!") else 0
    if ambiguous or broken:
        raise ValueError("ambiguous Rust attributes")
    return total, inner


def collect_both(root=ROOT):
    totals, inners = {}, {}
    paths = sorted((root / "src").rglob("*.rs"))
    if not paths:
        raise ValueError("missing Rust source")
    for path in paths:
        name = path.relative_to(root).as_posix()
        for result, n in zip((totals, inners), counts(path.read_text(encoding="utf-8"))):
            if n:
                result[name] = n
    return totals, inners


def validate_baseline(baseline):
    if not isinstance(baseline, dict) or any(not isinstance(k, str) or type(v) is not int or v < 1 for k, v in baseline.items()):
        raise ValueError("invalid baseline")


def problems(actual, baseline, label=""):
    validate_baseline(baseline)
    failures = []
    for path in sorted(actual.keys() | baseline.keys()):
        n, ceiling = actual.get(path, 0), baseline.get(path, 0)
        if n > ceiling:
            failures.append(f"{label}{path}: {n} suppressions exceed {ceiling}")
        elif n < ceiling:
            print(f"NOTE: {label}{path}: {ceiling} -> {n} suppressions")
    return failures


def git(root, *args):
    return subprocess.check_output(["git", "-C", str(root), *args], text=True, stderr=subprocess.PIPE)


def admission_problems(root, base_ref, baseline, inner_baseline):
    base = git(root, "rev-parse", "--verify", "--end-of-options", f"{base_ref}^{{commit}}").strip()
    total_path, inner_path = BASELINE.relative_to(ROOT).as_posix(), INNER_BASELINE.relative_to(ROOT).as_posix()
    admitted = json.loads(git(root, "show", f"{base}:{total_path}"))
    admitted_inner = json.loads(git(root, "show", f"{base}:{inner_path}"))
    validate_baseline(inner_baseline)
    validate_baseline(admitted_inner)
    if inner_baseline.keys() - admitted_inner.keys():
        fields = git(root, "diff", "--find-renames", "--diff-filter=R", "--name-status", "-z",
                     base, "HEAD", "--", "src").split("\0")[:-1]
        for old, new in zip(fields[1::3], fields[2::3], strict=True):
            if old in admitted_inner and old not in inner_baseline and new not in admitted_inner:
                admitted_inner[new] = admitted_inner.pop(old)
    failures = []
    for label, current, previous in (("total", baseline, admitted), ("inner", inner_baseline, admitted_inner)):
        validate_baseline(current)
        validate_baseline(previous)
        # Moving suppressions between files is admitted when the decreases elsewhere cover every increase.
        if label == "total" and sum(current.values()) <= sum(previous.values()):
            continue
        failures.extend(f"{label} baseline {path}: {n} exceeds base allocation {previous.get(path, 0)}"
                        for path, n in current.items() if n > previous.get(path, 0))
    return failures


def main(argv=None, root=ROOT):
    parser = argparse.ArgumentParser()
    parser.add_argument("--base-ref", default=os.environ.get("TEST_LANE_BASELINE_REF"))
    parser.add_argument("--prune", action="store_true")
    args = parser.parse_args(argv)
    try:
        paths = [root / file.relative_to(ROOT) for file in (BASELINE, INNER_BASELINE)]
        baseline, inner_baseline = (json.loads(path.read_text(encoding="utf-8")) for path in paths)
        actual, inner = collect_both(root)
        failures = problems(actual, baseline) + problems(inner, inner_baseline, "inner ")
        if args.base_ref is not None:
            failures += admission_problems(root, args.base_ref, baseline, inner_baseline)
        if args.prune:
            for path, current, limit in zip(paths, (actual, inner), (baseline, inner_baseline)):
                lowered = Counter(current) & Counter(limit)
                if lowered != limit:
                    with TemporaryDirectory(dir=path.parent) as directory:
                        temporary = Path(directory) / path.name
                        temporary.write_text(json.dumps(lowered, indent=2, sort_keys=True) + "\n", encoding="utf-8")
                        temporary.chmod(path.stat().st_mode)
                        temporary.replace(path)
    except (OSError, ValueError, subprocess.CalledProcessError) as error:
        print(f"dead-code suppression ratchet ERROR: {error}")
        return 1
    print(f"dead-code suppression ratchet {'FAIL' if failures else 'PASS'}: {sum(actual.values())}/{sum(baseline.values())}")
    print(f"inner suppression allocation: {sum(inner.values())}/{sum(inner_baseline.values())}")
    for failure in failures:
        print(failure)
    return bool(failures)


if __name__ == "__main__":
    raise SystemExit(main())
