#!/usr/bin/env python3
"""Guard PostgreSQL migration files against checksum drift.

Numbered migrations are embedded into the Rust binary by sqlx at compile time
and are also recorded in live databases in `_sqlx_migrations`. Editing an
already-applied migration changes the resolved checksum and can block deploys.

The baseline is the migration tree of the git base commit, so a new migration
needs no shared file. Edits to an existing migration must add an explicit entry
to the repair allowlist with the old and new checksum.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import re
import subprocess
import sys
from dataclasses import dataclass
from datetime import datetime
from pathlib import Path
from typing import Any


MIGRATIONS_DIR = "migrations/postgres"
DEFAULT_ALLOWLIST = Path("migrations/postgres/checksum-repair-allowlist.json")
MIGRATION_NAME_RE = re.compile(r"^(?P<version>[0-9]+)_.+\.sql$")
HEX64_RE = re.compile(r"^[0-9a-f]{64}$")
LAST_SEQUENTIAL_VERSION = 9999


@dataclass(frozen=True)
class Migration:
    path: str
    version: int
    sha256: str


@dataclass(frozen=True)
class RepairEntry:
    path: str
    old_sha256: str
    new_sha256: str
    issue: str
    reason: str
    covered_by_migration: str
    repair_doc: str

    @property
    def key(self) -> tuple[str, str, str]:
        return (self.path, self.old_sha256, self.new_sha256)


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        for chunk in iter(lambda: handle.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def migration_version_from_path(path: str) -> int | None:
    match = MIGRATION_NAME_RE.match(Path(path).name)
    if not match:
        return None
    return int(match.group("version"))


def validate_migration_relpath(path: str) -> str | None:
    rel = Path(path)
    if rel.is_absolute() or ".." in rel.parts:
        return f"path must be repository-relative and stay inside the repo: {path}"
    if rel.parts[:2] != ("migrations", "postgres"):
        return f"path must live under migrations/postgres: {path}"
    if migration_version_from_path(path) is None:
        return f"path is not a numbered postgres migration: {path}"
    return None


def version_collision_errors(migrations: dict[str, Migration], source: str) -> list[str]:
    paths_by_version: dict[int, list[str]] = {}
    for migration in migrations.values():
        paths_by_version.setdefault(migration.version, []).append(migration.path)
    return [
        f"{source}: duplicate migration version {version:04d}: {', '.join(sorted(paths))}"
        for version, paths in sorted(paths_by_version.items())
        if len(paths) > 1 and not (
            len(paths) == 2 and any(
                path.endswith(".up.sql")
                and path.removesuffix(".up.sql") + ".down.sql" in paths
                for path in paths
            )
        )
    ]


def version_format_error(path: str) -> str | None:
    match = MIGRATION_NAME_RE.match(Path(path).name)
    assert match is not None
    version = match.group("version")
    if len(version) == 4:
        return None
    if len(version) == 14:
        try:
            datetime.strptime(version, "%Y%m%d%H%M%S")
            return None
        except ValueError:
            pass
    return (
        f"{path}: version {version} must be a UTC YYYYMMDDHHMMSS timestamp "
        "(date -u +%Y%m%d%H%M%S)"
    )


def find_migrations(root: Path) -> dict[str, Migration]:
    migrations_dir = root / MIGRATIONS_DIR
    migrations: dict[str, Migration] = {}
    if not migrations_dir.is_dir():
        raise ValueError(f"missing migrations directory: {migrations_dir}")
    for path in sorted(migrations_dir.iterdir()):
        version = migration_version_from_path(path.name)
        if version is None or not path.is_file():
            continue
        rel_path = path.relative_to(root).as_posix()
        migrations[rel_path] = Migration(rel_path, version, sha256_file(path))
    errors = version_collision_errors(migrations, "current migrations")
    errors.extend(filter(None, map(version_format_error, migrations)))
    if errors:
        raise ValueError("\n".join(errors))
    return migrations


def git_output(root: Path, *args: str, stdin: bytes | None = None) -> bytes | None:
    try:
        result = subprocess.run(
            ["git", "-C", str(root), *args], check=False, capture_output=True, input=stdin
        )
    except OSError as exc:
        raise ValueError(f"git unavailable while reading the migration baseline: {exc}") from exc
    return result.stdout if result.returncode == 0 else None


def resolve_commit(root: Path, ref: str) -> str | None:
    if not ref:
        return None
    output = git_output(root, "rev-parse", "--verify", "--quiet", f"{ref}^{{commit}}")
    return output.decode().strip() if output else None


def migrations_at(root: Path, commit: str) -> dict[str, Migration]:
    listing = git_output(root, "ls-tree", "-z", commit, "--", f"{MIGRATIONS_DIR}/")
    blobs: list[tuple[str, int, str]] = []
    for row in (listing or b"").decode().split("\0"):
        if not row:
            continue
        meta, path = row.split("\t", 1)
        _, kind, blob = meta.split()
        version = migration_version_from_path(path)
        if kind == "blob" and version is not None:
            blobs.append((path, version, blob))
    if not blobs:
        raise ValueError(f"{commit}: no migrations; cannot verify the migration baseline")
    request = "".join(f"{blob}\n" for _, _, blob in blobs).encode()
    contents = git_output(root, "cat-file", "--batch", stdin=request)
    if contents is None:
        raise ValueError(f"{commit}: cannot read migration contents")
    migrations: dict[str, Migration] = {}
    offset = 0
    for path, version, blob in blobs:
        header_end = contents.index(b"\n", offset)
        name, kind, size = contents[offset:header_end].decode().split()
        if (name, kind) != (blob, "blob"):
            raise ValueError(f"{commit}: cannot read {path}")
        body = header_end + 1
        digest = hashlib.sha256(contents[body:body + int(size)]).hexdigest()
        migrations[path] = Migration(path, version, digest)
        offset = body + int(size) + 1
    return migrations


def load_baseline(
    root: Path, base_ref: str, require_base: bool
) -> tuple[dict[str, Migration], dict[str, Migration], list[str]]:
    warnings: list[str] = []
    base = resolve_commit(root, base_ref)
    if base is None:
        reason = f"{base_ref or 'empty base ref'} does not resolve to a commit"
        base = None if require_base else resolve_commit(root, "HEAD")
        if base is None:
            raise ValueError(reason)
        warnings.append(f"{reason}; comparing migrations with HEAD only")
    fork = git_output(root, "merge-base", "HEAD", base)
    if not fork:
        raise ValueError(
            f"cannot determine merge-base of HEAD and {base_ref}; "
            "fetch full shared Git history before running the guard"
        )
    fork_commit = fork.decode().strip()
    base_migrations = migrations_at(root, base)
    if fork_commit == base:
        return base_migrations, base_migrations, warnings
    return base_migrations, migrations_at(root, fork_commit), warnings


def load_json_file(path: Path) -> Any:
    with path.open("r", encoding="utf-8") as handle:
        return json.load(handle)


def parse_allowlist(
    data: Any,
    source: str,
) -> tuple[dict[tuple[str, str, str], RepairEntry], list[str]]:
    errors: list[str] = []
    if not isinstance(data, dict):
        return {}, [f"{source}: allowlist must be a JSON object"]
    entries = data.get("repairs", [])
    if not isinstance(entries, list):
        return {}, [f"{source}: repairs must be a list"]

    repairs: dict[tuple[str, str, str], RepairEntry] = {}
    required = [
        "path",
        "old_sha256",
        "new_sha256",
        "issue",
        "reason",
        "covered_by_migration",
        "repair_doc",
    ]
    for idx, entry in enumerate(entries):
        prefix = f"{source}: repairs[{idx}]"
        if not isinstance(entry, dict):
            errors.append(f"{prefix}: entry must be an object")
            continue
        missing = [
            field
            for field in required
            if not isinstance(entry.get(field), str) or not entry.get(field).strip()
        ]
        if missing:
            errors.append(f"{prefix}: missing non-empty field(s): {', '.join(missing)}")
            continue
        path = entry["path"]
        path_error = validate_migration_relpath(path)
        if path_error:
            errors.append(f"{prefix}: {path_error}")
            continue
        old_sha = entry["old_sha256"]
        new_sha = entry["new_sha256"]
        if not HEX64_RE.match(old_sha):
            errors.append(f"{prefix}: old_sha256 must be a lowercase SHA-256 hex digest")
            continue
        if not HEX64_RE.match(new_sha):
            errors.append(f"{prefix}: new_sha256 must be a lowercase SHA-256 hex digest")
            continue
        repair = RepairEntry(
            path=path,
            old_sha256=old_sha,
            new_sha256=new_sha,
            issue=entry["issue"].strip(),
            reason=entry["reason"].strip(),
            covered_by_migration=entry["covered_by_migration"].strip(),
            repair_doc=entry["repair_doc"].strip(),
        )
        if repair.key in repairs:
            errors.append(f"{prefix}: duplicate repair entry for {path}")
            continue
        repairs[repair.key] = repair
    return repairs, errors


def load_allowlist(
    path: Path,
    source: str,
) -> tuple[dict[tuple[str, str, str], RepairEntry], list[str]]:
    if not path.exists():
        return {}, []
    try:
        return parse_allowlist(load_json_file(path), source)
    except json.JSONDecodeError as exc:
        return {}, [f"{source}: invalid JSON: {exc}"]


def check_migrations(
    root: Path,
    migrations: dict[str, Migration],
    allowlist_path: Path,
    base_ref: str,
    require_base: bool = False,
) -> tuple[list[str], list[str], list[str]]:
    allowed: list[str] = []
    repairs, errors = load_allowlist(allowlist_path, str(allowlist_path))
    if errors:
        return errors, [], allowed
    base, fork, warnings = load_baseline(root, base_ref, require_base)

    # Versions added at the base tip stay reserved after a fork.
    # Deduplicate shared migration paths before checking for collisions.
    errors.extend(version_collision_errors({**base, **migrations}, "base and current migrations"))
    for path in sorted(set(fork) - set(migrations)):
        errors.append(f"{path}: protected migration from the base commit was deleted")

    for path, current in migrations.items():
        baseline = base.get(path) or fork.get(path)
        if baseline is None:
            if current.version <= LAST_SEQUENTIAL_VERSION:
                warnings.append(
                    f"{path}: sequential versions collide across branches; "
                    "name new migrations with date -u +%Y%m%d%H%M%S"
                )
            continue
        if current.sha256 in (baseline.sha256, fork.get(path, baseline).sha256):
            continue
        repair = repairs.get((path, baseline.sha256, current.sha256))
        if repair is None:
            errors.append(
                f"{path}: checksum drift without repair allowlist "
                f"(base={baseline.sha256}, current={current.sha256})"
            )
            continue
        allowed.append(
            f"{path}: repair allowlisted by {repair.issue} "
            f"(old={repair.old_sha256}, new={repair.new_sha256})"
        )

    for path, old_sha, new_sha in sorted(repairs):
        if path not in migrations or migrations[path].sha256 != new_sha:
            errors.append(
                f"{path}: stale repair allowlist entry does not match the current file "
                f"(old={old_sha}, new={new_sha})"
            )

    return errors, warnings, allowed


def parse_args(argv: list[str]) -> argparse.Namespace:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--root", type=Path, default=Path.cwd(), help="repository root")
    parser.add_argument(
        "--allowlist",
        type=Path,
        default=None,
        help=f"repair allowlist path (default: {DEFAULT_ALLOWLIST})",
    )
    parser.add_argument(
        "--base-ref",
        default=None,
        help=(
            "git ref whose migrations are the baseline (default: origin/main); without "
            "--require-base an unresolvable ref falls back to HEAD"
        ),
    )
    parser.add_argument(
        "--require-base",
        action="store_true",
        help="fail if the git base ref does not resolve to a commit (for CI guards)",
    )
    return parser.parse_args(argv)


def resolve_repo_path(root: Path, path: Path) -> Path:
    if path.is_absolute():
        return path.resolve()
    return (root / path).resolve()


def main(argv: list[str] | None = None) -> int:
    args = parse_args(argv or sys.argv[1:])
    root = args.root.resolve()
    allowlist_path = resolve_repo_path(root, args.allowlist or DEFAULT_ALLOWLIST)
    if args.base_ref is None:
        base_ref = os.environ.get("AGENTDESK_MIGRATION_GUARD_BASE_REF") or "origin/main"
    else:
        base_ref = args.base_ref

    try:
        migrations = find_migrations(root)
        errors, warnings, allowed = check_migrations(
            root=root,
            migrations=migrations,
            allowlist_path=allowlist_path,
            base_ref=base_ref,
            require_base=args.require_base,
        )
    except ValueError as exc:
        print(f"ERROR: {exc}", file=sys.stderr)
        return 1

    for warning in warnings:
        print(f"WARNING: {warning}", file=sys.stderr)
    for item in allowed:
        print(f"ALLOWLISTED: {item}")
    if errors:
        print("Postgres migration checksum guard failed:", file=sys.stderr)
        for error in errors:
            print(f"  - {error}", file=sys.stderr)
        return 1

    print(f"Postgres migration checksum guard passed ({len(migrations)} migrations protected)")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
