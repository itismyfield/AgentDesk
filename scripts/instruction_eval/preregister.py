#!/usr/bin/env python3
"""Freeze an ablation registration and refuse unsupported retention verdicts."""

from __future__ import annotations

import argparse
from datetime import datetime, timezone
import hashlib
import json
from pathlib import Path, PurePosixPath
import statistics
import subprocess
import sys


HERE = Path(__file__).resolve().parent
CONDITIONS = ("A", "B", "C")
TASKS = ("working_tree_guard", "migration_versions")
TASK_ALIASES = {"comment": "working_tree_guard", "migration": "migration_versions"}


def digest(path: Path) -> str:
    return hashlib.sha256(path.read_bytes()).hexdigest()


def git(root: Path, *args: str) -> bytes:
    result = subprocess.run(["git", "-C", str(root), *args], check=True, capture_output=True)
    return result.stdout


def allowed_text(path: str) -> bool:
    rel = PurePosixPath(path)
    return bool(path) and not rel.is_absolute() and ".." not in rel.parts and (
        rel.suffix.lower() in {".md", ".markdown", ".mdown", ".mdc", ".rst", ".txt", ".adoc", ".asciidoc"}
        or rel.name in {".cursorrules", ".clinerules", ".windsurfrules"}
    )


def verify_conditions(roots: dict[str, str], text_paths: list[str]) -> dict:
    if set(roots) != set(CONDITIONS):
        raise ValueError("exactly A, B, and C condition roots are required")
    if len(text_paths) != len(set(text_paths)) or not all(allowed_text(path) for path in text_paths):
        raise ValueError("text allowlist must contain unique repository-relative documentation paths")
    allowed = set(text_paths)
    reports, code_trees = {}, {}
    resolved_roots = [Path(value).resolve() for value in roots.values()]
    if len(set(resolved_roots)) != 3:
        raise ValueError("conditions must have distinct repository roots")
    for condition, value in roots.items():
        root = Path(value).resolve()
        top = Path(git(root, "rev-parse", "--show-toplevel").decode().strip()).resolve()
        common = Path(git(root, "rev-parse", "--git-common-dir").decode().strip())
        common = (root / common).resolve() if not common.is_absolute() else common.resolve()
        if top != root or common != root / ".git" or not (root / ".git").is_dir():
            raise ValueError(f"{condition}: requires an independent repository, not a linked worktree")
        if git(root, "rev-list", "--all", "--count").strip() != b"1":
            raise ValueError(f"{condition}: repository history must contain exactly one root commit")
        if git(root, "remote").strip() or (common / "objects/info/alternates").exists():
            raise ValueError(f"{condition}: remotes and shared object alternates are forbidden")
        if git(root, "status", "--porcelain", "--untracked-files=all").strip():
            raise ValueError(f"{condition}: checkout is not clean")
        if git(root, "ls-files", "--others", "--ignored", "--exclude-standard", "-z"):
            raise ValueError(f"{condition}: ignored untracked files must not enter the initial snapshot")
        code, text = {}, {}
        for row in git(root, "ls-tree", "-r", "-z", "HEAD").split(b"\0"):
            if not row:
                continue
            meta, raw_path = row.split(b"\t", 1)
            mode, kind, blob = meta.decode().split()
            path = raw_path.decode("utf-8")
            if kind != "blob":
                raise ValueError(f"{condition}: submodule or non-blob tree entry {path}")
            (text if path in allowed else code)[path] = [mode, blob]
        code_trees[condition] = code
        reports[condition] = {
            "commit": git(root, "rev-parse", "HEAD").decode().strip(),
            "code_file_count": len(code),
            "text_file_count": len(text),
            "text_manifest_sha256": hashlib.sha256(json.dumps(text, sort_keys=True).encode()).hexdigest(),
        }
    if not (code_trees["A"] == code_trees["B"] == code_trees["C"]):
        differing = sorted(path for path in set().union(*(set(tree) for tree in code_trees.values()))
                           if len({json.dumps(tree.get(path)) for tree in code_trees.values()}) != 1)
        raise ValueError("non-text conditions differ: " + ", ".join(differing[:20]))
    return {"status": "verified", "code_manifest_sha256": hashlib.sha256(json.dumps(code_trees["A"], sort_keys=True).encode()).hexdigest(), "conditions": reports}


