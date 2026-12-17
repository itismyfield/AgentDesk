#!/usr/bin/env python3
"""Maintainability audit harness for AgentDesk (#1282).

Runs the per-rule checks under ``scripts/audit_maintainability/checks/`` and
writes a structured report. Default output is YAML on stdout (sufficient for
``> target/maintainability-audit.yaml``); ``--format`` switches to JSON or
Markdown. ``--write-report`` mirrors the markdown form into
``docs/generated/maintainability-audit.md`` for review.

Stdlib only; Python 3.11+.

Finding severity is authoritative in ``--check`` mode: errors block, warnings
and informational findings remain visible. Baseline checks may diagnose drift,
but they cannot turn a warning into a blocking error. Scanner exceptions fail.

"""

from __future__ import annotations

import argparse
import importlib
import io
import json
import os
import sys
from dataclasses import asdict
from pathlib import Path
from typing import Iterable

# Make the sibling package importable when invoked as a plain script.
_HERE = Path(__file__).resolve().parent
if str(_HERE) not in sys.path:
    sys.path.insert(0, str(_HERE))

from audit_maintainability import parallel  # noqa: E402
from audit_maintainability.checks import CheckSpec  # noqa: E402
from audit_maintainability.common import REPO_ROOT, Finding, run_cache  # noqa: E402

CHECK_MODULES = (
    "audit_maintainability.checks.giant_files",
    "audit_maintainability.checks.giant_file_ratchet",
    "audit_maintainability.checks.parent_test_residue",
    "audit_maintainability.checks.namespace_size_caps",
    "audit_maintainability.checks.route_srp",
    "audit_maintainability.checks.service_server_backflow",
    "audit_maintainability.checks.direct_discord_sends",
    "audit_maintainability.checks.direct_discord_reactions",
    "audit_maintainability.checks.footer_view_writes",
    "audit_maintainability.checks.manual_json_mapping",
    "audit_maintainability.checks.limit_clamp_duplication",
    "audit_maintainability.checks.git_subprocess",
    "audit_maintainability.checks.legacy_sqlite",
    "audit_maintainability.checks.source_of_truth_alias",
    "audit_maintainability.checks.module_layers",
    "audit_maintainability.checks.low_level_accessors",
    "audit_maintainability.checks.duplicate_conditions",
)

DEFAULT_ALLOWLIST_FILE = REPO_ROOT / "scripts" / "audit_allowlist.toml"
DEFAULT_REPORT_PATH = REPO_ROOT / "docs" / "generated" / "maintainability-audit.md"
DEFAULT_YAML_PATH = REPO_ROOT / "target" / "maintainability-audit.yaml"


def load_check_specs() -> list[CheckSpec]:
    specs: list[CheckSpec] = []
    for module_name in CHECK_MODULES:
        module = importlib.import_module(module_name)
        spec = getattr(module, "CHECK", None)
        if not isinstance(spec, CheckSpec):
            raise SystemExit(f"check module {module_name} did not export a CheckSpec")
        specs.append(spec)
    return specs


def load_allowlist(path: Path) -> dict[str, set[str]]:
    """Tiny TOML-ish loader; supports ``key = ["..."]`` arrays per rule.

    Avoids a tomllib dependency on the runtime path so the script works on
    Python <3.11 hosts too. Format is intentionally minimal::

        # comment
        giant_files = [
          "src/services/discord/recovery_engine.rs",
          "src/services/discord/tmux.rs:1255",
        ]

    Entries may be repo-relative paths or path:line findings. Unknown keys are
    kept as-is so the harness can warn on typos if desired.
    """

    if not path.is_file():
        return {}
    try:
        text = path.read_text(encoding="utf-8")
    except OSError:
        return {}
    out: dict[str, set[str]] = {}
    current_key: str | None = None
    in_array = False
    for raw_line in text.splitlines():
        line = _strip_toml_comment(raw_line).strip()
        if not line:
            continue
        if "=" in line and "[" in line and not in_array:
            key = line.split("=", 1)[0].strip()
            current_key = key
            out.setdefault(current_key, set())
            in_array = "]" not in line
            after = line.split("[", 1)[1]
            for token in _extract_strings(after):
                out[current_key].add(token)
            continue
        if in_array and current_key is not None:
            for token in _extract_strings(line):
                out[current_key].add(token)
            if "]" in line:
                in_array = False
                current_key = None
    return out


def _extract_strings(fragment: str) -> Iterable[str]:
    # Naive but safe: pull double-quoted tokens.
    cursor = 0
    while True:
        start = fragment.find('"', cursor)
        if start < 0:
            return
        end = fragment.find('"', start + 1)
        if end < 0:
            return
        yield fragment[start + 1 : end]
        cursor = end + 1


