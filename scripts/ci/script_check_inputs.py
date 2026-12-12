#!/usr/bin/env python3
"""List self-test bundles safe to skip for a known pull-request change set."""

from __future__ import annotations

import argparse
import json
import os
import re
from collections.abc import Mapping
from fnmatch import fnmatchcase
from pathlib import Path


COMMON_INPUTS = (
    "scripts/ci-script-checks.sh",
    "scripts/ci/checks.d/**",
    "scripts/ci/script_check_inputs.py",
    "scripts/ci/script_check_timing.sh",
    "tests/test_script_check_inputs.py",
    ".github/workflows/**",
    "scripts/ci/generated_artifact_report.py",
)
SCRIPT_TEST_INPUTS = ("scripts/**", "tests/**")
USER_FEATURE_MAP_INPUTS = (
    "docs/user-feature-map.rows.yaml",
    "docs/user-feature-map.md",
    "docs/source-of-truth.md",
    "docs/test-infra.design.md",
    "docs/e2e/multi-provider-e2e.md",
    "tests/e2e/tui_relay/scenarios/**",
    "scripts/e2e/tui_relay/assertion_registry.py",
    "scripts/e2e/run_tui_relay.py",
    "scripts/generate_user_feature_map.py",
    "scripts/ci/user_feature_map_report.py",
    "tests/test_generate_user_feature_map.py",
    "tests/test_user_feature_map_static.py",
    "*.py",
    "*.rs",
)

INPUT_GROUPS = {"@script-tests": SCRIPT_TEST_INPUTS, "@user-feature-map": USER_FEATURE_MAP_INPUTS}
CHECKS_DIR = Path(__file__).resolve().parent / "checks.d"
REGISTRATION = re.compile(r'^if run_check [a-z][a-z0-9]* "([^"]*)"; then$', re.MULTILINE)
DECLARATION = re.compile(r"^# self-test-inputs:((?: \S+)+)$", re.MULTILINE)


def declared_self_tests(checks_dir: Path = CHECKS_DIR) -> dict[str, tuple[str, ...]]:
    declared = {}
    for path in sorted(checks_dir.glob("*.sh")):
        text = path.read_text(encoding="utf-8")
        if inputs := DECLARATION.search(text):
            declared[REGISTRATION.search(text).group(1)] = tuple(
                item for token in inputs.group(1).split() for item in INPUT_GROUPS.get(token, (token,)))
    return declared


SELF_TEST_INPUTS = declared_self_tests()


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
    skipped = {}
    for title, inputs in SELF_TEST_INPUTS.items():
        all_inputs = COMMON_INPUTS + inputs
        if not any(fnmatchcase(path, pattern) for path in paths for pattern in all_inputs):
            skipped[title] = all_inputs
    return skipped


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--list-self-tests", action="store_true")
    args = parser.parse_args()
    if args.list_self_tests:
        print("\n".join(SELF_TEST_INPUTS))
        return
    for title, inputs in skipped_checks(os.environ).items():
        print(f"{title}\t{' '.join(inputs)}")


if __name__ == "__main__":
    main()
