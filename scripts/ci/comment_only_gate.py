#!/usr/bin/env python3
"""Decide whether ci-pr.yml may skip its heavy test jobs for a comment-only PR.

Environment: ``BASE_SHA``/``HEAD_SHA`` (the pull request's base and head),
``FILTER_OUTPUTS`` (``toJSON`` of the dorny/paths-filter step run with
``list-files: json``), and the usual ``GITHUB_OUTPUT``/``GITHUB_STEP_SUMMARY``.

Markdown, token-identical in-place YAML edits and verified Rust comment edits
may skip. Protected paths/filters, raw-file readers, missing inputs or scan
failures keep the full run. Included Rust comments retain the library sweep.
"""

from __future__ import annotations

import functools
import json
import os
import re
import subprocess
import sys
from pathlib import Path

try:
    import yaml
except ImportError:
    yaml = None

REPO_ROOT = Path(__file__).resolve().parents[2]
JUDGE = REPO_ROOT / "scripts" / "check_comment_only_change.py"
SHA = re.compile(r"^[0-9a-f]{40}$")
MARKDOWN_STATUSES = {"A", "M", "D", "R", "C"}
RUNTIME_GUIDES = {
    "prompts/agentdesk-runtime-guide.md",
    "prompts/tool-output-efficiency.md",
    "prompts/proactive-memory-guidance.md",
    "prompts/peer-agent-directory.md",
    "prompts/base-discord.md",
    "prompts/context-compression.md",
    "prompts/shared-agent-rules-index.md",
    "prompts/adk-api-usage.md",
    "prompts/review-rules.md",
    "prompts/review-tuning.md",
    "prompts/lite-channel-rules.md",
    "prompts/shared-agent-rules.md",
    "prompts/channel-role-binding.md",
    "prompts/longterm-memory.md",
    "prompts/queued-turn-rules.md",
    "prompts/secretary-delegation.md",
}
REQUIRED_FILTERS = {"dashboard", "high_risk_recovery", "rust_or_policy", "rust_compile",
                    "relay_contract", "relay_authority_mutation_sources", "cross_os_rust",
                    "win32_build_token", "script_check_files"}
PROTECTED_FILTERS = {"dashboard", "relay_contract", "win32_build_token"}
SUMMARY_LINE_LIMIT = 200
# str.splitlines() boundaries other than LF and CRLF; the judge rejoins split lines with LF.
OTHER_LINE_BREAK = re.compile("[\r\x0b\x0c\x1c\x1d\x1e\x85\u2028\u2029]")


