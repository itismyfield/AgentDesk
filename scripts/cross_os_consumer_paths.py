#!/usr/bin/env python3
"""Derive the `cross_os_rust` selectors for the cfg-shimmed relay tree (#5832).

`cross_os_rust` in `.github/workflows/ci-pr.yml` deliberately does not select
`src/services/discord/**` wholesale, so that subtree needs an explicit list.
Enumerating it by hand is what left the #5828 file class unselected.

A *consumer* is a file the Windows target compiles that carries a platform
`cfg` (`unix` / `windows`) of its own, or names a module declared behind a
`#[cfg(unix)]` gate. Only such a file can reproduce #5828: drop or mis-cfg the
shim and the native Windows lane breaks on main. `--format globs` collapses a
directory into `dir/**` only when at least half of the Rust files below it are
Windows-compiled, so unix-only trees never join the required lane with nothing
to verify. Deterministic (sorted); stdlib only.
"""

from __future__ import annotations

import argparse
import json
import os
import re
from pathlib import Path, PurePosixPath

from ci.rust_test_sources import workspace_lib_roots

MOD = re.compile(r"^[ \t]*(?:pub(?:\([^)]*\))?[ \t]+)?mod[ \t]+([A-Za-z_]\w*)[ \t]*;")
INLINE_MOD = re.compile(r"^([ \t]*)(?:pub(?:\([^)]*\))?[ \t]+)?mod[ \t]+([A-Za-z_]\w*)[ \t]*\{")
PATH_ATTR = re.compile(r"#\[path[ \t]*=[ \t]*\"([^\"]+)\"\]")
PLATFORM_CFG = re.compile(r"cfg(?:_attr)?!?[ \t]*\([^)]*\b(?:unix|windows|target_os|target_family)\b")
NON_WINDOWS = re.compile(r"\bunix\b|not[ \t]*\([ \t]*windows")
NOT_UNIX = re.compile(r"not[ \t]*\([ \t]*unix")
PATH_HEAD = re.compile(r"\b([A-Za-z_]\w*)[ \t]*::")
DEFAULT_SCOPE = "src/services/discord"


def _gate_above(lines: list[str], index: int) -> tuple[bool, str | None]:
    """Read the attribute run above a `mod` line: (is unix-gated, #[path] value)."""
    attrs: list[str] = []
    for line in reversed(lines[:index]):
        stripped = line.strip()
        if stripped.startswith("#["):
            attrs.append(stripped)
        elif stripped and not stripped.startswith("//"):
            break
    blob = " ".join(attrs)
    # A positive `target_os` list that never names windows is equally unix-only.
    named = "target_os" in blob and "not" not in blob and "windows" not in blob
    gated = "cfg" in blob and not NOT_UNIX.search(blob) and (bool(NON_WINDOWS.search(blob)) or named)
    path_attr = PATH_ATTR.search(blob)
    return gated, path_attr.group(1) if path_attr else None


def _child(src: Path, name: str, attr: str | None, chain: tuple[str, ...], owned: bool) -> Path | None:
    """Resolve one `mod` declaration the way rustc's directory ownership does.

    A file reached through `#[path]` owns its own directory (rustc's `relative:
    None`), every other non-`mod.rs` file owns `dir/<stem>/`, and each enclosing
    inline `mod NAME {` block appends its `#[path]` or name -- including for a
    nested `#[path]`, which is what hid `voice_barge_in/tests/` (#5834 r3 P1-1).
    """
    root = src.parent if owned or src.stem in {"mod", "lib", "main"} else src.parent / src.stem
    base = root.joinpath(*chain)
    if attr:
        return Path(os.path.normpath((base if chain else src.parent) / attr))
    return next((c for c in (base / f"{name}.rs", base / name / "mod.rs") if c.exists()), None)


