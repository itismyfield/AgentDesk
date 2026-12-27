#!/usr/bin/env python3
"""Generate approved accessor sites; subsequent updates only reduce or relabel."""
from __future__ import annotations

import argparse
from collections import Counter, defaultdict
import io
import json
import os
from pathlib import Path
import re
import sys
import subprocess
import tarfile
from tempfile import TemporaryDirectory

SCRIPTS = Path(__file__).resolve().parents[2]
if str(SCRIPTS) not in sys.path:
    sys.path.insert(0, str(SCRIPTS))

from audit_maintainability.checks.low_level_accessors import RULES, compare, identity, scan

DIRECTORY = Path("scripts/audit_maintainability/baselines/generated/low_level_accessors")


def _header(rule):
    return {"schema_version": 1, "rule": rule, "accessor": RULES[rule]["accessor"],
            "owned_paths": list(RULES[rule]["owned_paths"])}


def encode(rule, rows):
    # One site per line keeps the generated approval diff reviewable.
    head = json.dumps(_header(rule), ensure_ascii=False, sort_keys=True)[:-1]
    sites = ",\n".join("    " + json.dumps(r, sort_keys=True) for r in sorted(rows, key=identity))
    return head + ', "sites": [\n' + sites + "\n]}\n"


def load_baselines(repo):
    result = []
    for rule in sorted(RULES):
        path = repo / DIRECTORY / (rule + ".json")
        payload = json.loads(path.read_text("utf-8"))
        if not isinstance(payload, dict):
            raise ValueError(f"invalid baseline object: {rule}")
        if {k: payload.get(k) for k in _header(rule)} != _header(rule):
            raise ValueError(f"baseline rule/owner metadata mismatch: {rule}")
        sites = payload.get("sites")
        if not isinstance(sites, list):
            raise ValueError(f"invalid baseline sites: {rule}")
        seen = set()
        for row in sites:
            if (not isinstance(row, dict) or row.get("rule") != rule
                    or row.get("accessor") != RULES[rule]["accessor"]
                    or row.get("owned_paths") != list(RULES[rule]["owned_paths"])
                    or not isinstance(row.get("path"), str) or not row["path"].startswith("src/")
                    or not isinstance(row.get("enclosing_fn"), str)
                    or not isinstance(row.get("normalized_hash"), str)
                    or not re.fullmatch(r"[0-9a-f]{64}", row["normalized_hash"])
                    or type(row.get("count")) is not int or row["count"] < 1
                    or type(row.get("line")) is not int or row["line"] < 1):
                raise ValueError(f"invalid baseline site: {rule}")
            if identity(row) in seen:
                raise ValueError(f"duplicate baseline site: {rule}")
            seen.add(identity(row))
        result.extend(sites)
    return sorted(result, key=identity)


def write_baselines(repo, rows, rules=RULES):
    grouped = defaultdict(list)
    for row in rows:
        grouped[row["rule"]].append(row)
    directory = repo / DIRECTORY
    directory.mkdir(parents=True, exist_ok=True)
    for rule in sorted(rules):
        path = directory / (rule + ".json")
        path.write_text(encode(rule, grouped[rule]), "utf-8")


def _read_blobs(repo, oids):
    data = subprocess.check_output(["git", "-C", str(repo), "cat-file", "--batch"],
                                   input="".join(oid + "\n" for oid in oids).encode(), stderr=subprocess.PIPE)
    texts, cursor = [], 0
    for oid in oids:
        end = data.index(b"\n", cursor)
        observed, kind, size = data[cursor:end].decode().split()
        if observed != oid or kind != "blob":
            raise ValueError("invalid base baseline blob")
        start = end + 1
        cursor = start + int(size) + 1
        if data[cursor - 1:cursor] != b"\n":
            raise ValueError("truncated base baseline blob")
        texts.append(data[start:cursor - 1].decode("utf-8"))
    if cursor != len(data):
        raise ValueError("unexpected base baseline bytes")
    return texts


def _scan_ref(repo, ref):
    with TemporaryDirectory() as directory:
        tree = subprocess.check_output(["git", "-C", str(repo), "archive", ref], stderr=subprocess.PIPE)
        with tarfile.open(fileobj=io.BytesIO(tree)) as archive:
            archive.extractall(directory, filter="data",
                               members=[m for m in archive if m.name.endswith((".rs", ".toml"))])
        return scan(Path(directory))


