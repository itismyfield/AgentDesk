#!/usr/bin/env python3
"""Install release-owned assets without replacing operator-owned files."""
from __future__ import annotations

import argparse
from contextlib import redirect_stdout
import hashlib
import io
import json
import os
from pathlib import Path, PurePosixPath
import shutil
import subprocess
import sys
import tarfile
import tempfile


def runtime_assets(root: Path, contract: Path | None = None) -> tuple[str, ...]:
    assets = tuple(line.strip() for line in
                   (contract or root / "scripts/runtime-assets.txt").read_text(encoding="utf-8").splitlines()
                   if line.strip() and not line.lstrip().startswith("#"))
    for asset in assets:
        path = PurePosixPath(asset)
        if path.is_absolute() or ".." in path.parts or "\\" in asset or str(path) != asset or asset == ".":
            raise ValueError(f"unsafe runtime asset: {asset}")
    return assets


def asset_history(root, revision, paths):
    if not paths:
        return {}
    git = ["git", "--no-replace-objects", "-C", str(root)]
    changes = subprocess.check_output([*git, "log", "--first-parent", "--no-renames", "--raw", "-z",
                                       "--no-abbrev", "--format=", revision, "--", *paths]).split(b"\0")
    versions = [(path.decode(), entry.split()[3]) for entry, path in zip(changes[::2], changes[1::2])
                if entry.split()[1] in (b"100644", b"100755")]
    blobs = io.BytesIO(subprocess.check_output([*git, "cat-file", "--batch"],
                                               input=b"".join(oid + b"\n" for _, oid in versions)))
    history = {}
    for path, oid in versions:
        found, kind, size = blobs.readline().split()
        if found != oid or kind != b"blob":
            raise ValueError("unexpected runtime asset history")
        history.setdefault(path, []).append(hashlib.sha256(blobs.read(int(size))).hexdigest())
        blobs.readline()
    return history


