#!/usr/bin/env python3
"""Prepare one checkout-bound Ubuntu libtest binary; fail safely to Cargo."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys


BUILD = ["cargo", "test", "--locked", "--lib", "--no-run",
         "--message-format=json"]
NEXTEST_BUILD = ["cargo", "nextest", "archive", "--lib", "--workspace"]
FILES = ("lib-tests", "plain.list", "ignored.list")
ROOT = Path(__file__).resolve().parents[2]
ROOT_PACKAGE = "agentdesk"
# Member lib binaries sit under packages/<name>/ beside the root package's top-level files.
PACKAGE_NAME = re.compile(r"[A-Za-z_][A-Za-z0-9_-]*")


def _capture(argv, root, env=None):
    proc = subprocess.run(argv, cwd=root, env=env, capture_output=True,
                          text=True)
    if proc.returncode:
        raise ValueError(f"{argv[0]} exited {proc.returncode}: {proc.stderr[-500:]}")
    return proc.stdout


def _build_env():
    env = dict(os.environ)
    env.setdefault("CARGO_PROFILE_DEV_DEBUG", "0")
    env.setdefault("CARGO_PROFILE_TEST_DEBUG", "0")
    if any(env[key] != "0" for key in
           ("CARGO_PROFILE_DEV_DEBUG", "CARGO_PROFILE_TEST_DEBUG")):
        raise ValueError("shared libtest requires dev/test debug=0")
    return env


def _contract(root):
    env = _build_env()
    rust = dict(line.split(": ", 1) for line in
                _capture(["rustc", "-vV"], root).splitlines() if ": " in line)
    if sys.platform != "linux" or rust.get("host") != "x86_64-unknown-linux-gnu":
        raise ValueError("shared libtest requires the Ubuntu x86_64 host")
    if rust.get("release") != "1.94.1":
        raise ValueError("shared libtest requires Rust 1.94.1")
    if not env.get("GITHUB_RUN_ID") or not env.get("GITHUB_RUN_ATTEMPT"):
        raise ValueError("shared libtest requires current run ID and attempt")
    flags = {key: value for key, value in env.items()
             if key.startswith(("CARGO_PROFILE_", "CARGO_BUILD_", "CARGO_TARGET_"))
             or key in ("RUSTFLAGS", "CARGO_ENCODED_RUSTFLAGS", "RUSTC",
                        "RUSTC_WRAPPER", "RUSTC_WORKSPACE_WRAPPER")}
    return {"version": 1, "sha": _capture(["git", "rev-parse", "HEAD"], root).strip(),
            "root": str(root.resolve()), "host": rust["host"],
            "rust": rust["release"], "run_id": env["GITHUB_RUN_ID"],
            "run_attempt": env["GITHUB_RUN_ATTEMPT"], "build": BUILD,
            "profile": "default-lib-test", "features": "default", "flags": flags}


def _checksum(path):
    digest = hashlib.sha256()
    with path.open("rb") as stream:
        for block in iter(lambda: stream.read(1024 * 1024), b""):
            digest.update(block)
    return digest.hexdigest()


def _inventory(text):
    ids = set()
    summary = None
    benches = 0
    for line in text.splitlines():
        if not line:
            continue
        match = re.fullmatch(r"(\S+): (test|benchmark)", line)
        if match:
            if summary is not None or match[1] in ids:
                raise ValueError("duplicate or misplaced inventory ID")
            if match[2] == "test":
                ids.add(match[1])
            else:
                benches += 1
            continue
        match = re.fullmatch(r"(\d+) tests?, (\d+) benchmarks?", line)
        if not match or summary is not None:
            raise ValueError("invalid libtest inventory format")
        summary = (int(match[1]), int(match[2]))
    if summary != (len(ids), benches):
        raise ValueError("libtest inventory count mismatch")
    return ids


def prepare(directory, root=ROOT):
    root = root.resolve()
    metadata = _contract(root)
    print("lib-test artifact: build " + " ".join(BUILD), file=sys.stderr)
    output = _capture(BUILD, root, _build_env())
    executables = set()
    for line in output.splitlines():
        item = json.loads(line)
        if (item.get("reason") == "compiler-artifact"
                and item.get("profile", {}).get("test") is True
                and "lib" in item.get("target", {}).get("kind", [])
                and item.get("executable")):
            if item["profile"].get("debuginfo") != 0:
                raise ValueError("Cargo libtest profile has nonzero debuginfo")
            executables.add(item["executable"])
    if len(executables) != 1:
        raise ValueError("Cargo must produce exactly one libtest executable")
    _package(directory, Path(executables.pop()), metadata, root)
    print("lib-test artifact: prepared one lib build", file=sys.stderr)


def _files(metadata):
    packages = metadata.get("packages", [])
    if (not isinstance(packages, list) or packages != sorted(set(packages))
            or not all(isinstance(name, str) and PACKAGE_NAME.fullmatch(name)
                       and name != ROOT_PACKAGE for name in packages)):
        raise ValueError("invalid artifact package list")
    return [*FILES, *(f"packages/{package}/{name}" for package in packages for name in FILES)]


def _package(directory, executable, metadata, root, inventory=None, members=None):
    """Copy the root binary and each member binary with their inventories, then seal the checksums."""
    directory.mkdir(parents=True, exist_ok=True)
    binaries = [(directory, executable, inventory)]
    binaries += [(directory / "packages" / name, path, expected)
                 for name, (path, expected) in sorted((members or {}).items())]
    for target, source, expected in binaries:
        target.mkdir(parents=True, exist_ok=True)
        shutil.copy2(source, target / "lib-tests")
        plain = _capture([str((target / "lib-tests").resolve()), "--list"], root)
        ignored = _capture([str((target / "lib-tests").resolve()),
                            "--list", "--ignored"], root)
        plain_ids = _inventory(plain)
        if not plain_ids or not (ignored_ids := _inventory(ignored)) <= plain_ids:
            raise ValueError("empty or inconsistent compiled inventory")
        if expected is not None and (plain_ids, ignored_ids) != expected:
            raise ValueError("binary inventory differs from the nextest plan")
        (target / "plain.list").write_text(plain)
        (target / "ignored.list").write_text(ignored)
    metadata["packages"] = sorted(members or {})
    metadata["checksums"] = {name: _checksum(directory / name) for name in _files(metadata)}
    (directory / "metadata.json").write_text(json.dumps(metadata, sort_keys=True) + "\n")


def prepare_nextest(directory, source, root=ROOT):
    """Import this run's existing archive without invoking a Cargo build."""
    sys.path.insert(0, str(Path(__file__).resolve().parent))
    import nextest_ci

    root, source = root.resolve(), source.resolve()
    metadata = _contract(root)
    plan = nextest_ci.load_plan(source / "plan/plan.json")
    identity = plan["identity"]
    expected = {
        "sha": metadata["sha"], "run_id": metadata["run_id"],
        "rust": metadata["rust"], "scope": "linux-lib",
        "build": {"target": metadata["host"], "features": ["default"],
                  "cargo_profile": "test", "nextest_profile": "ci",
                  "options": ["CARGO_PROFILE_DEV_DEBUG=0", "CARGO_PROFILE_TEST_DEBUG=0"]},
    }
    if {key: identity.get(key) for key in expected} != expected:
        raise ValueError("nextest checkout/build/run contract mismatch")
    extract = source / "extract"
    listing = None
    # Root and upper test packages are archived by separate Cargo calls.
    for entry in nextest_ci.nextest_archives.plan_archives(identity):
        archive = source / entry["file"]
        if _checksum(archive) != entry["sha256"]:
            raise ValueError("nextest archive checksum mismatch")
        target = extract / entry["file"].removesuffix(".tar.zst")
        target.mkdir(parents=True, exist_ok=True)
        listing = nextest_ci.nextest_archives.merge_list(nextest_ci, listing, json.loads(_capture([
            "cargo", "nextest", "list", "--archive-file", str(archive),
            "--workspace-remap", str(root), "--extract-to", str(target),
            "--extract-overwrite", "--ignore-default-filter", "--message-format", "json",
        ], root)))
    runnable = {tuple(test) for worker in plan["workers"] for test in worker["tests"]}
    ignored = {tuple(test) for test in plan["ignored"]}
    if nextest_ci.universe_from_list(listing) != (runnable, ignored):
        raise ValueError("nextest archive inventory differs from the workspace plan")
    binaries = {}
    for suite in listing["rust-suites"].values():
        if suite["kind"] != "lib":
            raise ValueError("nextest archive must contain only lib binaries")
        binary = Path(suite["binary-path"]).resolve()
        if not binary.is_relative_to(extract) or not binary.is_file():
            raise ValueError("nextest binary must be inside the extracted archive")
        binaries[suite["binary-id"]] = binary
    if ROOT_PACKAGE not in binaries:
        raise ValueError("nextest archive lacks the agentdesk lib binary")

    inventories = {binary_id: (set(), set()) for binary_id in binaries}
    for binary_id, name in runnable:
        inventories[binary_id][0].add(name)
    for binary_id, name in ignored:
        plain_ids, ignored_ids = inventories[binary_id]
        plain_ids.add(name)
        ignored_ids.add(name)
    metadata["build"] = NEXTEST_BUILD
    _package(directory, binaries.pop(ROOT_PACKAGE), metadata, root, inventories[ROOT_PACKAGE],
             {name: (path, inventories[name]) for name, path in binaries.items() if inventories[name][0]})
    print("lib-test artifact: reused validated nextest archive (no build)", file=sys.stderr)


