#!/usr/bin/env python3
"""Package one native build in the shared leader/worker layout (Python >= 3.11).

Inputs are the binary, built dashboard and explicitly selected tracked assets.
Operator configuration, credentials and workspaces are never packaged.
"""
from __future__ import annotations

import argparse
from datetime import datetime, timezone
import hashlib
import json
import os
from pathlib import Path
import shutil
import struct
import subprocess
import tarfile
import tempfile
import zipfile

from install_runtime_assets import runtime_assets, sha256
from release_source import SOURCE, sidecar, verified

TARGETS = {
    "aarch64-apple-darwin": ("darwin", "aarch64"),
    "x86_64-apple-darwin": ("darwin", "x86_64"),
    "x86_64-pc-windows-msvc": ("windows", "x86_64"),
    "aarch64-pc-windows-msvc": ("windows", "aarch64"),
    "x86_64-unknown-linux-gnu": ("linux", "x86_64"),
    "aarch64-unknown-linux-gnu": ("linux", "aarch64"),
}
WSL_ACP = ("scripts/lib/deploy_source.sh", "scripts/lib/deploy_assets.sh",
           "sidecars/acp-agents/package.json", "sidecars/acp-agents/package-lock.json",
           "sidecars/acp-agents/.npmrc", "sidecars/acp-agents/verify.mjs")


def git(root: Path, *args: str) -> str:
    return subprocess.check_output(["git", "-C", str(root), *args]).decode("utf-8")


def matching_ci_run(run: object, source: str) -> bool:
    return (isinstance(run, dict) and run.get("head_sha") == source and run.get("head_branch") == "main"
            and run.get("status") == "completed" and run.get("conclusion") == "success"
            and all(type(run.get(key)) is int and run[key] > 0 for key in ("id", "run_attempt")))


def ci_main_run(root: Path, source: str) -> dict | None:
    if not SOURCE.fullmatch(source):
        return None
    try:
        data = json.loads(subprocess.check_output(
            ["gh", "api", "--method", "GET", "repos/{owner}/{repo}/actions/workflows/ci-main.yml/runs",
             "-f", f"head_sha={source}", "-f", "branch=main", "-f", "status=success", "-f", "per_page=10"],
            cwd=root, stderr=subprocess.DEVNULL, timeout=10))
        for run in data["workflow_runs"]:
            if matching_ci_run(run, source):
                return {key: run[key] for key in ("head_sha", "head_branch", "status", "conclusion", "id", "run_attempt")}
    except (OSError, ValueError, KeyError, TypeError, subprocess.SubprocessError):
        pass
    return None


def source_provenance(root: Path, source: str, run: object) -> dict:
    evidence = dict(ci_run_id=None, ci_run_attempt=None, cargo_lock_sha256=None)
    if SOURCE.fullmatch(source):
        if matching_ci_run(run, source):
            evidence.update(ci_run_id=run["id"], ci_run_attempt=run["run_attempt"])
        try:
            lock = subprocess.check_output(
                ["git", "--no-replace-objects", "-C", str(root), "show", f"{source}:Cargo.lock"],
                stderr=subprocess.DEVNULL, timeout=5)
            evidence["cargo_lock_sha256"] = hashlib.sha256(lock).hexdigest()
        except (OSError, subprocess.SubprocessError):
            pass
    return evidence


def verify_binary(path: Path, target: str) -> None:
    """Reject a stale binary from another OS/CPU before publishing its name."""
    system, arch = TARGETS[target]
    with path.open("rb") as stream:
        header = stream.read(64)
        if system == "windows" and header[:2] == b"MZ" and len(header) == 64:
            stream.seek(struct.unpack_from("<I", header, 60)[0])
            pe = stream.read(6)
            expected = 0x8664 if arch == "x86_64" else 0xAA64
            valid = len(pe) == 6 and pe[:4] == b"PE\0\0" and struct.unpack_from("<H", pe, 4)[0] == expected
        elif system == "linux" and header[:6] == b"\x7fELF\x02\x01" and len(header) >= 20:
            valid = struct.unpack_from("<H", header, 18)[0] == (62 if arch == "x86_64" else 183)
        elif system == "darwin" and header[:4] == b"\xcf\xfa\xed\xfe" and len(header) >= 8:
            valid = struct.unpack_from("<I", header, 4)[0] == (0x01000007 if arch == "x86_64" else 0x0100000C)
        else:
            valid = False
    if not valid:
        raise ValueError(f"binary format/architecture does not match {target}: {path.name}")


def copy_file(source: Path, destination: Path, boundary: Path) -> None:
    # Resolve parent links too; never dereference a link outside the source tree.
    if source.is_symlink() or not source.is_file() or not source.resolve().is_relative_to(boundary.resolve()):
        raise ValueError(f"release asset is missing, linked or outside its source tree: {source}")
    destination.parent.mkdir(parents=True, exist_ok=True)
    shutil.copyfile(source, destination)
    destination.chmod(0o755 if source.suffix == ".sh" or os.access(source, os.X_OK) else 0o644)


def write_json(path: Path, data: object) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(data, indent=2, sort_keys=True) + "\n", encoding="utf-8", newline="\n")