def sha256(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as stream:
        for chunk in iter(lambda: stream.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def linked_path(root: Path, relative: Path) -> bool:
    return root.is_symlink() or any((root / parent).is_symlink()
                                    for parent in (relative, *relative.parents))


def asset_files(root: Path, contract: Path | None = None, extra=()) -> list[str]:
    assets = runtime_assets(root, contract) + extra
    if (root / ".git").exists():
        tracked = subprocess.check_output(["git", "-C", str(root), "ls-files", "-z", "--", *assets])
        files = [name for name in tracked.decode("utf-8").split("\0") if name]
    else:
        files = []
        for asset in assets:
            path = root / asset
            if path.is_dir():
                files.extend(p.relative_to(root).as_posix() for p in path.rglob("*") if p.is_file())
            elif path.exists() or path.is_symlink():
                files.append(asset)
    for name in files:
        if linked_path(root, Path(name)) or not (root / name).is_file():
            raise ValueError(f"runtime asset is linked or not a regular file: {name}")
    return sorted(set(files))


def atomic_write(destination: Path, source: Path | dict) -> None:
    destination.parent.mkdir(parents=True, exist_ok=True)
    descriptor, name = tempfile.mkstemp(prefix=".asset-", dir=destination.parent)
    os.close(descriptor)
    temporary = Path(name)
    try:
        if isinstance(source, Path):
            shutil.copyfile(source, temporary)
            temporary.chmod(0o755 if source.suffix == ".sh" or os.access(source, os.X_OK) else 0o644)
        else:
            temporary.write_text(json.dumps(source, indent=2, sort_keys=True) + "\n", encoding="utf-8")
        os.replace(temporary, destination)
    finally:
        temporary.unlink(missing_ok=True)


def install(source: Path, destination: Path, contract: Path | None = None, *, history=None, stage=None, retired=()):
    source = source.resolve()
    destination = destination.absolute()
    ledger_relative = Path("runtime/install-assets.json")
    if linked_path(destination, ledger_relative):
        raise ValueError("runtime asset ledger is linked; refusing to write through it")
    ledger = destination / ledger_relative
    prior = json.loads(ledger.read_text(encoding="utf-8")) if ledger.exists() else {}
    if not isinstance(prior, dict) or any(not isinstance(k, str) or not isinstance(v, str)
                                         for k, v in prior.items()):
        raise ValueError("invalid runtime asset ledger")
    output = stage or destination
    files = asset_files(source, contract, ("dashboard/dist",) if stage else ())
    if stage:
        def dashboard_asset(name):
            return name.startswith("dashboard/dist/") and ".." not in Path(name).parts and str(Path(name)) == name

        first = destination / "release-manifest.json"
        if "dashboard/dist/index.html" not in prior and not first.is_symlink() and first.is_file():
            for name, digest in json.loads(first.read_bytes())["files"].items():
                if dashboard_asset(name) and isinstance(digest, str):
                    prior.setdefault(name, digest)
        retired = {p for p in prior.keys() - set(files) if dashboard_asset(p)}
    if history is None:
        history = asset_history(source, "HEAD", files) if (source / ".git").exists() else {}
    installed = {}
    for relative in [*files, *retired]:
        target = destination / relative
        if linked_path(destination, Path(relative)) or (target.exists() and not target.is_file()):
            print(f"Preserved operator asset: {relative}")
            continue
        current = sha256(target) if target.exists() else None
        digest = None if relative in retired else sha256(source / relative)
        if current and current != digest and current != prior.get(relative) and current not in history.get(relative, ()):
            print(f"Preserved operator asset: {relative}")
            continue
        if digest is None:
            if not stage:
                target.unlink(missing_ok=True)
        elif current != digest:
            atomic_write(output / relative, source / relative)
            if sha256(output / relative) != digest:
                raise ValueError(f"installed runtime asset checksum mismatch: {relative}")
        installed[relative] = digest
    atomic_write(output / ledger_relative, {k: v for k, v in {**prior, **installed}.items() if v is not None})
    return installed


def install_revision(root, destination, revision, guides_only):
    contract = Path(__file__).with_name("runtime-assets.txt")
    prefixes = ("prompts/",) if guides_only else ("prompts/", "scripts/")
    paths = [path for path in runtime_assets(root, contract) if path.startswith(prefixes)]
    git = ["git", "--no-replace-objects", "-C", str(root)]
    names = subprocess.check_output([*git, "ls-tree", "-rz", "--name-only", revision, "--", *paths])
    files = [path.decode() for path in names.split(b"\0") if path]
    retired = {name for name in paths if name.startswith("prompts/") and name not in files and not guides_only}
    if not files or not set(files).issubset(paths):
        raise ValueError("unexpected release asset layout")
    data = subprocess.check_output([*git, "archive", revision, "--", *files])
    with tempfile.TemporaryDirectory() as tmp, tarfile.open(fileobj=io.BytesIO(data)) as archive:
        regular = [m for m in archive if m.isfile()]
        if {m.name for m in regular} != set(files):
            raise ValueError("missing or linked release asset")
        archive.extractall(tmp, members=regular)
        with redirect_stdout(sys.stderr):
            install(Path(tmp), destination, contract, history=asset_history(root, revision, paths), retired=retired)
        expected = {name: sha256(Path(tmp) / name) for name in files}
    return hashlib.sha256(json.dumps(expected, sort_keys=True).encode()).hexdigest()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("source", type=Path)
    parser.add_argument("destination", type=Path)
    parser.add_argument("--contract", type=Path)
    parser.add_argument("--revision")
    parser.add_argument("--guides-only", action="store_true")
    args = parser.parse_args()
    try:
        if args.revision:
            print(install_revision(args.source, args.destination, args.revision, args.guides_only))
        else:
            installed = install(args.source, args.destination, args.contract)
            print(f"Installed runtime asset contract: {len(installed)} files")
    except (OSError, ValueError, subprocess.CalledProcessError) as error:
        sys.exit(f"Runtime asset installation failed: {error}")