def validate(directory, root=ROOT, package=None):
    """Validate provenance and every packaged binary's inventory, then return the requested binary."""
    binary, _ = _validate(directory, root, package)
    return binary


def _validated_list(directory, root, ignored):
    _, text = _validate(directory, root, list_name="ignored.list" if ignored else "plain.list")
    return text


def _validate(directory, root, package=None, *, list_name=None):
    root = root.resolve()
    metadata = json.loads((directory / "metadata.json").read_text())
    expected = _contract(root)
    if metadata.get("build") == NEXTEST_BUILD:
        expected["build"] = NEXTEST_BUILD
    # Failed-job reruns reuse successful producers from earlier attempts.
    expected.pop("run_attempt")
    if {key: metadata.get(key) for key in expected} != expected:
        raise ValueError("artifact checkout/build/run contract mismatch")
    if metadata.get("checksums") != {name: _checksum(directory / name) for name in _files(metadata)}:
        raise ValueError("artifact checksum mismatch")
    folders = {ROOT_PACKAGE: directory, **{name: directory / "packages" / name for name in metadata.get("packages", [])}}
    selected = None
    for folder in folders.values():
        binary = (folder / "lib-tests").resolve()
        if not os.access(binary, os.X_OK):
            raise ValueError("artifact binary is not executable")
        inventories = []
        for name, args in (("plain.list", ["--list"]),
                           ("ignored.list", ["--list", "--ignored"])):
            stored = (folder / name).read_text()
            ids = _inventory(stored)
            actual = _capture([str(binary), *args], root)
            if actual != stored:
                raise ValueError("live binary inventory differs from artifact")
            if folder == directory and name == list_name:
                selected = stored
            inventories.append(ids)
        if not inventories[0] or not inventories[1] <= inventories[0]:
            raise ValueError("empty or inconsistent compiled inventory")
    if (package or ROOT_PACKAGE) not in folders:
        raise ValueError(f"artifact lacks the {package} lib binary")
    return (folders[package or ROOT_PACKAGE] / "lib-tests").resolve(), selected


