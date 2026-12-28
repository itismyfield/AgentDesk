#!/usr/bin/env python3
"""Validate feature rows and scenario coverage claims."""

from __future__ import annotations

import argparse
import ast
from contextlib import contextmanager
import json
from pathlib import Path
import re
import subprocess
import sys

import yaml

try:
    from scripts.e2e.tui_relay.assertion_registry import ASSERTION_OPTIONS
except ModuleNotFoundError:
    from e2e.tui_relay.assertion_registry import ASSERTION_OPTIONS

ROWS = Path("docs/user-feature-map.rows.yaml")
SCENARIOS = Path("tests/e2e/tui_relay/scenarios")
FEATURE_IDS = (
    "message-delivery", "busy-input", "reaction-display", "cancel-stop",
    "reset-clear", "threads", "dm", "routines", "hc-handoff",
    "effort-model", "campaigns",
)
AXES = {"host": {"hc", "rex"}, "provider": {"claude", "codex"},
        "surface": {"channel", "thread", "dm"}, "state": {"idle", "busy"}}
SOURCES = {"human", "allowed_bot", "legacy_automation"}
QUALIFIERS = {"turn_origin": {"managed", "native"},
              "output_path": {"legacy", "tui_o", "unspecified"}, "input_source": SOURCES,
              "execution_node": {"default", "preferred"}, "ownership": {"unowned", "bound"}}
CELLS = {"claude-hc": ("hc", "claude"), "codex-hc": ("hc", "codex")}
CLASSES = {"live", "fixture", "unsupported-known-gap", "retired"}


class MapError(ValueError):
    """Invalid feature or scenario input."""


def require(ok, message):
    if not ok:
        raise MapError(message)


@contextmanager
def input_context(path):
    try:
        yield
    except (MapError, OSError, UnicodeError, yaml.YAMLError) as error:
        raise MapError(f"{path}: {error}") from error


def nonempty(value):
    return isinstance(value, str) and bool(value.strip())


def string_list(value, label, empty=False):
    require(isinstance(value, list) and (empty or bool(value)), f"schema: nonempty {label} list required")
    require(all(nonempty(v) for v in value) and len(set(value)) == len(value),
            f"schema: duplicate/invalid {label}")
    return set(value)


def tuple_key(app):
    return json.dumps({k: app[k] for k in (*AXES, "qualifiers")},
                      ensure_ascii=False, sort_keys=True, separators=(",", ":"))


def applicable_key(feature_id, app):
    return f"applicable:{feature_id}:{tuple_key(app)}"


def required_key(feature_id, app, operation):
    return f"required:{feature_id}:{tuple_key(app)}:{operation}"


def required_assertions(app):
    result = set(app["required_assertion_ids"])
    if app["surface"] == "thread":
        result.add("surface_thread_observed")
    if app["state"] == "busy":
        result.add("state_busy_observed")
    return result


def validate_tuple(app):
    require(isinstance(app, dict), "schema: applicable/claim mapping required")
    for axis, values in AXES.items():
        require(isinstance(app.get(axis), str) and app[axis] in values, f"schema: invalid {axis}")
    qualifiers = app.get("qualifiers")
    require(isinstance(qualifiers, dict) and {"turn_origin", "output_path", "input_source"} <= qualifiers.keys(),
            "schema: turn_origin/output_path/input_source qualifiers required")
    for name, value in qualifiers.items():
        require(name in QUALIFIERS and isinstance(value, str) and value in QUALIFIERS[name],
                f"schema: invalid qualifier/source {name}")