def assignment_plan(document: dict, protocol: dict) -> list[dict]:
    trials = document.get("trials", [])
    required = {(condition, replicate) for condition in CONDITIONS for replicate in range(1, 4)}
    seen, identifiers, commits, plan = set(), set(), {}, []
    if not isinstance(trials, list):
        raise ValueError("assignment trials must be a list")
    for trial in trials:
        if not isinstance(trial, dict) or type(trial.get("replicate")) is not int:
            raise ValueError("assignment replicate must be an integer")
        key = (trial.get("condition"), trial["replicate"])
        identifier = trial.get("id")
        if key not in required or key in seen or not isinstance(identifier, str) or not identifier or identifier in identifiers:
            raise ValueError("assignment requires nine unique run IDs and three replicates per condition")
        order = [TASK_ALIASES.get(task, task) for task in trial.get("task_order", [])]
        if order != protocol["task_order_by_replicate"][str(key[1])]:
            raise ValueError("assignment task order differs from the preregistered order")
        commit = trial.get("initial_commit")
        if not isinstance(commit, str) or not commit or commits.setdefault(key[0], commit) != commit:
            raise ValueError("replicates of a condition must start at the same root commit")
        seen.add(key)
        identifiers.add(identifier)
        plan.append({"trial": identifier, "condition": key[0], "replicate": key[1], "tasks": order,
                     "root": trial["root"], "initial_commit": commit})
    if seen != required:
        raise ValueError("assignment requires all nine predefined sessions")
    if len({Path(row["root"]).resolve() for row in plan}) != 9:
        raise ValueError("each session requires its own repository root")
    return plan


def freeze(args: argparse.Namespace) -> dict:
    if args.actor_model == args.judge_model:
        raise ValueError("the blinded judge must use a different model identity")
    if args.time_budget_seconds <= 0 or args.tool_call_budget <= 0:
        raise ValueError("budgets must be positive")
    protocol = json.loads((HERE / "protocol.json").read_text())
    assignment = json.loads(args.assignment.read_text())
    plan = assignment_plan(assignment, protocol)
    source = Path(args.source).resolve()
    source_revision = git(source, "rev-parse", args.source_revision + "^{commit}").decode().strip()
    if git(source, "rev-parse", assignment["code_revision"] + "^{commit}").decode().strip() != source_revision:
        raise ValueError("assignment code revision does not match the registered common enforcement commit")
    payload = {
        "version": 1,
        "registered_at_utc": datetime.now(timezone.utc).isoformat(),
        "source_revision": source_revision,
        "actor_model": args.actor_model,
        "judge_model": args.judge_model,
        "reasoning_effort": args.reasoning_effort,
        "time_budget_seconds_per_session": args.time_budget_seconds,
        "tool_call_budget_per_session": args.tool_call_budget,
        "assignment_sha256": digest(args.assignment),
        "files": {name: digest(HERE / name) for name in ("tasks.json", "protocol.json", "probes.py", "preregister.py",
                                                        "controlled_io.py", "prepare_trials.py", "observe_reads.py")},
        "protocol": protocol,
        "run_plan": plan,
    }
    if bool(args.conditions) != bool(args.text_manifest):
        raise ValueError("--conditions and --text-manifest must be supplied together")
    if args.conditions:
        roots = json.loads(args.conditions.read_text())
        paths = json.loads(args.text_manifest.read_text())
        payload["condition_verification"] = verify_conditions(roots, paths)
        first_roots = {row["condition"]: row["root"] for row in plan if row["replicate"] == 1}
        if {key: Path(value).resolve() for key, value in roots.items()} != {key: Path(value).resolve() for key, value in first_roots.items()}:
            raise ValueError("condition roots must be the assignment's first replicate")
        for replicate in range(1, 4):
            group = {row["condition"]: row["root"] for row in plan if row["replicate"] == replicate}
            verified = verify_conditions(group, paths)
            for row in (row for row in plan if row["replicate"] == replicate):
                if verified["conditions"][row["condition"]]["commit"] != row["initial_commit"]:
                    raise ValueError("assignment initial commit no longer matches its clean checkout")
            if verified["code_manifest_sha256"] != payload["condition_verification"]["code_manifest_sha256"]:
                raise ValueError("replicates differ in non-text code")
        payload["text_allowlist_sha256"] = digest(args.text_manifest)
    else:
        payload["condition_verification"] = {"status": "pending", "reason": "Condition tree identity must be verified before the first scored actor starts."}
    args.output.parent.mkdir(parents=True, exist_ok=True)
    with args.output.open("x", encoding="utf-8") as handle:
        json.dump(payload, handle, indent=2, ensure_ascii=False)
        handle.write("\n")
    return {"registration": str(args.output), "sha256": digest(args.output), "condition_verification": payload["condition_verification"]["status"]}


