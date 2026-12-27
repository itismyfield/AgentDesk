#!/usr/bin/env python3
"""List self-test bundles safe to skip for a known pull-request change set."""

from __future__ import annotations

import argparse
import json
import os
import re
from collections.abc import Mapping
from fnmatch import fnmatchcase
from functools import cache
from pathlib import Path


COMMON_INPUTS = (
    "scripts/ci-script-checks.sh",
    "scripts/ci/checks.d/**",
    "scripts/ci/script_check_inputs.py",
    "scripts/ci/script_check_gate.py",
    "scripts/ci/script_check_timing.sh",
    ".github/workflows/**",
)
SCRIPT_TEST_INPUTS = ("scripts/**", "tests/**")
RUST_SCAN_INPUTS = (
    "src/**",
    "Cargo.toml",
    "scripts/rust_lex.py",
    "scripts/rust_cfg.py",
    "scripts/rust_production.py",
    "scripts/generate_inventory_docs.py",
    "scripts/test_only_module_skip_pin.py",
    "scripts/ci/rust_test_sources.py",
    "scripts/ci/clippy_diff.py",
)

INPUT_GROUPS = {"@script-tests": SCRIPT_TEST_INPUTS}
CHECKS_DIR = Path(__file__).resolve().parent / "checks.d"
REGISTRATION = re.compile(r'^if run_check [a-z][a-z0-9]* "([^"]*)"; then$', re.MULTILINE)
DECLARATION = re.compile(r"^# self-test-inputs:((?: \S+)+)$", re.MULTILINE)


def declared_self_tests(checks_dir: Path = CHECKS_DIR) -> dict[str, tuple[str, ...]]:
    declared = {}
    for path in sorted(checks_dir.glob("*.sh")):
        text = path.read_text(encoding="utf-8")
        if inputs := DECLARATION.search(text):
            match = REGISTRATION.search(text)
            if match is None:
                raise ValueError(f"{path}: self-test declaration without a registration")
            declared[match.group(1)] = tuple(
                item for token in inputs.group(1).split() for item in INPUT_GROUPS.get(token, (token,)))
    return declared


SELF_TEST_INPUTS = declared_self_tests()

SOURCE_SCAN_INPUTS: dict[str, tuple[str, ...]] = {
    "Destructive call-site per-file ratchet (#5071 T3-A4)": (
        "scripts/check_destructive_call_site_ratchet.py",
        "scripts/ci/tmux_boundary.py",
        "scripts/destructive_call_site_baseline.json",
        "tests/test_destructive_call_site_ratchet.py",
        *RUST_SCAN_INPUTS,
    ),
    "Dependency crate test-only cfg ratchet": (
        "scripts/check_crate_cfg_test.py",
        "scripts/crate_cfg_test_baseline.txt",
        "scripts/production_cfg_baseline.json",
        "scripts/crate_split/cfg_test_attach.tsv",
        "crates/**",
        *RUST_SCAN_INPUTS,
    ),
    "Production-only Rust cfg ratchet (#9106)": (
        "scripts/check_cfg_not_test_ratchet.py",
        "scripts/cfg_not_test_baseline.json",
        "scripts/ci/rust_include_reads.py",
        *RUST_SCAN_INPUTS,
    ),
    "Config snapshot disk-reader zero guard": (
        "scripts/check_config_snapshot_readers.py",
        "scripts/config_snapshot_reader_exceptions.json",
        "tests/test_config_snapshot_readers.py",
        "tests/**.rs",
        *RUST_SCAN_INPUTS,
    ),
    "Rust test source wiring and PG classification": (
        "scripts/ci/rust_test_sources.py",
        "scripts/ci/pg_test_classifier.py",
        "scripts/ci/pg_self_exec.py",
        "scripts/ci/workspace_deps.py",
        "tests/**.rs",
        "crates/**",
        *RUST_SCAN_INPUTS,
    ),
}


def changed_files(env: Mapping[str, str]) -> list[str] | None:
    event = env.get("GITHUB_EVENT_NAME") or env.get("GFP_EVENT_NAME")
    if event != "pull_request" or env.get("SCRIPT_CHECK_CHANGES_RESULT") != "success":
        return None
    try:
        paths = json.loads(env.get("SCRIPT_CHECK_CHANGED_FILES", ""))
    except (ValueError, TypeError):
        return None
    if not isinstance(paths, list) or not paths:
        return None
    for path in paths:
        if (not isinstance(path, str) or not path or path.startswith("/")
                or any(char in path for char in "\x00\r\n\t\\")
                or any(part in {"", ".", ".."} for part in path.split("/"))):
            return None
    return paths


def skipped_checks(env: Mapping[str, str]) -> dict[str, tuple[str, ...]]:
    paths = changed_files(env)
    if paths is None:
        return {}
    unique_paths = dict.fromkeys(paths)

    @cache
    def matches(pattern: str) -> bool:
        return any(fnmatchcase(path, pattern) for path in unique_paths)

    if any(map(matches, COMMON_INPUTS)):
        return {}
    return {
        title: COMMON_INPUTS + inputs
        for title, inputs in (SELF_TEST_INPUTS | SOURCE_SCAN_INPUTS).items()
        if not any(map(matches, inputs))
    }


GATE_EXCLUSIONS: dict[str, str] = {}


def gate_skips(env: Mapping[str, str]) -> set[str]:
    import yaml

    skipped = set(skipped_checks(env))
    paths = changed_files(env)
    if paths:
        jobs = yaml.safe_load(Path(".github/workflows/ci-pr.yml").read_text())["jobs"]
        step = next(step for step in jobs["changes"]["steps"] if step.get("id") == "filter")
        patterns = yaml.safe_load(step["with"]["filters"])["dashboard"]
        if not any(fnmatchcase(path, pattern) for path in paths for pattern in patterns):
            skipped.add("dashboard build/test")
    return skipped


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--list-self-tests", action="store_true")
    parser.add_argument("--gate-selection", action="store_true")
    args = parser.parse_args()
    if args.gate_selection:
        skipped = [] if os.environ.get("SCRIPT_CHECK_LIST") else sorted(gate_skips(os.environ))
        print(json.dumps({"excluded": list(GATE_EXCLUSIONS), "skipped": skipped}))
        return
    if args.list_self_tests:
        print("\n".join(SELF_TEST_INPUTS))
        return
    for title, inputs in skipped_checks(os.environ).items():
        print(f"{title}\t{' '.join(inputs)}")


if __name__ == "__main__":
    main()