def validate_host_parity(parity, index):
    require(isinstance(parity, dict), "schema: host_parity mapping required")
    base = parity.get("base")
    require(isinstance(base, str) and re.fullmatch(r"[0-9a-f]{40}", base),
            "schema: host_parity.base must be a full commit SHA")
    rows = parity.get("rows")
    require(isinstance(rows, list), "schema: host_parity.rows list required")
    groups, seen = set(), set()
    for row in rows:
        require(isinstance(row, dict) and "feature_id" in row,
                "schema: host_parity row needs a feature_id (null for additional observations)")
        fid = row["feature_id"]
        require(fid is None or (isinstance(fid, str) and fid in index),
                "schema: unknown feature ID in host_parity")
        for field in ("scope", "tmux", "herdr", "verdict", "owner", "evidence"):
            require(nonempty(row.get(field)), f"schema: host_parity {fid}.{field} required")
        key = (fid, row["scope"].strip())
        require(key not in seen, f"schema: duplicate host_parity scope {key}")
        seen.add(key)
        verdict = row["verdict"]
        require(verdict in {"같음", "다름", "불가피"}, f"schema: invalid verdict for {key}")
        if verdict == "다름":
            require(re.search(r"(?<!\w)#[1-9][0-9]*", row["owner"]),
                    f"schema: host_parity {key} needs an owner issue")
        if verdict == "불가피":
            require(nonempty(row.get("reason")), f"schema: host_parity {key} needs a reason")
            approval = row.get("approval")
            require(approval in ("approved", "unrecorded"), f"schema: host_parity {key} needs approval status")
            if approval == "approved":
                require(nonempty(row.get("approval_evidence")),
                        f"schema: host_parity {key} needs approval_evidence")
        tuples = row.get("coverage_tuples", [])
        require(isinstance(tuples, list), f"schema: host_parity {key} coverage_tuples list required")
        applicable = {tuple_key(app) for app in index[fid]["applicable"]} if fid is not None else set()
        for app in tuples:
            validate_tuple(app)
            require(tuple_key(app) in applicable, f"schema: host_parity {key} needs a registered applicable tuple")
        groups.add(fid)
    require(index.keys() <= groups,
            f"schema: host_parity missing feature IDs: {sorted(index.keys() - groups)}")
    require(None in groups, "schema: host_parity missing additional observations")


def validate_rows(rows):
    require(isinstance(rows, dict) and type(rows.get("schema")) is int and rows["schema"] == 1,
            "schema: rows.schema must be 1")
    features = rows.get("features")
    require(isinstance(features, list) and bool(features), "schema: nonempty feature inventory required")
    index = {}
    for feature in features:
        require(isinstance(feature, dict), "schema: feature mapping required")
        fid = feature.get("feature_id")
        require(nonempty(fid) and fid not in index, "schema: duplicate/invalid feature ID")
        for field in ("title", "visible_contract", "verification", "owner", "chart"):
            require(nonempty(feature.get(field)), f"schema: {fid}.{field} required")
        require(type(feature.get("needs_live", True)) is bool, "needs_live: boolean required")
        string_list(feature.get("test_names", []), "test_names", empty=True)
        apps = feature.get("applicable")
        require(isinstance(apps, list) and bool(apps), f"schema: nonempty applicable inventory for {fid}")
        pending = feature.get("pending_assertions", [])
        require(isinstance(pending, list), "schema: pending_assertions list required")
        pending_ids = set()
        for entry in pending:
            require(isinstance(entry, dict) and all(nonempty(entry.get(k)) for k in ("assertion_id", "issue", "reason")),
                    "schema: pending assertion needs ID/issue/reason")
            require(entry["assertion_id"] not in pending_ids, "schema: duplicate pending assertion")
            pending_ids.add(entry["assertion_id"])
            require(string_list(entry.get("input_sources"), "pending input_sources") <= SOURCES,
                    "schema: invalid pending source")
        source_rules = feature.get("assertion_sources", {})
        require(isinstance(source_rules, dict), "schema: assertion_sources mapping required")
        for operation, sources in source_rules.items():
            require(nonempty(operation) and string_list(sources, "assertion sources") <= SOURCES,
                    "schema: invalid assertion source")
        tuples = set()
        for app in apps:
            validate_tuple(app)
            key = tuple_key(app)
            require(key not in tuples, "schema: duplicate applicable tuple/qualifiers")
            tuples.add(key)
            string_list(app.get("required_assertion_ids"), "required assertion IDs")
            missing = required_assertions(app) - ASSERTION_OPTIONS.keys()
            require(missing <= pending_ids, f"schema: unsupported required assertion needs pending reason: {sorted(missing - pending_ids)}")
        index[fid] = feature
    validate_host_parity(rows.get("host_parity"), index)
    return index


class UniqueKeyLoader(yaml.SafeLoader):
    def construct_mapping(self, node, deep=False):
        require(len({key.value for key, _ in node.value}) == len(node.value),
                f"schema: duplicate key at line {node.start_mark.line + 1}")
        return super().construct_mapping(node, deep)


def load_yaml(path):
    return yaml.load(path.read_text(encoding="utf-8"), UniqueKeyLoader)