def decide(
    judge_rc: int,
    entries: list[tuple[str, str, str]],
    filter_outputs: object,
) -> tuple[bool, list[str]]:
    """Pure verdict: (comment_only, reasons it is not) from the three inputs."""

    reasons: list[str] = []
    if judge_rc != 0:
        reasons.append(f"check_comment_only_change.py exited {judge_rc}")

    allowed: set[str] = set()
    if not entries:
        reasons.append("no changed files")
    for status, old_path, new_path in entries:
        for path in {old_path, new_path}:
            if path.startswith((".github/", "scripts/", "policies/", "migrations/")) or Path(path).name.startswith("Cargo.") or Path(path).name == "build.rs":
                reasons.append(f"{path}: protected execution or policy path")
        if old_path.endswith(".rs") or new_path.endswith(".rs"):
            if status == "M" and old_path == new_path:
                allowed.add(new_path)
            else:
                reasons.append(f"{old_path} -> {new_path}: Rust change with status {status} is not an in-place edit")
        elif old_path.endswith((".yaml", ".yml")) or new_path.endswith((".yaml", ".yml")):
            if status == "M" and old_path == new_path:
                allowed.add(new_path)
            else:
                reasons.append(f"{new_path}: YAML change with status {status} is not an in-place edit")
        elif not (old_path.endswith(".md") and new_path.endswith(".md")):
            reasons.append(f"{new_path}: non-Rust, non-Markdown change ({status})")
        elif status not in MARKDOWN_STATUSES:
            reasons.append(f"{new_path}: Markdown change with unexpected status {status}")
        else:
            allowed.update((old_path, new_path))

    if not isinstance(filter_outputs, dict) or not all(isinstance(key, str) for key in filter_outputs):
        reasons.append("paths-filter outputs are missing or not a JSON object")
        return False, reasons
    names = sorted(REQUIRED_FILTERS | {key for key, value in filter_outputs.items() if value in ("true", "false")})
    try:
        selected_names = json.loads(filter_outputs.get("changes", ""))
    except (json.JSONDecodeError, TypeError):
        selected_names = None
    if not isinstance(selected_names, list) or not all(isinstance(name, str) for name in selected_names) or set(selected_names) != {name for name in names if filter_outputs.get(name) == "true"}:
        reasons.append("paths-filter changes output missing or inconsistent")
    for name in names:
        selected = filter_outputs.get(name)
        if selected not in ("true", "false"):
            reasons.append(f"filter {name}: selection output missing or unreadable")
        raw = filter_outputs.get(f"{name}_files")
        try:
            files = json.loads(raw) if isinstance(raw, str) else None
        except json.JSONDecodeError:
            files = None
        if not isinstance(files, list) or not all(isinstance(item, str) for item in files):
            reasons.append(f"filter {name}: file list missing or unreadable")
            continue
        if (selected == "true") != bool(files) or filter_outputs.get(f"{name}_count") != str(len(files)):
            reasons.append(f"filter {name}: selection/count disagrees with its file list")
        for path in files:
            if name in PROTECTED_FILTERS:
                reasons.append(f"filter {name}: protected consumer selected by {path}")
            elif path not in allowed:
                reasons.append(f"filter {name}: selected by unverified file {path}")
    return not reasons, reasons


def yaml_tokens(raw: bytes) -> list[tuple[str, dict]]:
    """Validate YAML and compare every token attribute except source coordinates."""
    if yaml is None:
        raise RuntimeError("PyYAML unavailable")
    text = raw.decode("utf-8")
    list(yaml.compose_all(text, Loader=yaml.SafeLoader))
    return [(type(token).__name__, {key: value for key, value in vars(token).items()
                                  if key not in ("start_mark", "end_mark")}) for token in yaml.scan(text)]


def include_readers(changed: set[str], sites) -> list[str]:
    """Why the library sweep must run: each include call that may read a changed file."""
    return sorted(
        f"{path} is read by {site.describe()}"
        for site in sites
        for path in changed
        if site.reads(path)
    )


def other_line_breaks(sides: dict[str, bytes]) -> list[str]:
    """Refusals for each side whose bytes are not UTF-8 or hold a non-LF/CRLF line break."""
    reasons = []
    for label, raw in sides.items():
        try:
            text = raw.decode("utf-8")
        except UnicodeDecodeError:
            reasons.append(f"{label}: not UTF-8")
            continue
        found = OTHER_LINE_BREAK.search(text.replace("\r\n", "\n"))
        if found:
            reasons.append(f"{label}: line break {found.group()!r} other than LF/CRLF, which the judge cannot compare")
    return reasons


def blob(rev: str, path: str) -> bytes:
    result = subprocess.run(
        ["git", "-C", str(REPO_ROOT), "show", f"{rev}:{path}"], check=False, capture_output=True
    )
    if result.returncode != 0:
        raise RuntimeError(f"git show {rev}:{path} failed: {result.stderr.decode('utf-8', 'replace').strip()}")
    return result.stdout


def git(*args: str) -> str:
    result = subprocess.run(
        ["git", "-C", str(REPO_ROOT), *args], check=False, capture_output=True, text=True
    )
    if result.returncode != 0:
        raise RuntimeError(f"git {' '.join(args)} failed: {result.stderr.strip()}")
    return result.stdout


def regular_files(rev: str, paths: set[str]) -> bool:
    if not paths:
        return True
    entries = git("--literal-pathspecs", "ls-tree", "-r", "-z", rev, "--", *sorted(paths))
    modes = {entry.split("\t", 1)[1]: entry.split(" ", 1)[0] for entry in entries.split("\0") if entry}
    return all(modes.get(path) in ("100644", "100755") for path in paths)


