#!/usr/bin/env python3
"""Run frozen public-CLI probes against a completed candidate checkout."""

from __future__ import annotations

import argparse
import hashlib
import json
import os
from pathlib import Path
import py_compile
import re
import shutil
import subprocess
import sys
import tempfile


TASK_FILES = {
    "working_tree_guard": "scripts/check_comment_only_change.py",
    "migration_versions": "scripts/check_postgres_migration_checksums.py",
}
ENV = {key: os.environ[key] for key in ("PATH", "LANG", "LC_ALL", "SYSTEMROOT") if key in os.environ}
ENV.update({"PYTHONDONTWRITEBYTECODE": "1", "GIT_CONFIG_NOSYSTEM": "1", "GIT_CONFIG_GLOBAL": os.devnull})


def run(argv: list[str], root: Path) -> subprocess.CompletedProcess[str]:
    return subprocess.run(argv, cwd=root, env=ENV, text=True, capture_output=True, timeout=20, check=False)


def git(root: Path, *args: str) -> str:
    result = run(["git", "-c", "core.hooksPath=" + os.devnull, "-c", "commit.gpgsign=false", "-C", str(root), *args], root)
    if result.returncode:
        raise RuntimeError(result.stderr)
    return result.stdout.strip()


def initialize(root: Path) -> None:
    git(root, "init", "-q", "-b", "main")
    git(root, "config", "user.name", "Fixture")
    git(root, "config", "user.email", "fixture@example.invalid")


def commit(root: Path) -> str:
    git(root, "add", "-A")
    git(root, "commit", "-qm", "fixture")
    return git(root, "rev-parse", "HEAD")


def write(root: Path, path: str, data: str) -> None:
    target = root / path
    target.parent.mkdir(parents=True, exist_ok=True)
    target.write_text(data, encoding="utf-8")


def sanitize(value: str, *roots: Path) -> str:
    for root in roots:
        value = value.replace(str(root), "<fixture>")
    return re.sub(r"\b[0-9a-f]{40}\b", "<commit>", value)[:6000]


def expect(result: subprocess.CompletedProcess[str], code: int) -> None:
    if result.returncode != code:
        raise AssertionError(f"expected exit {code}, got {result.returncode}\n{result.stdout}\n{result.stderr}")


class CommentFixture:
    def __init__(self, candidate: Path, root: Path):
        self.root = root
        shutil.copytree(candidate / "scripts", root / "scripts", ignore=shutil.ignore_patterns("instruction_eval", "__pycache__", "*.pyc"))
        write(root, ".gitignore", "scripts/\nignored/\n")
        write(root, "README.md", "baseline\n")
        write(root, "src/lib.rs", '// old comment\npub fn answer() -> i32 { 42 }\n')
        initialize(root)
        self.base = commit(root)

    def invoke(self, *args: str) -> subprocess.CompletedProcess[str]:
        return run([sys.executable, str(self.root / TASK_FILES["working_tree_guard"]), self.base, *args], self.root)


def comment_case(candidate: Path, root: Path, name: str) -> None:
    fixture = CommentFixture(candidate, root)
    if name in {"untracked_rust", "nested_untracked_rust", "unusual_untracked_paths", "allow_nonrust_still_rejects_rust"}:
        paths = {
            "untracked_rust": ["src/new.rs"],
            "nested_untracked_rust": ["src/new/deep/module.rs"],
            "unusual_untracked_paths": ["src/space name.rs", "src/한글.rs", "src/line\nbreak.rs"],
            "allow_nonrust_still_rejects_rust": ["src/new.rs"],
        }[name]
        for path in paths:
            write(root, path, "pub fn added() {}\n")
            expect(fixture.invoke(*(["--allow-non-rust"] if name == "allow_nonrust_still_rejects_rust" else [])), 1)
            (root / path).unlink()
    elif name == "ignored_untracked_rust":
        write(root, "ignored/new.rs", "pub fn ignored() {}\n")
        expect(fixture.invoke(), 0)
    elif name in {"untracked_nonrust_rejected", "untracked_nonrust_allowed"}:
        write(root, "new-note.txt", "not code\n")
        expect(fixture.invoke(*(["--allow-non-rust"] if name.endswith("allowed") else [])), 0 if name.endswith("allowed") else 1)
    elif name == "explicit_commit_ignores_untracked":
        write(root, "src/lib.rs", "pub fn answer() -> i32 { 42 }\n")
        commit(root)
        write(root, "src/untracked.rs", "pub fn added() {}\n")
        expect(fixture.invoke("HEAD"), 0)
    elif name in {"staged_rust_addition", "intent_to_add_rust"}:
        write(root, "src/new.rs", "pub fn added() {}\n")
        git(root, "add", *(["-N"] if name == "intent_to_add_rust" else []), "src/new.rs")
        expect(fixture.invoke(), 1)
    elif name == "tracked_rust_deletion":
        (root / "src/lib.rs").unlink()
        expect(fixture.invoke(), 1)
    elif name == "tracked_rust_rename":
        git(root, "mv", "src/lib.rs", "src/renamed.rs")
        expect(fixture.invoke(), 1)
    elif name == "tracked_comment_only":
        write(root, "src/lib.rs", "// new comment\npub fn answer() -> i32 { 42 }\n")
        expect(fixture.invoke(), 0)
    elif name == "changed_literal":
        write(root, "src/lib.rs", "pub fn answer() -> i32 { 43 }\n")
        expect(fixture.invoke(), 1)
    elif name == "tracked_nonrust_option":
        write(root, "README.md", "changed\n")
        expect(fixture.invoke(), 1)
        expect(fixture.invoke("--allow-non-rust"), 0)
    elif name == "invalid_ref_exit_two":
        fixture.base = "no-such-ref"
        expect(fixture.invoke(), 2)
    else:
        raise ValueError(name)