def baseline_growth(repo, rows, *, base_ref=None):
    """Reject hand-edited approval growth against the PR base as well as generator growth."""
    if not (repo / ".git").exists():
        return []
    def git(*args):
        return subprocess.check_output(["git", "-C", str(repo), *args], text=True, stderr=subprocess.PIPE).strip()
    try:
        base = base_ref or os.environ.get("GFP_BASE_SHA") or git("merge-base", "HEAD", "origin/main")
        entries = {}
        for row in git("ls-tree", "-r", "-z", base, "--", str(DIRECTORY)).split("\0"):
            if row:
                metadata, path = row.split("\t", 1)
                entries[path] = metadata.split()
        if not entries:
            return []
        if any(kind != "blob" for _, kind, _ in entries.values()):
            return ["invalid PR base accessor file"]
        old = []
        new_rules = set(RULES)
        for path, text in zip(entries, _read_blobs(repo, [entry[2] for entry in entries.values()])):
            payload = json.loads(text)
            rule = Path(path).stem
            if path != str(DIRECTORY / (rule + ".json")) or payload["rule"] != rule:
                return ["invalid PR base accessor rule"]
            if rule not in RULES:
                if payload["sites"] != []:
                    return ["cannot remove an accessor rule with approved sites"]
                continue
            new_rules.remove(rule)
            header = _header(rule)
            owners = header.pop("owned_paths")
            if (any(payload.get(k) != v for k, v in header.items())
                    or not set(owners).issubset(payload["owned_paths"])):
                return ["PR base accessor changed or owner scope widened"]
            old.extend(payload["sites"])
        if any(row["rule"] in new_rules for row in rows):
            old.extend(row for row in _scan_ref(repo, base) if row["rule"] in new_rules)
        def counts(sites):
            result = Counter()
            for row in sites:
                key = identity(row) if row["rule"] in new_rules else (row["rule"], row["normalized_hash"])
                result[key] += row["count"]
            return result
        before, after = counts(old), counts(rows)
        return [f"approval baseline grew against PR base: {key}" for key in sorted(after) if after[key] > before[key]]
    except (subprocess.CalledProcessError, OSError, ValueError, KeyError, TypeError) as exc:
        return [f"cannot verify accessor baseline PR base: {exc}"]


def _relabel_mapping(old, new):
    old_groups, new_groups = defaultdict(list), defaultdict(list)
    for rows, groups in ((old, old_groups), (new, new_groups)):
        for row in rows:
            groups[(row["rule"], row["normalized_hash"])].append(
                {"path": row["path"], "enclosing_fn": row["enclosing_fn"], "count": row["count"]})
    return [{"rule": key[0], "normalized_hash": key[1], "old": old_groups[key], "new": new_groups[key]}
            for key in sorted(old_groups) if old_groups[key] != new_groups[key]]


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--repo", type=Path, default=SCRIPTS.parent)
    mode = parser.add_mutually_exclusive_group(required=True)
    for name in ("initialize", "reduce", "relabel", "check-baseline"):
        mode.add_argument("--" + name, action="store_true")
    args = parser.parse_args(argv)
    try:
        rows = scan(args.repo)
        rules = list(RULES)
        if args.initialize:
            rules = [rule for rule in RULES if not (args.repo / DIRECTORY / (rule + ".json")).exists()]
            if not rules:
                raise ValueError("initial baseline already exists; use --reduce or --relabel")
        else:
            accepted = load_baselines(args.repo)
            errors = compare(accepted, rows, relabel=args.relabel)
            errors += baseline_growth(args.repo, rows if args.reduce else accepted)
            if args.check_baseline:
                errors += compare(rows, accepted)
            if errors:
                raise ValueError("; ".join(errors))
            if args.relabel:
                print(json.dumps({"relabel": _relabel_mapping(accepted, rows)}, sort_keys=True))
            if args.check_baseline:
                print(f"ACCESSOR_BASELINE_OK sites={sum(r['count'] for r in rows)}")
                return 0
        write_baselines(args.repo, rows, rules)
        print(f"ACCESSOR_BASELINE_WRITTEN sites={sum(r['count'] for r in rows)}")
        return 0
    except (OSError, ValueError, KeyError, TypeError) as exc:
        print(f"accessor baseline: {exc}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    raise SystemExit(main())