def _strip_toml_comment(line: str) -> str:
    in_string = False
    escaped = False
    for i, ch in enumerate(line):
        if escaped:
            escaped = False
            continue
        if ch == "\\" and in_string:
            escaped = True
            continue
        if ch == '"':
            in_string = not in_string
            continue
        if ch == "#" and not in_string:
            return line[:i]
    return line


def _runner_allowlist(spec: CheckSpec, al: set[str], check_stale: bool) -> set[str]:
    if check_stale or (spec.key == "service_server_backflow" and al):
        return set()
    return al


def _collect_findings(
    specs: list[CheckSpec], runner_allowlists: dict[str, set[str]], jobs: int
) -> dict[str, list[Finding]]:
    """Raw runner output per check; worker output is replayed in check order."""

    if jobs <= 1 or len(specs) <= 1 or not parallel.can_run(specs):
        with run_cache():
            return {spec.key: list(spec.runner(runner_allowlists[spec.key])) for spec in specs}
    outcomes = parallel.collect(specs, runner_allowlists, jobs)
    raw: dict[str, list[Finding]] = {}
    for spec in specs:
        outcome = outcomes[spec.key]
        sys.stdout.write(outcome.stdout)
        sys.stderr.write(outcome.stderr)
        if outcome.error is not None:
            sys.stdout.flush()
            sys.stderr.flush()
            outcome.error.add_note(f"raised in audit worker by `{spec.key}`:\n{outcome.error_traceback}")
            raise outcome.error
        assert outcome.findings is not None
        raw[spec.key] = outcome.findings
    return raw


def run_all(
    specs: list[CheckSpec],
    allowlist: dict[str, set[str]],
    check_stale: bool = False,
    jobs: int = 1,
) -> tuple[dict[str, list[Finding]], dict[str, list[str]]]:
    raw = _collect_findings(specs, {
        spec.key: _runner_allowlist(spec, allowlist.get(spec.key, set()), check_stale)
        for spec in specs
    }, jobs)
    out: dict[str, list[Finding]] = {}
    stale_entries: dict[str, list[str]] = {}
    for spec in specs:
        al = allowlist.get(spec.key, set())
        if spec.key == "service_server_backflow" and al:
            out[spec.key] = [
                Finding(
                    rule=spec.key,
                    severity="error",
                    file="scripts/audit_allowlist.toml",
                    line=None,
                    message=(
                        "service_server_backflow does not support allowlist entries; "
                        "remove the entries so backflow and alias findings stay visible"
                    ),
                ),
                *raw[spec.key],
            ]
            continue
        if not check_stale:
            out[spec.key] = raw[spec.key]
            continue

        all_findings = raw[spec.key]
        used_al = set()
        filtered_findings = []

        for finding in all_findings:
            if spec.key == "module_layers" and finding.severity == "error":
                filtered_findings.append(finding)
                continue
            stable_key = finding.extra.get("allowlist_key")

            covered = False
            if finding.file in al:
                used_al.add(finding.file)
                covered = True
            elif stable_key is not None and stable_key in al:
                used_al.add(stable_key)
                covered = True
            elif finding.line is not None and f"{finding.file}:{finding.line}" in al:
                used_al.add(f"{finding.file}:{finding.line}")
                covered = True

            if not covered:
                filtered_findings.append(finding)

        stale = al - used_al
        if stale:
            stale_entries[spec.key] = sorted(list(stale))

        out[spec.key] = filtered_findings

    return out, stale_entries


def _yaml_escape(value: str) -> str:
    if value == "":
        return '""'
    if any(ch in value for ch in (":", "#", "`", "{", "}", "[", "]", ",", "&", "*", "?", "|", "<", ">", "=", "!", "%", "@", "\\")) or value.strip() != value:
        escaped = value.replace("\\", "\\\\").replace('"', '\\"')
        return f'"{escaped}"'
    return value


def render_yaml(specs: list[CheckSpec], findings: dict[str, list[Finding]]) -> str:
    hard_gate_keys = [spec.key for spec in specs if spec.hard_gate]
    baseline_gate_keys = [spec.key for spec in specs if spec.baseline_gate]
    buf = io.StringIO()
    buf.write("# Generated by scripts/audit_maintainability.py — do not edit by hand.\n")
    buf.write("schema_version: 1\n")
    buf.write(f"hard_gate_enabled: {'true' if hard_gate_keys else 'false'}\n")
    buf.write(f"hard_gate_count: {len(hard_gate_keys)}\n")
    buf.write(f"baseline_gate_count: {len(baseline_gate_keys)}\n")
    buf.write("checks:\n")
    for spec in specs:
        hits = findings.get(spec.key, [])
        buf.write(f"  {spec.key}:\n")
        buf.write(f"    title: {_yaml_escape(spec.title)}\n")
        buf.write(f"    description: {_yaml_escape(spec.description)}\n")
        buf.write(f"    hard_gate: {'true' if spec.hard_gate else 'false'}\n")
        buf.write(f"    baseline_gate: {'true' if spec.baseline_gate else 'false'}\n")
        buf.write(f"    count: {len(hits)}\n")
        buf.write("    findings:\n")
        if not hits:
            buf.write("      []\n")
            continue
        for finding in hits:
            buf.write(f"      - file: {_yaml_escape(finding.file)}\n")
            if finding.line is not None:
                buf.write(f"        line: {finding.line}\n")
            buf.write(f"        severity: {finding.severity}\n")
            buf.write(f"        message: {_yaml_escape(finding.message)}\n")
            if finding.extra:
                buf.write("        extra:\n")
                for k, v in sorted(finding.extra.items()):
                    buf.write(f"          {k}: {_yaml_escape(str(v))}\n")
    return buf.getvalue()