def validate_test_sources(root, index):
    definitions = {}
    for feature in index.values():
        for coordinate in feature.get("test_names", []):
            relative, separator, name = coordinate.partition("::")
            path = Path(relative)
            require(separator and not path.is_absolute() and ".." not in path.parts,
                    "test: repo-relative file::test_name required")
            source = (root / path).resolve()
            require(source.is_relative_to(root) and source.is_file() and path.suffix in {".py", ".rs"},
                    f"test: missing or invalid source {relative}")
            if source not in definitions:
                text = source.read_text(encoding="utf-8")
                if path.suffix == ".py":
                    names = set()
                    def collect(node, prefix=""):
                        for child in node.body:
                            if isinstance(child, ast.ClassDef):
                                collect(child, prefix + child.name + ".")
                            elif isinstance(child, (ast.FunctionDef, ast.AsyncFunctionDef)) and child.name.startswith("test_"):
                                names.add(prefix + child.name)
                    try:
                        collect(ast.parse(text))
                    except SyntaxError as exc:
                        raise MapError(f"test: invalid Python source {relative}") from exc
                else:
                    names = set(re.findall(
                        r"(?m)^\s*#\[(?:\w+::)*test(?:\([^\]]*\))?\]\s*"
                        r"(?:#\[[^\]]*\]\s*|//[^\n]*\n\s*)*(?:async\s+)?fn\s+(\w+)\s*\(", text))
                definitions[source] = names
            require(name in definitions[source], f"test: definition not found: {coordinate}")


def git(root, *args):
    result = subprocess.run(["git", "-C", str(root), *args], text=True, capture_output=True)
    require(result.returncode == 0, f"base: git {' '.join(args[:1])} failed: {result.stderr.strip()}")
    return result.stdout


def base_rows(root, base_ref):
    require(nonempty(base_ref), "base: explicit base ref required")
    commit = git(root, "rev-parse", "--verify", f"{base_ref}^{{commit}}").strip()
    present = git(root, "ls-tree", "--name-only", commit, "--", str(ROWS)).strip()
    if not present:
        print("bootstrap: valid base commit has no feature rows")
        return {"features": []}
    return yaml.safe_load(git(root, "show", f"{commit}:{ROWS}"))


def inventory_keys(rows):
    result = set()
    for feature in rows["features"]:
        fid = feature["feature_id"]
        result.add(f"feature:{fid}")
        for app in feature["applicable"]:
            result.add(applicable_key(fid, app))
            result.update(required_key(fid, app, op) for op in required_assertions(app))
    return result


def check_ratchet(rows, baseline):
    reasons = rows.get("removal_reasons", [])
    require(isinstance(reasons, list), "ratchet: removal_reasons list required")
    by_key = {}
    for entry in reasons:
        require(isinstance(entry, dict) and nonempty(entry.get("key")) and nonempty(entry.get("reason")),
                "ratchet: exact removal key and reason required")
        require(entry["key"] not in by_key, "ratchet: duplicate removal key")
        by_key[entry["key"]] = entry["reason"]
    current = inventory_keys(rows)
    try:
        removed = inventory_keys(baseline) - current
        if not removed:
            return
        old = baseline.get("removal_reasons", [])
        old_keys = {entry["key"] for entry in old}
        old_reasons = {entry["reason"] for entry in old}
    except (KeyError, TypeError) as exc:
        raise MapError(f"base: cannot compare feature removals: {exc}") from exc
    for key in sorted(removed):
        require(key in by_key and key not in old_keys and by_key[key] not in old_reasons,
                f"ratchet: new removal_reason required for {key}")


def validate_claim(claim, scenario, index):
    validate_tuple(claim)
    fid = claim.get("feature_id")
    require(isinstance(fid, str) and fid in index, "schema: unknown feature ID in claim")
    key = tuple_key(claim)
    feature = index[fid]
    apps = {tuple_key(app): app for app in feature["applicable"]}
    require(key in apps, f"schema: claim outside applicable tuple: {fid}")
    cells = scenario.get("cells", [])
    require(isinstance(cells, list) and all(isinstance(c, str) for c in cells), "cells: list required")
    pairs = {CELLS[c] for c in cells if c in CELLS}
    require((claim["host"], claim["provider"]) in pairs, "cells: claim host/provider outside explicit TUI cells")
    operations = string_list(claim.get("assertion_ids"), "claim assertion IDs")
    assertions = scenario.get("assertions", [])
    require(isinstance(assertions, list) and all(isinstance(a, dict) for a in assertions), "assertion: mappings required")
    actions = set()
    for entry in assertions:
        keys = set(entry) - {"requires_feature"}
        require(len(keys) == 1, "assertion: exactly one action per entry required")
        actions.update(keys)
    require(operations <= actions & ASSERTION_OPTIONS.keys(),
            "assertion: claim IDs outside YAML actions / exported registry intersection")
    required = required_assertions(apps[key])
    require(required <= operations, f"required witness/assertion missing: {sorted(required - operations)}")
    source = claim["qualifiers"]["input_source"]
    rules = feature.get("assertion_sources", {}).copy()
    for pending in feature.get("pending_assertions", []):
        op = pending["assertion_id"]
        rules[op] = set(rules.get(op, SOURCES)) & set(pending["input_sources"])
    require(all(source in rules.get(op, SOURCES) for op in required), "source: assertion is inapplicable to input_source")
    return fid, key