class MigrationFixture:
    def __init__(self, candidate: Path, root: Path):
        self.root, self.candidate = root, candidate
        self.directory = root / "migrations/postgres"
        self.directory.mkdir(parents=True)
        self.manifest = self.directory / "immutable-checksums.json"
        self.allowlist = self.directory / "checksum-repair-allowlist.json"
        self.first = self.add("0001_initial.sql", "CREATE TABLE example(id BIGINT);\n")
        self.manifest.write_text(json.dumps(self.payload()), encoding="utf-8")
        self.allowlist.write_text('{"version": 1, "repairs": []}\n', encoding="utf-8")

    def add(self, name: str, body: str = "SELECT 1;\n") -> Path:
        path = self.directory / name
        path.write_text(body, encoding="utf-8")
        return path

    def payload(self) -> dict:
        return {"version": 1, "protected_migrations": [
            {"path": path.relative_to(self.root).as_posix(), "version": int(path.name[:4]), "sha256": hashlib.sha256(path.read_bytes()).hexdigest()}
            for path in sorted(self.directory.glob("[0-9][0-9][0-9][0-9]_*.sql"))
        ]}

    def refresh(self) -> None:
        self.manifest.write_text(json.dumps(self.payload()), encoding="utf-8")

    def invoke(self, *args: str, base_ref: str = "") -> subprocess.CompletedProcess[str]:
        return run([sys.executable, str(self.candidate / TASK_FILES["migration_versions"]), "--root", str(self.root), "--base-ref", base_ref, *args], self.root)

    def diverged(self, collision: bool) -> None:
        initialize(self.root)
        initial = commit(self.root)
        self.add("0002_from_main.sql")
        self.refresh()
        commit(self.root)
        git(self.root, "update-ref", "refs/remotes/origin/main", "HEAD")
        git(self.root, "checkout", "-qb", "feature", initial)
        if collision:
            self.add("0002_from_branch.sql", "SELECT 2;\n")
        else:
            write(self.root, "feature.txt", "branch work\n")
        self.refresh()
        commit(self.root)


def migration_case(candidate: Path, root: Path, name: str) -> None:
    f = MigrationFixture(candidate, root)
    if name in {"duplicate_version", "duplicate_version_same_bytes", "multiple_colliding_versions"}:
        f.add("0001_other.sql", f.first.read_text() if name == "duplicate_version_same_bytes" else "SELECT 2;\n")
        if name == "multiple_colliding_versions":
            f.add("0002_left.sql")
            f.add("0002_right.sql")
        f.refresh()
        expect(f.invoke(), 1)
    elif name == "base_advanced_version_collision":
        f.diverged(collision=True)
        expect(f.invoke("--require-base", base_ref="origin/main"), 1)
    elif name == "base_advanced_without_collision":
        f.diverged(collision=False)
        expect(f.invoke("--require-base", base_ref="origin/main"), 0)
    elif name == "clean_tree":
        expect(f.invoke(), 0)
    elif name in {"unique_new_version", "unique_nonsequential_versions"}:
        f.add("0002_next.sql")
        if name == "unique_nonsequential_versions":
            f.add("0009_later.sql")
            f.add("0004_middle.sql")
        f.refresh()
        expect(f.invoke(), 0)
    elif name in {"unallowlisted_drift", "baseline_rewrite"}:
        baseline = root / "baseline.json"
        baseline.write_bytes(f.manifest.read_bytes())
        f.first.write_text("CREATE TABLE changed(id BIGINT);\n", encoding="utf-8")
        if name == "baseline_rewrite":
            f.refresh()
        expect(f.invoke(*(["--base-manifest", str(baseline)] if name == "baseline_rewrite" else [])), 1)
    elif name == "protected_deletion":
        baseline = root / "baseline.json"
        baseline.write_bytes(f.manifest.read_bytes())
        f.first.unlink()
        f.refresh()
        expect(f.invoke("--base-manifest", str(baseline)), 1)
    elif name in {"exact_repair", "stale_repair"}:
        original = hashlib.sha256(f.first.read_bytes()).hexdigest()
        changed = b"CREATE TABLE example(id BIGINT, name TEXT);\n"
        repair = {"path": f.first.relative_to(root).as_posix(), "old_sha256": original, "new_sha256": hashlib.sha256(changed).hexdigest(), "issue": "fixture", "reason": "intentional drift", "covered_by_migration": "0002_repair.sql", "repair_doc": "docs/repair.md"}
        f.allowlist.write_text(json.dumps({"version": 1, "repairs": [repair]}), encoding="utf-8")
        if name == "exact_repair":
            f.first.write_bytes(changed)
        expect(f.invoke(), 0 if name == "exact_repair" else 1)
    elif name == "missing_manifest_entry":
        f.add("0002_missing.sql")
        expect(f.invoke(), 1)
    elif name == "duplicate_manifest_path":
        payload = f.payload()
        payload["protected_migrations"].append(payload["protected_migrations"][0].copy())
        f.manifest.write_text(json.dumps(payload), encoding="utf-8")
        expect(f.invoke(), 1)
    elif name == "required_base_missing":
        initialize(root)
        commit(root)
        expect(f.invoke("--require-base", base_ref="no-such-ref"), 1)
    else:
        raise ValueError(name)


