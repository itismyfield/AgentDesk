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
import sys
import tarfile
import tempfile
import zipfile

from install_runtime_assets import runtime_assets
from release_source import sidecar, verified

TARGETS = {
    "aarch64-apple-darwin": ("darwin", "aarch64"),
    "x86_64-apple-darwin": ("darwin", "x86_64"),
    "x86_64-pc-windows-msvc": ("windows", "x86_64"),
    "aarch64-pc-windows-msvc": ("windows", "aarch64"),
    "x86_64-unknown-linux-gnu": ("linux", "x86_64"),
    "aarch64-unknown-linux-gnu": ("linux", "aarch64"),
}


def git(root: Path, *args: str) -> str:
    return subprocess.check_output(["git", "-C", str(root), *args]).decode("utf-8")


def sha256(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as stream:
        for chunk in iter(lambda: stream.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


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


def download_census_evidence(root: Path, directory: Path) -> tuple[str, str]:
    reason = "could not query CI Main for the deploy SHA"
    try:
        head = git(root, "rev-parse", "HEAD").strip()
        run = subprocess.check_output([
            "gh", "api", "--method", "GET", "repos/{owner}/{repo}/actions/workflows/ci-main.yml/runs",
            "-f", f"head_sha={head}", "-f", "branch=main", "-f", "status=success", "-f", "per_page=1",
            "--jq", r'.workflow_runs[0] | select(. != null) | "\(.id) \(.run_attempt)"',
        ], cwd=root, text=True, stderr=subprocess.DEVNULL, timeout=10).split()
        if not run:
            raise ValueError("no successful CI Main run for the deploy SHA")
        run_id, attempt = run
        if attempt != "1":
            raise ValueError("CI Main run attempt is not 1")
        reason = "could not download the CI Main evidence artifact"
        subprocess.run(["gh", "run", "download", run_id, "--name", f"legacy-body-census-test-evidence-{attempt}",
                        "--dir", str(directory)], cwd=root, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
                       timeout=15, check=True)
        return run_id, attempt
    except (OSError, subprocess.SubprocessError):
        raise ValueError(reason) from None


def preserve_census_rollback(manifest: Path, files: dict[str, Path]) -> None:
    attestation = json.loads(manifest.read_bytes()).get("legacy_body_census", {})
    if attestation.get("available") is not True:
        return
    for kind, path in files.items():
        backup = path.with_suffix(".json.prev")
        if backup.is_file():
            continue
        raw = path.read_bytes()
        if hashlib.sha256(raw).hexdigest() != attestation.get(f"{kind}_sha256"):
            raise ValueError("could not preserve previous census evidence")
        with tempfile.TemporaryDirectory(dir=path.parent) as scratch:
            temporary = Path(scratch) / path.name
            temporary.write_bytes(raw)
            temporary.replace(backup)


def census_bundle(root: Path, staging: Path, head: str, dirty: bool, binary: Path, *,
                  log_unavailable: bool = False, rollback_manifest: Path | None = None) -> dict:
    # Optional observation must never change whether the native release can be packaged.
    try:
        if dirty:
            raise ValueError("source checkout is dirty or its status is unknown")
        attempt = os.environ["AGENTDESK_CENSUS_CI_RUN_ATTEMPT"]
        if attempt != "1":
            raise ValueError("CI Main run attempt is not 1")
        directory = Path(os.environ["AGENTDESK_CENSUS_EVIDENCE_DIR"])
        files = {kind:(directory / f"legacy_body_census-test-{kind}.json").read_bytes()
                 for kind in ("evidence", "identity")}
        proof, identity = (json.loads(files[k]) for k in ("evidence", "identity"))
        expected = {"build_sha":head, "dependency_hash":sha256(root / "Cargo.lock"),
                    "census_hash":sha256(root / "scripts/tui_o_body_probes.json"),
                    "ci_run_id":os.environ["AGENTDESK_CENSUS_CI_RUN_ID"],
                    "ci_run_attempt":attempt}
        if (not expected["ci_run_id"]
            or any(proof.get(k) != v or identity.get(k) != v for k, v in expected.items())
            or any(proof.get(k) != identity.get(k) or not identity.get(k)
                   for k in ("binary_sha256", "required_test_ids", "archive_sha256", "plan_digest"))):
            raise ValueError("CI evidence does not match the deploy SHA or CI run identity")
        runtime_hash = sha256(binary)
        destinations = {kind: staging / f"runtime/legacy_body_census-test-{kind}.json" for kind in files}
        if rollback_manifest is not None and rollback_manifest.is_file():
            preserve_census_rollback(rollback_manifest, destinations)
        for kind, path in destinations.items():
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_bytes(files[kind])
        return {"available":True, **{f"{k}_sha256":hashlib.sha256(v).hexdigest() for k, v in files.items()},
                "runtime_binary_sha256":runtime_hash, "ci_run_id":expected["ci_run_id"],
                "ci_run_attempt":expected["ci_run_attempt"]}
    except (OSError, ValueError, KeyError, TypeError, AttributeError) as error:
        if log_unavailable:
            print(f"▸ Census attestation skipped: {error}", file=sys.stderr)
        return {"available":False}


def package(root: Path, binary: Path, target: str, output: Path, dashboard: bool = True,
            profile: str = "release", *, source_record: Path | None = None) -> Path:
    import tomllib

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
        if source_record is not None and not dirty:
            witness = verified(source_record, staged_binary)
            if witness is not None and (witness["source_sha"], witness["target"]) == (head, target):
                write_json(sidecar(staged_binary), witness)
        assets = git(root, "ls-files", "-z", "--", *runtime_assets(root)).split("\0")
        for relative in filter(None, assets):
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
            "build_profile": profile,
        }
        source_manifest["legacy_body_census"] = census_bundle(root, staging, head, dirty, binary)
        write_json(staging / "runtime/release-source.json", source_manifest)
        manifest = {
            "schema_version": 1, "version": version, "target": target,
            "dashboard_included": dashboard, **source_manifest,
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
    if sys.argv[1:2] == ["download-census"]:
        try:
            root, directory = sys.argv[2:]
            print(*download_census_evidence(Path(root), Path(directory)))
        except ValueError as error:
            sys.exit(f"▸ Census attestation skipped: {error}")
        return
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
