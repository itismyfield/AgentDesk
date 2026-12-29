#!/usr/bin/env python3
"""Verify the exact release matrix and its contents before publishing."""
from __future__ import annotations

import argparse
import hashlib
import json
import os
from pathlib import Path, PurePosixPath
import re
import tarfile
import zipfile

from package_release import TARGETS, sha256

LINUX = "x86_64-unknown-linux-gnu"
PUBLISH_TARGETS = {LINUX, "aarch64-apple-darwin", "x86_64-pc-windows-msvc"}
PREVIOUS_COMMIT = "78773b7d7e835a097f0e19543a5877c6d2f85720"
PREVIOUS_VERSION = "0.1.3"
NATIVE = ("install", "start", "version")
PREPARATION = ("comparison", "environment")
SCENARIOS = ("clean_restore", "upgrade_once", "rollback_guard", "restore_backup")


def previous_source(digest: str) -> dict:
    if not re.fullmatch("[a-f0-9]{64}", digest):
        raise ValueError("missing previous build digest")
    return dict(kind="source", commit=PREVIOUS_COMMIT, version=PREVIOUS_VERSION, sha256=digest)


def unique_fields(pairs):
    if len(dict(pairs)) != len(pairs):
        raise ValueError("duplicate field in candidate result")
    return dict(pairs)


def verify_results(directory, verified, commit, version):
    paths = {target: directory / f"candidate-{target}.json" for target, _ in verified}
    if len(paths) != len(verified) or set(paths.values()) != set(directory.glob("candidate-*.json")):
        raise ValueError("missing, duplicate or unexpected candidate report")
    run = os.environ.get("GITHUB_RUN_ID")
    if not run:
        raise ValueError("missing candidate run identity")
    for target, digest in verified:
        data = json.loads(paths[target].read_bytes(), object_pairs_hook=unique_fields)
        if not isinstance(data, dict) or not isinstance(data.get("stages"), list):
            raise ValueError(f"{target} invalid stage report")
        stages = data.pop("stages")
        previous = None
        rollback = None
        if target == LINUX:
            previous = previous_source(os.environ.get("PREVIOUS_SHA256", ""))
            if previous["commit"] == commit or previous["sha256"] == digest:
                raise ValueError("candidate cannot be its own comparison build")
            rollback = os.environ.get("ROLLBACK_COMMIT")
            if rollback not in (commit, PREVIOUS_COMMIT):
                raise ValueError("missing or unrelated rollback target")
        if data != dict(target=target, commit=commit, version=version, sha256=digest, run=run,
                        previous=previous, rollback_commit=rollback):
            raise ValueError(f"{target} candidate build identity mismatch")
        required = NATIVE + PREPARATION + SCENARIOS
        for name in required:
            expected = "pass" if name in NATIVE or target == LINUX else "not_run"
            if stages.count([name, expected]) != 1:
                raise ValueError(f"{target} {name} missing, repeated or incorrect result")
        if len(stages) != len(required):
            raise ValueError(f"{target} unexpected or duplicate stage")


def verify_archive(archive: Path, commit: str, version: str, *, allow_dirty: bool = False, profile: str | None = None) -> str:
    target, _ = _verify_archive(archive, commit, version, allow_dirty=allow_dirty, profile=profile)
    return target