def validated_inventory(root, ignored=False):
    directory = os.environ.get("ADK_LIB_TEST_ARTIFACT")
    if not directory:
        return None
    try:
        return _validated_list(Path(directory), Path(root), ignored)
    except (OSError, ValueError, TypeError, KeyError) as error:
        print(f"lib-test artifact: inventory fallback: {error}", file=sys.stderr)
        return None


def _libtest_args(command, root):
    if command[:2] != ["cargo", "test"]:
        raise ValueError("only cargo test commands may use shared libtest")
    before, marker, after = [], False, []
    for word in command[2:]:
        if word == "--" and not marker:
            marker = True
        elif marker:
            after.append(word)
        else:
            before.append(word)
    filters = []
    has_lib = False
    package = None
    index = 0
    while index < len(before):
        word = before[index]
        if word == "--lib":
            has_lib = True
        elif word in ("-p", "--package") and package is None:
            index += 1
            if index == len(before) or not PACKAGE_NAME.fullmatch(before[index]):
                raise ValueError("package option needs one package name")
            package = before[index]
        elif word == "--locked":
            pass
        elif word == "--manifest-path":
            index += 1
            if index == len(before) or Path(before[index]).resolve() != root / "Cargo.toml":
                raise ValueError("foreign manifest cannot use shared libtest")
        elif word.startswith("-"):
            raise ValueError("unsupported Cargo option")
        else:
            filters.append(word)
        index += 1
    if not has_lib or len(filters) > 1:
        raise ValueError("shared libtest supports only default lib test commands")
    return package, filters + after