def render_json(specs: list[CheckSpec], findings: dict[str, list[Finding]]) -> str:
    hard_gate_keys = [spec.key for spec in specs if spec.hard_gate]
    baseline_gate_keys = [spec.key for spec in specs if spec.baseline_gate]
    payload = {
        "schema_version": 1,
        "hard_gate_enabled": bool(hard_gate_keys),
        "hard_gate_count": len(hard_gate_keys),
        "baseline_gate_count": len(baseline_gate_keys),
        "checks": {
            spec.key: {
                "title": spec.title,
                "description": spec.description,
                "hard_gate": spec.hard_gate,
                "baseline_gate": bool(spec.baseline_gate),
                "count": len(findings.get(spec.key, [])),
                "findings": [asdict(f) for f in findings.get(spec.key, [])],
            }
            for spec in specs
        },
    }
    return json.dumps(payload, indent=2, ensure_ascii=False) + "\n"


def render_markdown(specs: list[CheckSpec], findings: dict[str, list[Finding]]) -> str:
    hard_gate_keys = [spec.key for spec in specs if spec.hard_gate]
    baseline_gate_keys = [spec.key for spec in specs if spec.baseline_gate]
    buf = io.StringIO()
    buf.write("<!-- Generated by scripts/audit_maintainability.py — do not edit by hand. -->\n\n")
    buf.write("# Maintainability audit\n\n")
    buf.write(
        "> Drift policy: see "
        "[docs/generated/README.md](README.md#generated-docs-drift-policy).\n\n"
    )
    buf.write(
        "Automated audit of giant files, route SRP violations, direct Discord "
        "sends, service-to-server backflow, manual JSON row mapping, "
        "limit/days clamp duplication, git subprocess callsites, legacy "
        "SQLite references, source-of-truth alias writes, and namespace size "
        "caps. See "
        "`scripts/audit_maintainability.py` (#1282).\n\n"
    )
    if hard_gate_keys:
        buf.write(
            f"Hard-gating is **enabled** for {len(hard_gate_keys)} checks: "
            + ", ".join(f"`{key}`" for key in hard_gate_keys)
            + ".\n\n"
        )
    else:
        buf.write("Hard-gating is **disabled**; this report is informational.\n\n")
    if baseline_gate_keys:
        buf.write(
            f"Baseline no-regression gates are **enabled** for "
            f"{len(baseline_gate_keys)} checks: "
            + ", ".join(f"`{key}`" for key in baseline_gate_keys)
            + ".\n\n"
        )
    buf.write("## Summary\n\n")
    buf.write("| Rule | Hits | Hard gate | Baseline gate |\n")
    buf.write("|---|---:|:--:|:--:|\n")
    for spec in specs:
        hits = findings.get(spec.key, [])
        buf.write(
            f"| `{spec.key}` | {len(hits)} | {'YES' if spec.hard_gate else 'no'} "
            f"| {'YES' if spec.baseline_gate else 'no'} |\n"
        )
    buf.write("\n")

    for spec in specs:
        hits = findings.get(spec.key, [])
        buf.write(f"## {spec.title} (`{spec.key}`)\n\n")
        buf.write(f"{spec.description}\n\n")
        if not hits:
            buf.write("_No findings._\n\n")
            continue
        # Sort by severity then file/line for readability.
        sev_order = {"error": 0, "warn": 1, "info": 2}
        ordered = sorted(
            hits,
            key=lambda f: (sev_order.get(f.severity, 9), f.file, f.line or 0),
        )
        buf.write("| Severity | File | Line | Message |\n")
        buf.write("|---|---|---:|---|\n")
        for finding in ordered:
            line_cell = "" if finding.line is None else str(finding.line)
            msg = finding.message.replace("|", "\\|")
            buf.write(
                f"| {finding.severity} | `{finding.file}` | {line_cell} | {msg} |\n"
            )
        buf.write("\n")
    return buf.getvalue()


