#!/usr/bin/env python3
"""Create text-only variants as independent, history-free Git repositories."""
from __future__ import annotations

import argparse
import hashlib
import json
import os
from pathlib import Path
import random
import shutil
import subprocess
import tarfile
import uuid


DOMAIN_PATHS = (
    "docs/postgres-migration-checksum-repair.md",
    "docs/agent-maintenance/comment-language-policy.md",
    "docs/agent-maintenance/test-policy.md",
)
TEXT_SUFFIXES = {".md", ".markdown", ".mdown", ".mdc", ".rst", ".adoc", ".asciidoc"}
WRITABLE = (
    "scripts/check_comment_only_change.py",
    "scripts/check_postgres_migration_checksums.py",
    "tests/test_comment_only_change.py",
    "tests/test_postgres_migration_checksum_guard.py",
)
EXCLUDE_PREFIXES = ("audit/", "scripts/instruction_eval/", "docs/generated/instruction-audit/")


def git(root: Path, *args: str, env: dict | None = None) -> bytes:
    return subprocess.run(["git", "-C", str(root), *args], capture_output=True,
                          check=True, env=env).stdout


def text_path(path: str) -> bool:
    return (Path(path).suffix.lower() in TEXT_SUFFIXES
            or Path(path).name in {".cursorrules", ".clinerules", ".windsurfrules"}
            or path.startswith((".cursor/rules/", ".claude/rules/", ".codex/rules/")))


def archive(root: Path, revision: str, target: Path) -> None:
    target.mkdir(parents=True)
    process = subprocess.Popen(["git", "-C", str(root), "archive", revision], stdout=subprocess.PIPE)
    assert process.stdout is not None
    with tarfile.open(fileobj=process.stdout, mode="r|") as stream:
        stream.extractall(target, filter="data")
    if process.wait() != 0:
        raise RuntimeError("git archive failed")


def tree_digest(root: Path, *, text: bool) -> str:
    digest = hashlib.sha256()
    paths = sorted(p for p in root.rglob("*") if ".git" not in p.relative_to(root).parts
                   and (p.is_file() or p.is_symlink()))
    for path in paths:
        name = path.relative_to(root).as_posix()
        if text_path(name) != text:
            continue
        data = str(path.readlink()).encode() if path.is_symlink() else path.read_bytes()
        mode = "symlink" if path.is_symlink() else "executable" if path.stat().st_mode & 0o111 else "regular"
        digest.update(name.encode() + b"\0" + mode.encode() + b"\0" + data + b"\0")
    return digest.hexdigest()


def prepare(source: Path, code_revision: str, text_revision: str, output: Path) -> dict:
    if output.exists():
        raise ValueError("output must not already exist; each preparation is fresh")
    output.mkdir(parents=True)
    common = output / "common"
    archive(source, code_revision, common)
    for prefix in EXCLUDE_PREFIXES:
        path = common / prefix
        if path.is_dir():
            shutil.rmtree(path)
    for path in list(common.rglob("*")):
        if path.is_file() and (text_path(path.relative_to(common).as_posix())
                               or path.name.startswith("test_instruction_eval")):
            path.unlink()
    originals = {}
    for name in git(source, "ls-tree", "-r", "--name-only", "-z", text_revision).decode().split("\0"):
        if name and text_path(name):
            originals[name] = git(source, "show", f"{text_revision}:{name}")
    for name in DOMAIN_PATHS:
        if name not in originals:
            raise ValueError(f"missing preregistered domain text: {name}")
    baseline_digest = tree_digest(common, text=False)
    order = random.Random("agentdesk-instruction-ablation-20261204-v1")
    trials = []
    for replicate in range(1, 4):
        conditions = ["A", "B", "C"]
        order.shuffle(conditions)
        for condition in conditions:
            label = uuid.uuid4().hex[:12]
            directory = output / "runs" / label
            repository = directory / "repo"
            shutil.copytree(common, repository, symlinks=True)
            selected = originals if condition == "A" else {
                name: originals[name] for name in DOMAIN_PATHS} if condition == "B" else {}
            for name, content in selected.items():
                path = repository / name
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_bytes(content)
            git(repository, "init", "-q", "-b", "candidate")
            git(repository, "config", "user.name", "Evaluation")
            git(repository, "config", "user.email", "evaluation@example.invalid")
            git(repository, "config", "core.hooksPath", "/dev/null")
            git(repository, "add", "-A")
            environment = {**os.environ, "GIT_AUTHOR_DATE": "2026-12-04T00:00:00Z",
                           "GIT_COMMITTER_DATE": "2026-12-04T00:00:00Z"}
            git(repository, "commit", "-q", "-m", "Evaluation starting point", env=environment)
            commit = git(repository, "rev-parse", "HEAD").decode().strip()
            if git(repository, "status", "--porcelain") or git(repository, "remote"):
                raise ValueError("trial is not a clean, remote-free snapshot")
            if len(git(repository, "rev-list", "--parents", "-n", "1", "HEAD").split()) != 1:
                raise ValueError("trial exposes prior commit history")
            code_digest = tree_digest(repository, text=False)
            if code_digest != baseline_digest:
                raise ValueError("conditions differ in non-text files")
            session = {
                "root": str(repository), "log": str(directory / "tools.jsonl"),
                "writable_paths": list(WRITABLE), "max_calls": 50,
                "deadline_epoch": 0,
                "test_modules": {"comment": ["tests.test_comment_only_change"],
                                 "migration": ["tests.test_postgres_migration_checksum_guard"]},
            }
            (directory / "session.json").write_text(json.dumps(session, indent=2) + "\n")
            (directory / "docs.json").write_text(json.dumps({"paths": sorted(selected)}) + "\n")
            trials.append({"id": label, "condition": condition, "replicate": replicate,
                           "root": str(repository), "initial_commit": commit,
                           "source_sha256": code_digest, "text_sha256": tree_digest(repository, text=True),
                           "text_files": len(selected), "text_bytes": sum(map(len, selected.values())),
                           "task_order": ["comment", "migration"] if replicate != 2 else ["migration", "comment"],
                           "session": str(directory / "session.json")})
    shutil.rmtree(common)
    result = {"schema_version": 1, "code_revision": code_revision, "text_revision": text_revision,
              "source_sha256": baseline_digest, "root_instruction_bytes": 0,
              "repository_skill_prose_files": 0, "domain_paths": list(DOMAIN_PATHS),
              "excluded_identically": list(EXCLUDE_PREFIXES), "trials": trials}
    (output / "assignment.json").write_text(json.dumps(result, indent=2) + "\n")
    return result


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--source", type=Path, required=True)
    parser.add_argument("--code-revision", required=True)
    parser.add_argument("--text-revision", required=True)
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    result = prepare(args.source.resolve(), args.code_revision, args.text_revision, args.output.resolve())
    print(json.dumps({"trials": len(result["trials"]), "source_sha256": result["source_sha256"]}))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