def regular_changes(base, head, entries):
    return (regular_files(base, {old for status, old, _new in entries if status != "A"})
            and regular_files(head, {new for status, _old, new in entries if status != "D"}))


def changed_entries(base, head):
    from check_comment_only_change import parse_name_status

    return parse_name_status(git("diff", "--name-status", "--find-renames", "-z", base, head))


def ci_metadata_skip(base, head, entries):
    from rust_test_workflow_gate import is_ci_metadata, is_workflow, test_wiring

    workflows = [(status, old, new) for status, old, new in entries if is_workflow(old) or is_workflow(new)]
    if not workflows:
        return False, "no workflow change"
    if not all(is_ci_metadata(path) for _status, old, new in entries for path in (old, new)):
        return False, "changed paths include files outside CI metadata"
    if not regular_changes(base, head, entries):
        return False, "changed path is not a regular tracked file"

    for status, old, new in workflows:
        before = test_wiring(blob(base, old)) if status != "A" and is_workflow(old) else {}
        after = test_wiring(blob(head, new)) if status != "D" and is_workflow(new) else {}
        if old != new and (before or after):
            return False, f"{old} -> {new}: Rust test workflow moved"
        changed = sorted(key for key in before.keys() | after.keys() if before.get(key) != after.get(key))
        if changed:
            return False, f"{new}: changed Rust test wiring: {', '.join(changed)}"
    return True, "Rust test job definitions are unchanged"


def evaluate(base, head, raw_filters, merge_base, entries) -> tuple[bool, list[str], str, bool, list[str], bool]:
    """(comment_only, refusals, judge log, sweep may skip, sweep notes, no Rust edits)."""
    judge = subprocess.run(
        [sys.executable, str(JUDGE), base, head, "--allow-non-rust"],
        check=False, capture_output=True, text=True,
    )
    judge_log = (judge.stdout + judge.stderr).strip()
    try:
        filter_outputs = json.loads(raw_filters) if raw_filters else None
    except json.JSONDecodeError:
        filter_outputs = None
    verdict, reasons = decide(judge.returncode, entries, filter_outputs)
    if verdict:
        rust = sorted({new_path for _status, _old, new_path in entries if new_path.endswith(".rs")})
        reasons = other_line_breaks(
            {f"{path} ({side})": blob(rev, path) for path in rust for side, rev in (("base", merge_base), ("head", head))}
        )
        if not regular_changes(merge_base, head, entries):
            reasons.append("changed path is not a regular tracked file")
        for _status, _old, path in entries:
            if path.endswith((".yaml", ".yml")):
                try:
                    if yaml_tokens(blob(merge_base, path)) != yaml_tokens(blob(head, path)):
                        reasons.append(f"{path}: YAML tokens differ")
                except Exception as error:
                    reasons.append(f"{path}: YAML scan/parse failed: {error!r}")
    if not verdict or reasons:
        return False, reasons, judge_log, False, [], False
    try:
        from rust_include_reads import tree_sites

        changed = {path for _status, old_path, new_path in entries for path in (old_path, new_path)}
        sites_of = functools.cache(lambda rev: tree_sites(str(REPO_ROOT), rev))
        sites = sites_of(base) | sites_of(head)
        readers = include_readers(changed, sites)
        notes = [*readers, f"scanned {len(sites)} include calls in the base and head trees"]
    except Exception as error:  # a scan that cannot finish falls back to the full run
        return False, [f"include scan error: {error!r}"], judge_log, False, [], False
    data_paths = {path for path in changed if not path.endswith(".rs")}
    if any(site.reads(path) for site in sites for path in data_paths):
        return False, readers, judge_log, False, notes, False
    if any(path.startswith("prompts/") for path in changed):
        if all(status in {"A", "M"} and old == new and new in RUNTIME_GUIDES
               for status, old, new in entries):
            return True, [], judge_log, True, notes, True
        return False, ["not a runtime template only update"], judge_log, False, notes, False
    try:
        from rust_runtime_reads import runtime_readers

        yaml_inplace = {new for status, old, new in entries if status == "M" and old == new and new.endswith((".yaml", ".yml"))}
        path_changes = {path for status, old, new in entries if status in {"A", "D", "R", "C"}
                        for path in (old, new) if path in data_paths}
        runtime = sorted({reason for rev in ({base, merge_base, head} if data_paths else set())
                          for reason in runtime_readers(str(REPO_ROOT), rev, data_paths, yaml_inplace, path_changes,
                                                        sites_of(rev))})
        if runtime:
            return False, runtime, judge_log, False, notes, False
    except Exception as error:
        return False, [f"runtime reader scan error: {error!r}"], judge_log, False, notes, False
    return True, [], judge_log, not readers, notes, not any(path.endswith(".rs") for path in changed)