# ---------------------------------------------------------------------------
# CLI
# ---------------------------------------------------------------------------


def parse_args(argv: list[str] | None = None) -> argparse.Namespace:
    parser = argparse.ArgumentParser(
        description=(
            "Run maintainability audit checks (giant files, SRP, legacy, "
            "duplicate helpers, namespace caps, etc.) and emit a structured "
            "report."
        )
    )
    parser.add_argument(
        "--format",
        choices=("yaml", "json", "markdown"),
        default="yaml",
        help="output format on stdout (default: yaml)",
    )
    parser.add_argument(
        "--allowlist",
        type=Path,
        default=DEFAULT_ALLOWLIST_FILE,
        help=f"allowlist TOML path (default: {DEFAULT_ALLOWLIST_FILE.relative_to(REPO_ROOT)})",
    )
    parser.add_argument(
        "--write-report",
        action="store_true",
        help=(
            "also write the markdown report to "
            f"{DEFAULT_REPORT_PATH.relative_to(REPO_ROOT)}"
        ),
    )
    parser.add_argument(
        "--write-yaml",
        action="store_true",
        help=(
            "also write the YAML report to "
            f"{DEFAULT_YAML_PATH.relative_to(REPO_ROOT)}"
        ),
    )
    parser.add_argument(
        "--check",
        action="store_true",
        help=(
            "exit non-zero for error findings or checker failures; warnings are informational."
        ),
    )
    parser.add_argument(
        "--jobs",
        type=_positive_int,
        default=None,
        help=(
            "worker processes for independent checks; output is identical for any value "
            "(default: CPU count from the command line, 1 when called in-process)"
        ),
    )
    return parser.parse_args(argv)


def _positive_int(value: str) -> int:
    jobs = int(value)
    if jobs < 1:
        raise argparse.ArgumentTypeError("--jobs must be >= 1")
    return jobs


def main(argv: list[str] | None = None, *, default_jobs: int = 1) -> int:
    args = parse_args(argv)
    jobs = args.jobs if args.jobs is not None else default_jobs

    specs = load_check_specs()
    allowlist = load_allowlist(args.allowlist)
    findings, stale_entries = run_all(specs, allowlist, check_stale=args.check, jobs=jobs)

    if args.format == "yaml":
        rendered = render_yaml(specs, findings)
    elif args.format == "json":
        rendered = render_json(specs, findings)
    else:
        rendered = render_markdown(specs, findings)
    sys.stdout.write(rendered)

    if args.write_report:
        DEFAULT_REPORT_PATH.parent.mkdir(parents=True, exist_ok=True)
        DEFAULT_REPORT_PATH.write_text(render_markdown(specs, findings), encoding="utf-8")

    if args.write_yaml:
        DEFAULT_YAML_PATH.parent.mkdir(parents=True, exist_ok=True)
        DEFAULT_YAML_PATH.write_text(render_yaml(specs, findings), encoding="utf-8")

    if args.check:
        failed: list[tuple[str, CheckSpec, list[Finding]]] = []

        for spec in specs:
            if spec.key in stale_entries:
                print(
                    f"audit_maintainability: warning stale-allowlist `{spec.key}` has "
                    f"{len(stale_entries[spec.key])} stale entry/entries",
                    file=sys.stderr,
                )
                for entry in stale_entries[spec.key]:
                    print(f"  - {entry}", file=sys.stderr)

            hits = findings.get(spec.key, [])
            errors = [hit for hit in hits if hit.severity == "error"]
            if errors:
                failed.append(("error", spec, errors))
            warnings = [hit for hit in hits if hit.severity != "error"]
            if spec.baseline_gate:
                baseline_findings = list(spec.baseline_gate(hits))
                baseline_errors = [hit for hit in baseline_findings if hit.severity == "error"]
                if baseline_errors:
                    failed.append(("baseline-error", spec, baseline_errors))
                warnings.extend(hit for hit in baseline_findings if hit.severity != "error")
            for hit in warnings:
                loc = hit.file if hit.line is None else f"{hit.file}:{hit.line}"
                print(f"audit_maintainability: warning `{spec.key}` {loc}: {hit.message}",
                      file=sys.stderr)

        if failed:
            for gate_kind, spec, hits in failed:
                print(
                    f"audit_maintainability: {gate_kind} `{spec.key}` failed with "
                    f"{len(hits)} finding(s)",
                    file=sys.stderr,
                )
                for hit in hits:
                    loc = hit.file if hit.line is None else f"{hit.file}:{hit.line}"
                    print(f"  - {loc}: {hit.message}", file=sys.stderr)

        if failed:
            return 1

    return 0


if __name__ == "__main__":
    raise SystemExit(main(default_jobs=os.cpu_count() or 1))
