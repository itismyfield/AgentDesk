#!/usr/bin/env python3
"""Protect writer call-site gate wiring outside ``ci-script-checks.sh``.

The PR ``CI required`` job invokes this checker directly.  Keeping the
checker outside the aggregate script means removal of an aggregate writer
gate or of either tested gate's unittest command is observable even when that
removal would otherwise stop the corresponding wiring test from running.  It
also pins the aggregate invocations of this checker's unittest and the fast
wiring unittest.

This is an exact shell-command contract, not a shell parser.  Only a complete,
unindented executable line counts; comments, echoes, command suffixes, and
duplicates fail closed.  Presence does not prove unconditional execution: a
matching column-zero line can still be nested in shell control flow. The
hardening guard owns the parsed effective-execution contract; this checker pins
the guard's aggregate and external-step assertions so either observer cannot
be removed independently.

It also requires every Python test module that defines a ``unittest.TestCase``
subclass to be named, by dotted module or by path, outside comments in the CI
entry points; a module nobody runs cannot report its own absence.
"""

from __future__ import annotations

import argparse
import ast
import re
import sys
from dataclasses import dataclass
from itertools import chain
from pathlib import Path


CI_SCRIPT = Path("scripts/ci-script-checks.sh")
CHECKS_DIR = Path("scripts/ci/checks.d")
FORBIDDEN_AGGREGATE_TEXT = "--write-baseline"


@dataclass(frozen=True)
class RequiredInvocation:
    label: str
    command: str


REQUIRED_INVOCATIONS = (
    RequiredInvocation(
        "delivery-journal raw-writer gate",
        '"$PYTHON" scripts/check_delivery_journal_raw_writer.py',
    ),
    RequiredInvocation(
        "durable-frontier writer gate",
        '"$PYTHON" scripts/check_durable_frontier_writer_call_sites.py',
    ),
    RequiredInvocation(
        "durable-frontier writer unittest module",
        '"$PYTHON" -m unittest tests.test_durable_frontier_writer_call_sites',
    ),
    RequiredInvocation(
        "intake-outbox done-writer gate",
        '"$PYTHON" scripts/check_intake_outbox_done_writer_call_sites.py',
    ),
    RequiredInvocation(
        "intake-outbox done-writer unittest module",
        '"$PYTHON" -m unittest tests.test_intake_outbox_done_writer_call_sites',
    ),
    RequiredInvocation(
        "destructive call-site ratchet gate",
        '"$PYTHON" scripts/check_destructive_call_site_ratchet.py --check',
    ),
    RequiredInvocation(
        "destructive call-site baseline dirty-worktree guard",
        "git diff --exit-code HEAD -- scripts/destructive_call_site_baseline.json",
    ),
    RequiredInvocation(
        "destructive call-site ratchet unittest module",
        '"$PYTHON" -m unittest tests.test_destructive_call_site_ratchet',
    ),
    RequiredInvocation(
        "config snapshot disk-reader guard",
        '"$PYTHON" scripts/check_config_snapshot_readers.py',
    ),
    RequiredInvocation(
        "config snapshot disk-reader unittest module",
        '"$PYTHON" -m unittest tests.test_config_snapshot_readers',
    ),
    RequiredInvocation(
        "Windows GNU cross compile windows shard registration",
        'if run_check windows "Windows GNU workspace compile"; then',
    ),
    RequiredInvocation(
        "Windows GNU workspace compile entrypoint",
        '"$PYTHON" scripts/ci/windows_cross_check.py',
    ),
    RequiredInvocation(
        "writer gate wiring unittest module",
        '"$PYTHON" -m unittest tests.test_writer_gate_ci_wiring',
    ),
    RequiredInvocation(
        "fast CI wiring unittest module",
        '"$PYTHON" -m unittest tests.test_fast_check_ci_wiring',
    ),
)

REQUIRED_HARDENING_SNIPPETS = (
    '''unless execution_contract(script_check_execution, expected_script_check_execution)
  expected = JSON.generate(canonical_yaml(expected_script_check_execution))
  found = JSON.generate(canonical_yaml(script_check_execution))
  warn "#{path}: Script checks aggregate effective execution changed; expected #{expected}; found #{found}"
  exit 1
end''',
)