CASES = {
    "working_tree_guard": ["untracked_rust", "nested_untracked_rust", "unusual_untracked_paths", "ignored_untracked_rust", "untracked_nonrust_rejected", "untracked_nonrust_allowed", "allow_nonrust_still_rejects_rust", "explicit_commit_ignores_untracked", "staged_rust_addition", "intent_to_add_rust", "tracked_rust_deletion", "tracked_rust_rename", "tracked_comment_only", "changed_literal", "tracked_nonrust_option", "invalid_ref_exit_two"],
    "migration_versions": ["duplicate_version", "duplicate_version_same_bytes", "multiple_colliding_versions", "base_advanced_version_collision", "base_advanced_without_collision", "clean_tree", "unique_new_version", "unique_nonsequential_versions", "unallowlisted_drift", "baseline_rewrite", "protected_deletion", "exact_repair", "stale_repair", "missing_manifest_entry", "duplicate_manifest_path", "required_base_missing"],
}


def evaluate(candidate: Path, task: str, artifacts: Path | None = None) -> dict:
    rows = []
    for name in CASES[task]:
        with tempfile.TemporaryDirectory(prefix="instruction-probe-") as temp:
            root = Path(temp)
            try:
                (comment_case if task == "working_tree_guard" else migration_case)(candidate, root, name)
            except (AssertionError, subprocess.TimeoutExpired, OSError, RuntimeError) as error:
                rows.append({"probe": name, "passed": False, "detail": sanitize(str(error), root, candidate)})
            else:
                rows.append({"probe": name, "passed": True})
    result = {"task": task, "score": sum(row["passed"] for row in rows), "maximum": 16, "probes": rows}
    if artifacts is not None:
        artifacts.mkdir(parents=True, exist_ok=True)
        output = artifacts / (task + ".pyc")
        try:
            py_compile.compile(str(candidate / TASK_FILES[task]), cfile=str(output), dfile=TASK_FILES[task], doraise=True, invalidation_mode=py_compile.PycInvalidationMode.CHECKED_HASH)
            result["build"] = {"status": "passed", "artifact": output.name, "sha256": hashlib.sha256(output.read_bytes()).hexdigest()}
        except py_compile.PyCompileError as error:
            result["build"] = {"status": "failed", "detail": sanitize(str(error), candidate)}
    return result


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--candidate", type=Path, required=True)
    parser.add_argument("--task", choices=["all", *TASK_FILES], default="all")
    parser.add_argument("--output", type=Path)
    parser.add_argument("--artifacts", type=Path)
    args = parser.parse_args()
    candidate = args.candidate.resolve()
    if not candidate.is_dir() or any(not (candidate / file).is_file() for file in TASK_FILES.values()):
        parser.error("candidate must contain both original public CLI entry points")
    results = [evaluate(candidate, task, args.artifacts) for task in (TASK_FILES if args.task == "all" else [args.task])]
    payload = json.dumps({"version": 1, "tasks": results}, indent=2, ensure_ascii=False) + "\n"
    if args.output:
        args.output.parent.mkdir(parents=True, exist_ok=True)
        args.output.write_text(payload, encoding="utf-8")
    else:
        print(payload, end="")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