def scenario_claims(root, index):
    covered = set()
    ids = set()
    paths = sorted((root / SCENARIOS).glob("*.yaml")) + sorted((root / SCENARIOS / "retired").glob("*.yaml"))
    for path in paths:
        with input_context(path.relative_to(root)):
            scenario = load_yaml(path)
            require(isinstance(scenario, dict) and nonempty(scenario.get("id")), "schema: scenario ID required")
            sid = scenario["id"]
            require(sid not in ids, "schema: duplicate scenario ID")
            ids.add(sid)
            category = scenario.get("coverage_class")
            retired = path.parent.name == "retired" or category == "retired"
            require(isinstance(category, str) and category in CLASSES, "schema: invalid scenario coverage_class")
            metadata = scenario.get("feature_coverage")
            if metadata is None:
                continue
            require(isinstance(metadata, dict) and type(metadata.get("schema")) is int and metadata["schema"] == 1,
                    "schema: feature_coverage.schema must be 1")
            entries = metadata.get("claims", [])
            refs = metadata.get("references", [])
            require(isinstance(entries, list), "schema: claims list required")
            require(isinstance(refs, list), "reference: list required")
            require(bool(entries or refs), "schema: nonempty claims or references required")
            referenced = set()
            for reference in refs:
                require(isinstance(reference, dict), "reference: mapping required")
                fid = reference.get("feature_id")
                require(isinstance(fid, str) and fid in index and fid not in referenced,
                        "reference: unknown or duplicate feature")
                require(nonempty(reference.get("scope")), "reference: explicit partial scope required")
                require(reference.get("needs_live") is True, "reference: needs_live must be true")
                referenced.add(fid)
            seen = set()
            for claim in entries:
                fid, key = validate_claim(claim, scenario, index)
                require((fid, key) not in seen, "schema: duplicate feature claim")
                seen.add((fid, key))
                if category == "live" and not retired:
                    require(scenario.get("agent_mode") == "real_live", "class: live claims need real_live agent_mode")
                    require(not scenario.get("skip_reason"), "class: skipped/known-gap scenario cannot cover live")
                    steps = scenario.get("steps", [])
                    require(isinstance(steps, list) and all(isinstance(step, dict) for step in steps),
                            "class: steps must be a list of mappings")
                    fixture = str(scenario.get("execution") or "").strip().lower() in {"fixture", "local_fixture"}
                    fixture = fixture or any("replay_fixture" in step or "fixture_followup_probe" in step for step in steps)
                    require(not fixture, "class: fixture execution cannot cover live")
                    input_steps = {"send_prompt", "send_discord_prompt", "deliver_prompt", "send_provider_hold_prompt",
                                   "send_timed_response_prompt", "send_prompts_concurrent", "local_control_then_prompt"}
                    contact = any(input_steps & step.keys() for step in steps)
                    require(contact, "class: live claim needs an executable provider input step")
                    require(not any(op.startswith("fixture_") for op in claim["assertion_ids"]),
                            "class: fixture assertion cannot cover live")
                    covered.add((fid, key))
    return covered


def validate(root: Path, base_ref: str):
    root = root.resolve()
    with input_context(ROWS):
        rows = load_yaml(root / ROWS)
        index = validate_rows(rows)
        require(set(FEATURE_IDS) <= index.keys(), "schema: required initial feature inventory incomplete")
        validate_test_sources(root, index)
    with input_context(f"{base_ref}:{ROWS}"):
        baseline = base_rows(root, base_ref)
    check_ratchet(rows, baseline)
    covered = len(scenario_claims(root, index))
    applicable = sum(len(feature["applicable"]) for feature in index.values())
    print(f"user feature map: applicable={applicable} covered={covered} missing={applicable - covered}")


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--validate", action="store_true", required=True, help="validate rows and scenario claims")
    parser.add_argument("--base-ref", required=True, help="compare removals against this commit")
    parser.add_argument("--root", type=Path, default=Path(__file__).resolve().parents[1])
    args = parser.parse_args(argv)
    try:
        validate(args.root, args.base_ref)
        return 0
    except (MapError, OSError, yaml.YAMLError) as exc:
        print(f"user feature map: {exc}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    sys.exit(main())