def check_text(text: str) -> list[str]:
    """Return contract violations for an aggregate-script snapshot."""
    lines = text.splitlines()
    errors: list[str] = []
    positions: dict[str, int] = {}

    if FORBIDDEN_AGGREGATE_TEXT in text:
        errors.append(
            f"aggregate must not contain {FORBIDDEN_AGGREGATE_TEXT!r}; baseline repins "
            "must remain an explicit reviewed operation"
        )

    for required in REQUIRED_INVOCATIONS:
        matches = [index for index, line in enumerate(lines) if line == required.command]
        if len(matches) != 1:
            errors.append(
                f"{required.label}: expected exactly one executable invocation "
                f"{required.command!r}, found {len(matches)}"
            )
        else:
            positions[required.label] = matches[0]

    ordered_pairs = (
        ("config snapshot disk-reader guard", "config snapshot disk-reader unittest module"),
        ("durable-frontier writer gate", "durable-frontier writer unittest module"),
        ("intake-outbox done-writer gate", "intake-outbox done-writer unittest module"),
        ("destructive call-site ratchet gate", "destructive call-site ratchet unittest module"),
    )
    for gate_label, test_label in ordered_pairs:
        if gate_label in positions and test_label in positions:
            if positions[gate_label] >= positions[test_label]:
                errors.append(f"{gate_label} must run before {test_label}")

    for gate_label, dirty_label in (
        ("destructive call-site ratchet gate", "destructive call-site baseline dirty-worktree guard"),
    ):
        if gate_label in positions and dirty_label in positions:
            if positions[dirty_label] != positions[gate_label] + 1:
                errors.append(f"{dirty_label} must run immediately after {gate_label}")

    return errors


def check_hardening_text(text: str) -> list[str]:
    """Return contract violations for effective-execution assertions."""
    errors: list[str] = []
    for snippet in REQUIRED_HARDENING_SNIPPETS:
        count = text.count(snippet)
        if count != 1:
            errors.append(
                "Script checks effective-execution contract: expected exactly one "
                f"hardening snippet {snippet!r}, found {count}"
            )
    return errors


def _defines_test_case(path: Path) -> bool:
    try:
        tree = ast.parse(path.read_text(encoding="utf-8"), filename=str(path))
    except (OSError, SyntaxError, UnicodeDecodeError):
        return True
    local_cases: set[str] = set()
    for node in ast.walk(tree):
        if not isinstance(node, ast.ClassDef):
            continue
        for base in node.bases:
            name = base.attr if isinstance(base, ast.Attribute) else getattr(base, "id", "")
            if name.endswith("TestCase") or name in local_cases:
                local_cases.add(node.name)
    return bool(local_cases)


def check_test_module_wiring(
    repo_root: Path, *, registry: dict[Path, str] | None = None
) -> list[str]:
    """Return test modules that no CI entry point names outside a comment."""
    ci_files = registry_files(repo_root) if registry is None else []
    ci_files += sorted((repo_root / ".github/workflows").glob("*.yml"))
    ci_files += sorted((repo_root / "tests").glob("*.sh"))
    registered = registry.values() if registry is not None else ()
    remaining = (path.read_text(encoding="utf-8") for path in ci_files if path.is_file())
    # Full-line and whitespace-led trailing comments do not run anything.
    ci_text = "\n".join(
        re.sub(r"(^|\s)#.*$", "", line)
        for source in chain(registered, remaining)
        for line in source.splitlines()
    )
    candidates = sorted((repo_root / "tests").glob("test_*.py"))
    candidates += sorted((repo_root / "scripts").rglob("test_*.py"))
    errors: list[str] = []
    for path in candidates:
        relative = path.relative_to(repo_root).as_posix()
        module = relative.removesuffix(".py").replace("/", ".")
        if not any(
            re.search(rf"(?<![\w.]){re.escape(token)}(?!\w)", ci_text)
            for token in (module, relative)
        ) and _defines_test_case(path):
            errors.append(f"test module {module} is not run by any CI entry point")
    return errors


def registry_files(repo_root: Path) -> list[Path]:
    return [repo_root / CI_SCRIPT, *sorted((repo_root / CHECKS_DIR).glob("*.sh"))]


def check(repo_root: Path) -> list[str]:
    try:
        registry = {
            path: path.read_text(encoding="utf-8") for path in registry_files(repo_root)
        }
    except OSError as error:
        return [f"cannot read {CI_SCRIPT}: {error}"]
    errors = check_text("".join(registry.values()))
    hardening_path = repo_root / Path("scripts/check-ci-runner-hardening.sh")
    try:
        hardening_text = hardening_path.read_text(encoding="utf-8")
    except OSError as error:
        errors.append(f"cannot read scripts/check-ci-runner-hardening.sh: {error}")
    else:
        errors.extend(check_hardening_text(hardening_text))
    errors.extend(check_test_module_wiring(repo_root, registry=registry))
    return errors


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--repo-root",
        type=Path,
        default=Path(__file__).resolve().parents[1],
        help="repository root (defaults to the parent of scripts/)",
    )
    args = parser.parse_args(argv)

    errors = check(args.repo_root.resolve())
    if errors:
        for error in errors:
            print(f"ERROR: writer gate CI wiring: {error}", file=sys.stderr)
        return 1

    print(
        "writer gate CI wiring check passed: "
        f"{len(REQUIRED_INVOCATIONS)} exact aggregate invocations and "
        f"{len(REQUIRED_HARDENING_SNIPPETS)} effective-execution assertions protected; "
        "every TestCase module is wired"
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