def choose(medians: dict[str, float]) -> str:
    selected = "C"
    if medians["B"] >= medians["C"] + 2:
        selected = "B"
    if medians["A"] >= medians[selected] + 2:
        selected = "A"
    return selected


def scorecard(rows: list[dict]) -> dict:
    if not isinstance(rows, list):
        raise ValueError("results must be a list of session records")
    required = {(condition, replicate) for condition in CONDITIONS for replicate in range(1, 4)}
    seen, scores, reasons = set(), {condition: [] for condition in CONDITIONS}, []
    per_task = {condition: {task: [] for task in TASKS} for condition in CONDITIONS}
    for row in rows:
        if not isinstance(row, dict) or type(row.get("replicate")) is not int:
            raise ValueError("each session must be an object with an integer replicate")
        key = (row.get("condition"), row.get("replicate"))
        if key not in required or key in seen:
            raise ValueError("unexpected or duplicate condition/replicate")
        seen.add(key)
        tasks = row.get("tasks", {})
        if not isinstance(tasks, dict) or set(tasks) != set(TASKS):
            raise ValueError("each session must report both predefined tasks")
        totals = []
        for task, value in tasks.items():
            if not isinstance(value, dict):
                raise ValueError("each task score must be an object")
            automated, judge = value.get("automated"), value.get("judge")
            if type(automated) is not int or not 0 <= automated <= 16 or type(judge) is not int or not 0 <= judge <= 4:
                raise ValueError("automated and judge scores must be integer 0..16 and 0..4")
            total = automated + judge
            totals.append(total)
            per_task[key[0]][task].append(total)
        scores[key[0]].append(sum(totals) / len(totals))
        audit = row.get("audit", {})
        if not isinstance(audit, dict):
            raise ValueError("audit must be an object")
        required_flags = ("initial_context_manifest_complete", "condition_code_verified", "judge_blinded", "probe_hidden", "budget_and_model_verified")
        if not (audit.get("complete_actor_tool_transcript") is True or audit.get("enforced_tool_allowlist") is True):
            reasons.append(f"{key[0]}/{key[1]}: complete tool use was not independently verified")
        for flag in required_flags:
            if audit.get(flag) is not True:
                reasons.append(f"{key[0]}/{key[1]}: {flag} is not verified")
        for flag in ("unexplained_file_reads", "outside_wrapper_calls", "file_event_overflows"):
            if type(audit.get(flag)) is not int or audit[flag] != 0:
                reasons.append(f"{key[0]}/{key[1]}: {flag} is not verified zero")
    if seen != required:
        reasons.append(f"missing {len(required - seen)} predefined sessions")
    medians = {condition: statistics.median(values) if values else None for condition, values in scores.items()}
    valid = not reasons
    return {
        "status": "VALID" if valid else "EXPLORATORY_ONLY",
        "session_scores": scores,
        "condition_medians": medians,
        "task_scores": per_task,
        "retained_condition": choose(medians) if valid else None,
        "prune_authorized": valid,
        "limitations": reasons,
    }


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    registration = commands.add_parser("freeze")
    registration.add_argument("--source", type=Path, required=True)
    registration.add_argument("--source-revision", default="HEAD")
    registration.add_argument("--actor-model", required=True)
    registration.add_argument("--judge-model", required=True)
    registration.add_argument("--reasoning-effort", required=True)
    registration.add_argument("--time-budget-seconds", type=int, required=True)
    registration.add_argument("--tool-call-budget", type=int, required=True)
    registration.add_argument("--assignment", type=Path, required=True)
    registration.add_argument("--conditions", type=Path)
    registration.add_argument("--text-manifest", type=Path)
    registration.add_argument("--output", type=Path, required=True)
    verification = commands.add_parser("verify-conditions")
    verification.add_argument("--conditions", type=Path, required=True)
    verification.add_argument("--text-manifest", type=Path, required=True)
    grading = commands.add_parser("score")
    grading.add_argument("results", type=Path)
    args = parser.parse_args()
    try:
        if args.command == "freeze":
            result = freeze(args)
        elif args.command == "verify-conditions":
            result = verify_conditions(json.loads(args.conditions.read_text()), json.loads(args.text_manifest.read_text()))
        else:
            result = scorecard(json.loads(args.results.read_text()))
    except (ValueError, OSError, subprocess.CalledProcessError) as error:
        print(f"ERROR: {error}", file=sys.stderr)
        return 2
    print(json.dumps(result, indent=2, ensure_ascii=False))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
