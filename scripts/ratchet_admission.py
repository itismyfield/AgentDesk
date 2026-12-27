from __future__ import annotations

import os
import subprocess
import tomllib
from pathlib import Path


def parse_cap_table(text: str, table_name: str) -> dict[str, int]:
    """Parse one path -> positive integer cap table from TOML text."""

    parsed = tomllib.loads(text)
    table = parsed.get(table_name, {})
    if not isinstance(table, dict):
        raise ValueError(f"[{table_name}] must be a TOML table")

    caps: dict[str, int] = {}
    for file, cap in table.items():
        if not isinstance(file, str) or not file:
            raise ValueError(f"[{table_name}] contains an invalid file key")
        if isinstance(cap, bool) or not isinstance(cap, int) or cap <= 0:
            raise ValueError(
                f"[{table_name}] cap for {file!r} must be a positive integer"
            )
        caps[file] = cap
    return caps


def _run_git(repo_root: Path, args: list[str]) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        ["git", "-C", str(repo_root), *args],
        check=False,
        capture_output=True,
        text=True,
    )


def comparison_base(repo_root: Path, *, local_ref: str | None = None) -> tuple[str | None, str | None]:
    """Resolve a comparison SHA from PR provenance or a local merge-base.

    Outside PRs, a caller-supplied local_ref takes precedence over environment
    inputs and requires that ref to resolve.
    """
    if os.environ.get("GFP_EVENT_NAME") == "pull_request":
        try:
            def oid(ref):
                result = _run_git(repo_root, ["rev-parse", "--verify", f"{ref}^{{commit}}"])
                if result.returncode or not result.stdout.strip():
                    raise ValueError(f"cannot resolve ratchet object {ref!r}")
                return result.stdout.strip()
            candidate = oid(os.environ.get("GFP_CANDIDATE_SHA", ""))
            event_base = oid(os.environ.get("GFP_BASE_SHA", ""))
            head = oid(os.environ.get("GFP_HEAD_SHA", ""))
            parents = _run_git(repo_root, ["rev-list", "--parents", "-n1", candidate])
            lineage = parents.stdout.split()
            if (parents.returncode or oid("HEAD") != candidate or len(lineage) != 3
                    or lineage[0] != candidate or lineage[2] != head):
                raise ValueError("ratchet candidate/base/head provenance mismatch")
            ancestry = _run_git(repo_root, ["merge-base", "--is-ancestor", event_base, lineage[1]])
            if ancestry.returncode:
                raise ValueError("ratchet comparison base ancestry unavailable or invalid")
            return lineage[1], None
        except ValueError as error:
            return None, str(error)
    configured = local_ref or os.environ.get("RATCHET_ADMISSION_BASE_REF")
    github_base = os.environ.get("GITHUB_BASE_REF")
    candidates = ([configured] if configured else
                  ([f"origin/{github_base}"] if github_base else ["origin/main", "main"]))
    for candidate in candidates:
        result = _run_git(repo_root, ["merge-base", "HEAD", candidate])
        if result.returncode == 0 and result.stdout.strip():
            return result.stdout.strip(), None
    return None, "cannot resolve a ratchet comparison base: " + ", ".join(candidates)
