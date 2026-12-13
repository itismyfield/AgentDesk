from __future__ import annotations

import argparse
from collections import Counter
from io import BytesIO
from pathlib import Path
import subprocess
import sys


RELOCATIONS = "scripts/ci/rust_test_relocations.txt"
WAITS = "scripts/ci/test_wait_allowlist.txt"
REMOVALS = "scripts/ci/test-removal-justifications.txt"
SOURCE_GUARDS = "scripts/ci/source_text_guard_allowlist.txt"
LISTS = (RELOCATIONS, WAITS, REMOVALS, SOURCE_GUARDS)


def fragment_dir(base: str | Path) -> Path:
    return Path(base).with_suffix(".d")


def linked(root: Path, path: Path) -> bool:
    parts = path.parts
    return any(root.joinpath(*parts[:end]).is_symlink() for end in range(1, len(parts) + 1))


def working_parts(root: Path, base: str | Path) -> tuple[list[tuple[str, str]], list[str]]:
    base = Path(base)
    folder = fragment_dir(base)
    sources, problems = [], []

    def read(path: Path) -> None:
        if linked(root, path) or not (root / path).is_file():
            problems.append(f"{path.as_posix()} must be a regular file")
        else:
            sources.append((path.as_posix(), (root / path).read_text(encoding="utf-8")))

    if (root / base).exists() or linked(root, base):
        read(base)
    if linked(root, folder) or ((root / folder).exists() and not (root / folder).is_dir()):
        problems.append(f"{folder.as_posix()} must be a regular directory")
    elif (root / folder).is_dir():
        for file in sorted((root / folder).iterdir()):
            path = folder / file.name
            if path.suffix != ".txt":
                problems.append(f"{path.as_posix()} must be a .txt fragment")
            else:
                read(path)
    return sources, problems


def merged_text(root: Path, base: str | Path) -> str:
    parts, problems = working_parts(root, base)
    if not parts or parts[0][0] != Path(base).as_posix():
        problems.append(f"{base}: missing base list")
    if problems:
        raise ValueError("\n".join(problems))
    return join_text(parts)


def join_text(parts: list[tuple[str, str]]) -> str:
    return "".join(text if not text or text.endswith("\n") else text + "\n" for _, text in parts)


def git(root: Path, *args: str, data: bytes | None = None) -> bytes:
    return subprocess.run(["git", "-C", str(root), *args], input=data, check=True, capture_output=True).stdout


def revision_parts(root: Path, rev: str, base: str) -> list[tuple[str, str]] | None:
    folder = fragment_dir(base).as_posix()
    tree = git(root, "ls-tree", "-r", "-z", rev, "--", base, folder).decode().split("\0")
    if not any(tree):
        return None
    blobs = {}
    for row in filter(None, tree):
        metadata, path = row.split("\t", 1)
        mode, kind, oid = metadata.split()
        if mode in ("100644", "100755") and kind == "blob" and (
                path == base or (Path(path).parent.as_posix() == folder and Path(path).suffix == ".txt")):
            blobs[path] = oid
    names = sorted(blobs, key=lambda name: (name != base, name))
    batch = BytesIO(git(root, "cat-file", "--batch",
                       data="".join(blobs[name] + "\n" for name in names).encode("ascii")))
    parts = []
    for name in names:
        oid, kind, size = batch.readline().split()
        if oid.decode("ascii") != blobs[name] or kind != b"blob":
            raise ValueError(f"{rev}:{name}: invalid git list blob")
        size = int(size)
        data = batch.read(size)
        if len(data) != size or batch.read(1) != b"\n":
            raise ValueError(f"{rev}:{name}: truncated git list blob")
        parts.append((name, data.decode("utf-8")))
    if batch.read(1):
        raise ValueError(f"{rev}:{base}: unexpected trailing list data")
    return parts


def rows(text: str) -> Counter[str]:
    return Counter(row for line in text.splitlines()
                   if (row := line.strip()) and not row.startswith("#"))


def validate(root: Path, base_ref: str) -> dict[str, int]:
    from .nextest_removal import parse_justifications
    from .rust_test_relocations import read_relocations
    from .source_guard_rows import parse_source_guard_rows
    from .statecharts_tlc import EXPECTED_REPO_PATH, read_expected
    from .wait_allow_entries import read_tree

    base = git(root, "rev-parse", "--verify", "--end-of-options", base_ref + "^{commit}").decode().strip()
    counts = {}
    for path in LISTS:
        before = git(root, "show", f"{base}:{path}").decode("utf-8")
        parts, problems = working_parts(root, path)
        if problems or not parts or parts[0][0] != path:
            raise ValueError("\n".join(problems) or f"{path}: missing base list")
        after = parts[0][1]
        if added := rows(after) - rows(before):
            raise ValueError(f"{path}: {sum(added.values())} added row(s) in base list; use {fragment_dir(path)}/")
        text = join_text(parts)
        counts[path] = sum(rows(text).values())
        if path == REMOVALS:
            parse_justifications(text, path)
        elif path == SOURCE_GUARDS:
            _, problems = parse_source_guard_rows(text, path)
            if problems:
                raise ValueError("\n".join(problems))
        elif path == RELOCATIONS:
            read_relocations(root)
        else:
            _, problems = read_tree(root)
            if problems:
                raise ValueError("\n".join(problems))
    if (root / EXPECTED_REPO_PATH.parent).is_dir():
        read_expected(root / EXPECTED_REPO_PATH)
    return counts


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--base-ref", required=True)
    parser.add_argument("--repo", type=Path, default=Path("."))
    args = parser.parse_args()
    try:
        counts = validate(args.repo, args.base_ref)
    except (OSError, ValueError, subprocess.CalledProcessError) as error:
        print(f"FAIL list fragments: {error}", file=sys.stderr)
        return 1
    print("LIST_FRAGMENTS_OK", *(f"{Path(path).stem}={count}" for path, count in counts.items()))
    return 0


if __name__ == "__main__":
    sys.exit(main())