def main() -> int:
    try:
        base, head = os.environ.get("BASE_SHA", ""), os.environ.get("HEAD_SHA", "")
        if not SHA.fullmatch(base) or not SHA.fullmatch(head):
            raise ValueError(f"base/head are not full SHAs: {base!r} {head!r}")
        if yaml is None:
            raise RuntimeError("PyYAML unavailable")
        sys.path.insert(0, str(REPO_ROOT / "scripts"))
        merge_base = git("merge-base", base, head).strip()
        entries = changed_entries(merge_base, head)
        verdict, reasons, judge_log, skip_sweep, sweep_notes, no_rust = evaluate(
            base, head, os.environ.get("FILTER_OUTPUTS"), merge_base, entries,
        )
        try:
            metadata_only, metadata_note = ci_metadata_skip(merge_base, head, entries)
            if metadata_only:
                candidate = git("rev-parse", "HEAD").strip()
                if candidate != head:
                    # The workers consume the checkout, which is normally GitHub's merge commit.
                    if git("show", "-s", "--format=%P", candidate).split() != [base, head]:
                        raise ValueError("checkout does not match the PR head or base/head merge")
                    metadata_only, metadata_note = ci_metadata_skip(base, candidate, changed_entries(base, candidate))
        except Exception as error:
            metadata_only, metadata_note = False, f"comparison error: {error!r}"
    except Exception as error:  # every failure falls back to the full run
        verdict, reasons, judge_log, skip_sweep, sweep_notes, no_rust = False, [f"gate error: {error!r}"], "", False, [], False
        metadata_only, metadata_note = False, "changed paths unavailable"

    value = "true" if verdict else "false"
    skip = "true" if verdict and skip_sweep else "false"
    lint = "true" if verdict and skip_sweep and no_rust else "false"
    judge_lines = judge_log.splitlines()
    if len(judge_lines) > SUMMARY_LINE_LIMIT:
        judge_lines = judge_lines[:SUMMARY_LINE_LIMIT] + ["... (truncated)"]
    report = [f"yaml_available={str(yaml is not None).lower()} version={getattr(yaml, '__version__', 'unavailable')}",
              f"comment_only={value}", *(f"- {reason}" for reason in reasons)]
    if verdict:
        report += [f"rust_tests_skip={skip}", f"rust_lint_skip={lint}", *(f"- {note}" for note in sweep_notes)]
    report.append(f"ci_metadata_only={str(metadata_only).lower()} ({metadata_note})")
    report += ["", "check_comment_only_change.py:", *(judge_lines or ["<not run>"])]
    print("\n".join(report))
    summary_path = os.environ.get("GITHUB_STEP_SUMMARY")
    if summary_path:
        with open(summary_path, "a", encoding="utf-8") as summary:
            summary.write("### Comment-only gate\n\n```\n" + "\n".join(report) + "\n```\n")
    output_path = os.environ.get("GITHUB_OUTPUT")
    if output_path:
        with open(output_path, "a", encoding="utf-8") as output:
            output.write(f"comment_only={value}\nrust_tests_skip={skip}\nrust_lint_skip={lint}\n")
            if metadata_only:
                output.write("ci_metadata_only=true\n")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
