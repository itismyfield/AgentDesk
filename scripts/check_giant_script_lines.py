from __future__ import annotations

import os
import subprocess
import sys
from pathlib import Path

if __package__:
    from .ratchet_admission import parse_cap_table
else:
    from ratchet_admission import parse_cap_table

REGISTRY = "scripts/giant_file_registry.toml"
THRESHOLD = 1000


def problems(root: Path) -> list[str]:
    root = root.resolve()
    registry = root / REGISTRY
    caps = parse_cap_table(registry.read_text(encoding="utf-8"), "script_line_caps")
    paths = subprocess.check_output(
        ["git", "ls-files", "--cached", "-z", "--", "scripts/*.sh", "scripts/*.py"],
        cwd=root,
    )
    tracked = {os.fsdecode(path) for path in paths.split(b"\0") if path}
    failures = [f"{rel}: registered cap does not name a tracked Shell or Python script"
                for rel in sorted(caps.keys() - tracked)]
    for rel in sorted(tracked):
        path = root / rel
        if path.is_symlink() or not path.is_file() or not path.resolve().is_relative_to(root / "scripts"):
            failures.append(f"{rel}: tracked script is not a regular checkout file")
            continue
        lines = len(path.read_bytes().splitlines())
        if lines <= caps.get(rel, THRESHOLD - 1):
            continue
        entry = subprocess.run(["git", "--literal-pathspecs", "ls-tree", "HEAD^1", "--", rel], cwd=root, capture_output=True)
        if entry.returncode == 0 and entry.stdout.startswith(b"100"):
            parent = subprocess.run(["git", "show", "--no-textconv", f"HEAD^1:{rel}"], cwd=root, capture_output=True)
            if parent.returncode == 0 and lines <= len(parent.stdout.splitlines()):
                continue
        if rel not in caps:
            failures.append(f"{rel}: {lines} lines; giant script missing from {REGISTRY}")
        else:
            failures.append(f"{rel}: {lines} lines exceed registered cap {caps[rel]}")
    return failures


def main(root: Path) -> int:
    try:
        failures = problems(root)
    except (OSError, ValueError, subprocess.CalledProcessError) as error:
        failures = [str(error)]
    for failure in failures:
        print(f"FAIL: {failure}", file=sys.stderr)
    return int(bool(failures))


if __name__ == "__main__":
    raise SystemExit(main(Path(__file__).resolve().parents[1]))
