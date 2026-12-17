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
RUST_SCAN_INPUTS = (
    "src/**",
    "Cargo.toml",
    "scripts/rust_lex.py",
    "scripts/rust_cfg.py",
    "scripts/rust_production.py",
    "scripts/generate_inventory_docs.py",
    "scripts/registration_fragments.py",
    "scripts/skip_pin_registry.py",
    "scripts/test_only_module_skip_pin.py",
    "scripts/test_only_module_skip_pin_paths.py",
    "scripts/test_only_module_skip_pin.d/**",
    "scripts/check_durable_frontier_writer_call_sites.py",
    "scripts/check_intake_outbox_done_writer_call_sites.py",
    "scripts/ci/rust_test_sources.py",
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
            match = REGISTRATION.search(text)
            if match is None:
                raise ValueError(f"{path}: self-test declaration without a registration")
            declared[match.group(1)] = tuple(
                item for token in inputs.group(1).split() for item in INPUT_GROUPS.get(token, (token,)))
    return declared


SELF_TEST_INPUTS = declared_self_tests()

SOURCE_SCAN_INPUTS: dict[str, tuple[str, ...]] = {
    "Remote agent mailbox sidecar contracts": (
        "sidecars/remote-agent-mailbox/**", ".nvmrc", "docs/remote-agent-mailbox.md",
        "docs/design/remote-agent-sidecar-cautions.md",
    ),
    "Python source quality": (
        "scripts/ci/python_source_quality.py",
        "scripts/*.py",
        "tests/*.py",
        "scripts/ci/ruff.toml",
        "scripts/ci/mypy.ini",
        "scripts/ci/python-quality-requirements.txt",
        "scripts/ci/ruff-baseline.json",
        "dashboard/eslint-baseline.json",
        "dashboard/eslint.config.mjs",
        "dashboard/scripts/check-hooks.mjs",
        "dashboard/package.json",
        "dashboard/package-lock.json",
        "dashboard/pnpm-lock.yaml",
    ),
    "hrot transition sender surface": (
        "scripts/check_hrot_sender_surface.py",
        "scripts/check_o_shadow_write_zero.py",
        "tests/test_hrot_sender_surface.py",
        *RUST_SCAN_INPUTS,
    ),
    "Destructive call-site per-file ratchet (#5071 T3-A4)": (
        "scripts/check_destructive_call_site_ratchet.py",
        "scripts/destructive_call_site_baseline.json",
        "tests/test_destructive_call_site_ratchet.py",
        *RUST_SCAN_INPUTS,
    ),
    "Durable frontier writer per-file call-site allowlist (#5071)": (
        "scripts/check_durable_frontier_writer_call_sites.py",
        "tests/test_durable_frontier_writer_call_sites.py",
        "tests/test_durable_frontier_writer_cfg_carriers.py",
        *RUST_SCAN_INPUTS,
    ),
    "Input thread mapping census": (
        "scripts/test_input_mapping_census.py",
        *RUST_SCAN_INPUTS,
    ),
    "Dependency crate test-only cfg ratchet": (
        "scripts/check_crate_cfg_test.py",
        "scripts/crate_cfg_test_baseline.txt",
        "scripts/production_cfg_baseline.json",
        "scripts/crate_split/cfg_test_attach.tsv",
        "scripts/crate_split/extract_cfg_test_attach.py",
        "tests/test_crate_cfg_test.py",
        "tests/fixtures/herdr_writer/**",
        "crates/**",
        *RUST_SCAN_INPUTS,
    ),
    "Production-only Rust cfg ratchet (#9106)": (
        "scripts/check_cfg_not_test_ratchet.py",
        "scripts/cfg_not_test_baseline.json",
        "scripts/ci/rust_include_reads.py",
        "tests/test_cfg_not_test_ratchet.py",
        "tests/test_ci_script_checks_registry.py",
        *RUST_SCAN_INPUTS,
    ),
    "TUI O activation and retired panel boot wiring": (
        "scripts/check_tui_o_admission.py",
        "tests/test_check_tui_o_admission.py",
        "scripts/check_p5925_activation.py",
        "tests/test_check_p5925_activation.py",
        "tests/test_retired_panel_boot_wiring.py",
        *RUST_SCAN_INPUTS,
    ),
    "Config snapshot disk-reader zero guard": (
        "scripts/check_config_snapshot_readers.py",
        "scripts/config_snapshot_reader_exceptions.json",
        "scripts/check_writer_gate_ci_wiring.py",
        "tests/test_config_snapshot_readers.py",
        "tests/**.rs",
        *RUST_SCAN_INPUTS,
    ),
    "Dormant boot retirement census": (
        "scripts/check_legacy_supervision_census.py",
        "scripts/prepare_gate_review.py",
        "tests/test_check_legacy_supervision_census.py",
        "tests/test_registration_fragments.py",
        "tests/test_skip_pin_fragments.py",
        *RUST_SCAN_INPUTS,
    ),
    "Intake-outbox done writer per-file call-site allowlist (#5071 T2)": (
        "scripts/check_intake_outbox_done_writer_call_sites.py",
        "scripts/audit_maintainability/**",
        "scripts/ci/pg_self_exec.py",
        "scripts/ci/pg_test_classifier.py",
        "scripts/ci/workspace_deps.py",
        "tests/test_intake_outbox_done_writer_call_sites.py",
        "tests/test_rust_lex.py",
        *RUST_SCAN_INPUTS,
    ),
    "Rust test source wiring and PG classification": (
        "scripts/ci/rust_test_sources.py",
        "scripts/ci/pg_test_classifier.py",
        "scripts/ci/pg_self_exec.py",
        "scripts/ci/workspace_deps.py",
        "scripts/ci/test_wait_allowlist.txt",
        "scripts/ci/test_wait_allowlist.d/**",
        "scripts/ci/wait_allow_entries.py",
        "tests/**.rs",
        "crates/**",
        *RUST_SCAN_INPUTS,
    ),
    "Process-global Mutex<()> poison-recovery gate (#5185)": (
        "scripts/check_test_mutex_poison_recovery.py",
        "tests/test_check_test_mutex_poison_recovery.py",
        "src/**",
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