def _verify_archive(
    archive: Path, commit: str, version: str, *, allow_dirty: bool = False, profile: str | None = None
) -> tuple[str, str]:
    sidecar = archive.with_name(archive.name + ".sha256")
    checksum = sidecar.read_text(encoding="utf-8").split()
    archive_digest = sha256(archive)
    if checksum != [archive_digest, archive.name]:
        raise ValueError(f"archive checksum mismatch: {archive.name}")
    prefix = archive.name.removesuffix(".tar.gz").removesuffix(".zip")
    with zipfile.ZipFile(archive) if archive.suffix == ".zip" else tarfile.open(archive) as bundle:
        if isinstance(bundle, zipfile.ZipFile):
            members = bundle.infolist()
            names = [m.filename for m in members if not m.is_dir()]
            if any((m.external_attr >> 16) & 0o170000 == 0o120000 for m in members):
                raise ValueError("release contains a symlink")
            open_member = bundle.open
        else:
            members = bundle.getmembers()
            if any(not (m.isfile() or m.isdir()) for m in members):
                raise ValueError("release contains a link or special file")
            names = [m.name for m in members if m.isfile()]
            open_member = bundle.extractfile
        if len(names) != len(set(names)):
            raise ValueError("release contains duplicate paths")
        for name in names:
            path = PurePosixPath(name)
            if path.is_absolute() or ".." in path.parts or "\\" in name or path.parts[0] != prefix:
                raise ValueError(f"unsafe release member: {name}")
        manifest_path = f"{prefix}/release-manifest.json"
        with open_member(manifest_path) as stream:
            raw = stream.read(4 * 1024 * 1024 + 1)
        if len(raw) > 4 * 1024 * 1024:
            raise ValueError("release manifest exceeds 4 MiB")
        manifest = json.loads(raw)
        target = manifest.get("target")
        if target not in TARGETS or manifest.get("schema_version") != 1:
            raise ValueError("unsupported release target or manifest schema")
        system, arch = TARGETS[target]
        expected_name = f"agentdesk-{system}-{arch}.{'zip' if system == 'windows' else 'tar.gz'}"
        if archive.name != expected_name:
            raise ValueError("archive name disagrees with its target")
        if manifest.get("repo_head") != commit or manifest.get("version") != version:
            raise ValueError("release source/version does not match the publishing commit")
        if manifest.get("build_profile") not in {"release", "release-fast"} or (profile and manifest["build_profile"] != profile):
            raise ValueError("release build profile does not match the publishing profile")
        if not allow_dirty and manifest.get("repo_dirty") != "false":
            raise ValueError("refusing to publish an artifact from a dirty checkout")
        if manifest.get("dashboard_included") is not True:
            raise ValueError("the common published release must include the dashboard")
        expected_files = manifest.get("files", {})
        actual_files = {name.removeprefix(prefix + "/") for name in names if name != manifest_path}
        if set(expected_files) != actual_files:
            raise ValueError("archive contents differ from the release manifest")
        required = {"agentdesk.exe" if system == "windows" else "agentdesk",
                    "VERSION", "runtime/release-source.json", "dashboard/dist/index.html"}
        if not required.issubset(actual_files):
            raise ValueError("required runtime files are missing")
        for relative, expected_digest in expected_files.items():
            digest = hashlib.sha256()
            with open_member(f"{prefix}/{relative}") as stream:
                for chunk in iter(lambda: stream.read(1024 * 1024), b""):
                    digest.update(chunk)
            if digest.hexdigest() != expected_digest:
                raise ValueError(f"runtime file checksum mismatch: {relative}")
        with open_member(f"{prefix}/runtime/release-source.json") as stream:
            runtime = json.load(stream)
        if any(runtime.get(k) != manifest.get(k) for k in (
                "repo_head", "repo_dirty", "latest_postgres_migration", "generated_at", "build_profile")):
            raise ValueError("runtime source identity differs from the release manifest")
    return target, archive_digest


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("directory", type=Path)
    parser.add_argument("--commit", required=True)
    parser.add_argument("--version", required=True)
    parser.add_argument("--target", action="append", required=True, choices=TARGETS)
    parser.add_argument("--profile", choices=["release", "release-fast"])
    parser.add_argument("--require-results", action="store_true")
    args = parser.parse_args()
    archives = sorted([*args.directory.glob("agentdesk-*.tar.gz"), *args.directory.glob("agentdesk-*.zip")])
    try:
        verified = [
            _verify_archive(archive, args.commit, args.version, profile=args.profile)
            for archive in archives
        ]
        targets = [target for target, _ in verified]
        if sorted(targets) != sorted(args.target):
            raise ValueError(f"release matrix incomplete or duplicated: expected {args.target}, got {targets}")
        if args.require_results or PUBLISH_TARGETS.issubset(targets):
            verify_results(args.directory, verified, args.commit, args.version)
        checksums = "".join(
            f"{digest}  {archive.name}\n" for archive, (_, digest) in zip(archives, verified)
        )
        (args.directory / "checksums.txt").write_text(checksums, encoding="utf-8", newline="\n")
    except (OSError, ValueError, KeyError, tarfile.TarError, zipfile.BadZipFile) as error:
        parser.exit(1, f"Release verification failed for {args.version}: {error}\n")
    print(f"Verified {len(archives)} release artifacts for {args.commit}")


if __name__ == "__main__":
    main()