def _package_dir(root, package):
    """Cargo runs a package's lib tests from its manifest directory."""
    if package in (None, ROOT_PACKAGE):
        return root
    sys.path.insert(0, str(Path(__file__).resolve().parent))
    from rust_test_sources import workspace_lib_roots
    try:
        return workspace_lib_roots(root)[package][0].parent
    except KeyError:
        raise ValueError(f"{package} is not a workspace lib package") from None


def run(command, root=ROOT, require_artifact=False):
    root = root.resolve()
    if command[:2] != ["cargo", "test"]:
        print("lib-test artifact: expected cargo test command", file=sys.stderr)
        return 1
    directory = os.environ.get("ADK_LIB_TEST_ARTIFACT")
    try:
        package, args = _libtest_args(command, root)
        if not directory:
            raise ValueError("artifact input absent")
        binary = validate(Path(directory), root, package)
        cwd = _package_dir(root, package)
    except (OSError, ValueError, TypeError, KeyError) as error:
        if require_artifact:
            print(f"lib-test artifact: required artifact invalid: {error}", file=sys.stderr)
            return 1
        print(f"lib-test artifact: Cargo fallback: {error}", file=sys.stderr)
        return subprocess.call(command, cwd=root)
    print("lib-test artifact: using validated binary", file=sys.stderr)
    # An executed test failure is final; only validation failure permits Cargo.
    try:
        return subprocess.call([str(binary), *args], cwd=cwd)
    except OSError as error:
        print(f"lib-test artifact: execution failed: {error}", file=sys.stderr)
        return 1


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    subparsers = parser.add_subparsers(dest="operation", required=True)
    for operation in ("prepare", "prepare-nextest", "validate", "list"):
        sub = subparsers.add_parser(operation)
        sub.add_argument("--directory", required=True, type=Path)
        if operation == "prepare-nextest":
            sub.add_argument("--source", required=True, type=Path)
        if operation == "list":
            sub.add_argument("--ignored", action="store_true")
    run_parser = subparsers.add_parser("run")
    run_parser.add_argument("--require-artifact", action="store_true")
    run_parser.add_argument("command", nargs=argparse.REMAINDER)
    args = parser.parse_args(argv)
    try:
        if args.operation == "run":
            command = args.command[1:] if args.command[:1] == ["--"] else args.command
            return run(command, require_artifact=args.require_artifact)
        if args.operation == "prepare":
            prepare(args.directory)
        elif args.operation == "prepare-nextest":
            prepare_nextest(args.directory, args.source)
        elif args.operation == "validate":
            print(validate(args.directory))
        else:
            print(_validated_list(args.directory, ROOT, args.ignored), end="")
        return 0
    except (OSError, ValueError, TypeError, KeyError) as error:
        print(f"lib-test artifact: {error}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    sys.exit(main())