def package(root: Path, binary: Path, target: str, output: Path, dashboard: bool = True,
            profile: str = "release", *, source_record: Path | None = None) -> Path:
    import tomllib
    from install_runtime_assets import asset_history

    if profile not in {"release", "release-fast"}:
        raise ValueError("unsupported build profile")
    system, arch = TARGETS[target]
    verify_binary(binary, target)
    if dashboard and not (root / "dashboard/dist/index.html").is_file():
        raise ValueError("dashboard/dist/index.html is missing; build it or explicitly use --without-dashboard")
    version = tomllib.loads((root / "Cargo.toml").read_text(encoding="utf-8"))["package"]["version"]
    head = git(root, "rev-parse", "HEAD").strip()
    dirty = bool(git(root, "status", "--porcelain", "--untracked-files=normal").strip())
    migrations = sorted((root / "migrations/postgres").glob("*.sql"))
    generated = datetime.now(timezone.utc).isoformat(timespec="seconds").replace("+00:00", "Z")
    name = f"agentdesk-{system}-{arch}"
    filename = f"{name}.{'zip' if system == 'windows' else 'tar.gz'}"
    output.mkdir(parents=True, exist_ok=True)
    # Cleanup owns only this fresh staging tree, never an installation directory.
    with tempfile.TemporaryDirectory(prefix=".agentdesk-package-", dir=output) as temporary:
        scratch = Path(temporary)
        staging = scratch / name
        staging.mkdir()
        binary_name = "agentdesk.exe" if system == "windows" else "agentdesk"
        staged_binary = staging / binary_name
        copy_file(binary, staged_binary, binary.parent)
        staged_binary.chmod(0o755)
        verified_head = ""
        if source_record is not None and not dirty:
            witness = verified(source_record, staged_binary)
            if witness is not None and (witness["source_sha"], witness["target"]) == (head, target):
                verified_head = head
                write_json(sidecar(staged_binary), witness)
        try:
            ci_run = json.loads(os.environ.get("AGENTDESK_RELEASE_CI_RUN", "null"))
        except (ValueError, RecursionError):
            ci_run = None
        assets = git(root, "ls-files", "-z", "--", *runtime_assets(root)).split("\0")[:-1]
        bundled = WSL_ACP if target == "x86_64-unknown-linux-gnu" else ()
        for relative in (*assets, *bundled):
            copy_file(root / relative, staging / relative, root)
        if dashboard:
            dashboard_root = root / "dashboard/dist"
            for source in sorted(dashboard_root.rglob("*")):
                if source.is_symlink():
                    raise ValueError(f"dashboard asset is a symlink: {source}")
                if source.is_file():
                    copy_file(source, staging / "dashboard/dist" / source.relative_to(dashboard_root), dashboard_root)
        (staging / "VERSION").write_text(f"{version}\n", encoding="utf-8")
        source_manifest = {
            "generated_at": generated, "repo_head": head, "repo_dirty": str(dirty).lower(),
            "latest_postgres_migration": migrations[-1].name if migrations else None,
            "build_profile": profile, **source_provenance(root, verified_head, ci_run),
        }
        write_json(staging / "runtime/release-source.json", source_manifest)
        manifest = {
            "schema_version": 1, "version": version, "target": target,
            "dashboard_included": dashboard, **source_manifest,
            "asset_history": asset_history(root, head, assets),
            "files": {p.relative_to(staging).as_posix(): sha256(p) for p in sorted(staging.rglob("*")) if p.is_file()},
        }
        write_json(staging / "release-manifest.json", manifest)
        archive = scratch / filename
        if system == "windows":
            with zipfile.ZipFile(archive, "w", compression=zipfile.ZIP_DEFLATED, compresslevel=9) as bundle:
                for path in sorted(staging.rglob("*")):
                    if path.is_file():
                        bundle.write(path, path.relative_to(scratch).as_posix())
        else:
            with tarfile.open(archive, "w:gz", compresslevel=9) as bundle:
                bundle.add(staging, arcname=name)
        digest = sha256(archive)
        os.replace(archive, output / filename)
        (output / f"{filename}.sha256").write_text(f"{digest}  {filename}\n", encoding="utf-8", newline="\n")
        # Preserve install.sh's checksums.txt contract for sequential builds.
        # The Actions publish job aggregates these per-artifact sidecars.
        checksums = "".join(p.read_text(encoding="utf-8") for p in sorted(output.glob("agentdesk-*.sha256")))
        (output / "checksums.txt").write_text(checksums, encoding="utf-8", newline="\n")
    return output / filename


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--root", type=Path, default=Path(__file__).resolve().parent.parent)
    parser.add_argument("--binary", required=True, type=Path)
    parser.add_argument("--target", required=True, choices=TARGETS)
    parser.add_argument("--output", type=Path)
    parser.add_argument("--source-record", type=Path)
    parser.add_argument("--without-dashboard", action="store_true")
    parser.add_argument("--profile", choices=["release", "release-fast"], default="release")
    args = parser.parse_args()
    try:
        artifact = package(args.root.resolve(), args.binary.resolve(), args.target,
                           (args.output or args.root / "dist").resolve(), not args.without_dashboard, args.profile,
                           source_record=args.source_record)
    except (OSError, ValueError, subprocess.CalledProcessError) as error:
        parser.exit(1, f"Release packaging failed: {error}\n")
    print(f"Artifact: {artifact}\nSHA-256: {sha256(artifact)}")


if __name__ == "__main__":
    main()