def scan(root: Path) -> tuple[dict[str, bool], set[str]]:
    """Return {rust file: compiled on Windows} plus the unix-gated module names."""
    root = root.resolve()
    queue = [lib for _, lib in workspace_lib_roots(root).values()]
    if (root / "src/main.rs").is_file():
        queue.append(root / "src/main.rs")
    windows: dict[Path, bool] = dict.fromkeys(queue, True)
    gated: set[str] = set()
    ungated: set[str] = set()
    seen: set[Path] = set()
    owned = set(queue)
    while queue:
        src = queue.pop()
        if src in seen:
            continue
        seen.add(src)
        lines = src.read_text(encoding="utf-8", errors="replace").splitlines()
        stack: list[tuple[str, str, bool]] = []
        for index, line in enumerate(lines):
            # rustfmt closes an inline block at the opener's own indentation.
            while stack and line.startswith(f"{stack[-1][0]}}}"):
                stack.pop()
            opened = INLINE_MOD.match(line)
            if opened is not None:
                gate, path_attr = _gate_above(lines, index)
                stack.append((opened.group(1), path_attr or opened.group(2), gate))
            declared = MOD.match(line)
            if declared is None:
                continue
            gate, path_attr = _gate_above(lines, index)
            gate = gate or any(inline_gate for _, _, inline_gate in stack)
            (gated if gate else ungated).add(declared.group(1))
            chain = tuple(directory for _, directory, _ in stack)
            child = _child(src, declared.group(1), path_attr, chain, src in owned)
            if child is None or not child.exists():
                continue
            if path_attr:
                owned.add(child)
            windows[child] = windows.get(child, False) or (windows[src] and not gate)
            queue.append(child)
    return {p.relative_to(root).as_posix(): v for p, v in windows.items()}, gated - ungated


def consumers(root: Path, compiled: dict[str, bool], gated: set[str], scope: str) -> list[str]:
    found = []
    for rel in sorted(compiled):
        if not compiled[rel] or not rel.startswith(f"{scope}/"):
            continue
        text = (root / rel).read_text(encoding="utf-8", errors="replace")
        if PLATFORM_CFG.search(text) or any(head.group(1) in gated for head in PATH_HEAD.finditer(text)):
            found.append(rel)
    return found


def globs(compiled: dict[str, bool], scope: str, paths: list[str]) -> list[str]:
    def majority(directory: str) -> bool:
        below = [v for rel, v in compiled.items() if rel.startswith(f"{directory}/")]
        return bool(below) and sum(below) * 2 >= len(below)

    selected = set()
    for rel in paths:
        best, current = None, str(PurePosixPath(rel).parent)
        while current.startswith(f"{scope}/"):
            best = current if majority(current) else best
            current = str(PurePosixPath(current).parent)
        selected.add(f"{best}/**" if best else rel)
    return sorted(selected)


def unreachable(root: Path, compiled: dict[str, bool], scope: str) -> list[str]:
    """Rust files under `scope` the module walk never reached -- the walk's own
    blind spots, pinned against a justified exception table by #5834 r3."""
    walked = {rel for rel in compiled if rel.startswith(f"{scope}/")}
    below = ((p, p.relative_to(root).as_posix()) for p in (root / scope).rglob("*.rs"))
    return sorted(rel for p, rel in below if p.is_file() and rel not in walked)


def walk_once(root: Path, scope: str = DEFAULT_SCOPE) -> dict[str, list[str]]:
    compiled, gated = scan(root)
    src_paths = consumers(root, compiled, gated, "src")
    relay_paths = [rel for rel in src_paths if rel.startswith(f"{scope}/")]
    return {
        "src_paths": src_paths,
        "relay_paths": relay_paths,
        "relay_globs": globs(compiled, scope, relay_paths),
        "src_unreachable": unreachable(root, compiled, "src"),
    }


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--root", type=Path, default=Path(__file__).resolve().parents[1])
    parser.add_argument("--scope", default=DEFAULT_SCOPE)
    parser.add_argument(
        "--format", choices=("paths", "globs", "unreachable", "combined"), default="paths"
    )
    args = parser.parse_args()
    scope = args.scope.rstrip("/")
    if args.format == "combined":
        print(json.dumps(walk_once(args.root, scope), indent=1))
        return 0
    compiled, gated = scan(args.root)
    if args.format == "unreachable":
        print("\n".join(unreachable(args.root, compiled, scope)))
        return 0
    found = consumers(args.root, compiled, gated, scope)
    print("\n".join(found if args.format == "paths" else globs(compiled, scope, found)))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
