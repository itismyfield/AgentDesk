#!/usr/bin/env python3
"""Change-surface ownership lint for `health/reachability/**` (#5071 T4-B1).

`docs/agent-maintenance/change-surfaces.md` must carry the `relay_reachability`
surface (4987 §9.4) with the canonical globs that cover every file in the tree.
A tree with no owner entry is how the next slice adds a file nobody reviews as
part of this surface. A source path the entry names must exist on disk unless
`not yet on disk` follows it in the same bullet, before another concrete path.
"""

from __future__ import annotations

import argparse
import fnmatch
import re
import sys
from dataclasses import dataclass
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[1]

# The tree this gate owns. The module root is a sibling FILE of the directory
# (`health.rs` + `health/`, this repo's non-`mod.rs` layout), so it is listed
# explicitly: scanning the directory alone would leave the root unguarded.
TREE_ROOT_FILE = "src/services/discord/health/reachability.rs"
TREE_DIR = "src/services/discord/health/reachability"

CHANGE_SURFACES_DOC = "docs/agent-maintenance/change-surfaces.md"
SURFACE_HEADING = "### `relay_reachability`"

# Globs the surface entry must declare so every file in the tree has an owner.
REQUIRED_SURFACE_GLOBS = (TREE_ROOT_FILE, f"{TREE_DIR}/**")

# A concrete `src/**.rs` path in the surface entry that is not yet on disk must
# say so in the same bullet, naming the slice that lands it.
FUTURE_SLICE_MARKER = re.compile(r"not yet on disk")

SURFACE_PATH = re.compile(r"`(src/[^`]+\.rs)`")
SURFACE_GLOB = re.compile(r"`(src/[^`]+)`")


@dataclass(frozen=True)
class Violation:
    path: str
    line: int
    kind: str
    detail: str

    def render(self) -> str:
        return f"{self.path}:{self.line}: {self.kind}: {self.detail}"


def tree_files(repo_root: Path) -> list[Path]:
    """Every `.rs` file the gate owns, root file first, then sorted children."""

    files: list[Path] = []
    root_file = repo_root / TREE_ROOT_FILE
    if root_file.is_file():
        files.append(root_file)
    tree_dir = repo_root / TREE_DIR
    if tree_dir.is_dir():
        files.extend(sorted(p for p in tree_dir.rglob("*.rs") if p.is_file()))
    return files


def surface_section(doc_text: str) -> list[str] | None:
    """The `relay_reachability` bullet block, or None when it is absent."""

    lines = doc_text.splitlines()
    try:
        start = lines.index(SURFACE_HEADING)
    except ValueError:
        return None
    body: list[str] = []
    for line in lines[start + 1 :]:
        if line.startswith(("### ", "## ")):
            break
        body.append(line)
    return body


def split_bullets(section: list[str]) -> list[tuple[int, str]]:
    """Group a bullet block into `(offset_of_first_line, joined_text)` pairs.

    The doc wraps its prose, so a check that needs a path and its qualifier
    together has to read the bullet rather than the line.
    """

    bullets: list[tuple[int, list[str]]] = []
    for offset, line in enumerate(section):
        if line.startswith("- "):
            bullets.append((offset, [line]))
        elif bullets:
            bullets[-1][1].append(line)
    return [(offset, "\n".join(lines)) for offset, lines in bullets]


def run(repo_root: Path) -> list[Violation]:
    doc = repo_root / CHANGE_SURFACES_DOC
    if not doc.is_file():
        return [
            Violation(CHANGE_SURFACES_DOC, 0, "missing-doc", "change-surfaces.md is absent")
        ]

    text = doc.read_text(encoding="utf-8")
    section = surface_section(text)
    if section is None:
        return [
            Violation(
                CHANGE_SURFACES_DOC,
                0,
                "missing-surface",
                f"{SURFACE_HEADING} is absent; 4987 §9.4 requires the "
                "`relay_reachability` surface to own the reachability tree",
            )
        ]

    heading_line = text.splitlines().index(SURFACE_HEADING) + 1
    body = "\n".join(section)
    violations: list[Violation] = []

    declared_globs = set(SURFACE_GLOB.findall(body))
    for required in REQUIRED_SURFACE_GLOBS:
        if required not in declared_globs:
            violations.append(
                Violation(
                    CHANGE_SURFACES_DOC,
                    heading_line,
                    "unowned-tree",
                    f"the surface must declare `{required}` in canonical_modules",
                )
            )

    # Ghost paths: each future-slice marker qualifies only the concrete path
    # immediately before it. A marker elsewhere in the bullet must not exempt
    # unrelated missing paths that happen to share that bullet.
    for offset, bullet in split_bullets(section):
        path_matches = list(SURFACE_PATH.finditer(bullet))
        for index, path_match in enumerate(path_matches):
            path = path_match.group(1)
            qualifier_end = (
                path_matches[index + 1].start()
                if index + 1 < len(path_matches)
                else len(bullet)
            )
            qualifier = bullet[path_match.end() : qualifier_end]
            if (repo_root / path).is_file() or FUTURE_SLICE_MARKER.search(qualifier):
                continue
            violations.append(
                Violation(
                    CHANGE_SURFACES_DOC,
                    heading_line + 1 + offset,
                    "ghost-path",
                    f"{path} is named by the surface but is missing from disk; "
                    "remove it or mark it 'not yet on disk' with its slice",
                )
            )

    # Every file in the tree must be covered by a declared glob.
    files = tree_files(repo_root)
    if not files:
        violations.append(
            Violation(TREE_ROOT_FILE, 0, "missing-tree", "the reachability tree is absent")
        )
    for path in files:
        rel = path.relative_to(repo_root).as_posix()
        if any(
            rel == glob or fnmatch.fnmatch(rel, glob) or fnmatch.fnmatch(rel, glob + "/*")
            for glob in declared_globs
        ):
            continue
        violations.append(
            Violation(
                CHANGE_SURFACES_DOC,
                heading_line,
                "uncovered-file",
                f"{rel} is in the reachability tree but no declared "
                "canonical_modules glob covers it",
            )
        )

    return violations


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument(
        "--repo-root",
        default=str(REPO_ROOT),
        help="repository root to scan (default: this script's repository)",
    )
    args = parser.parse_args(argv)
    repo_root = Path(args.repo_root).resolve()

    violations = run(repo_root)
    if violations:
        print(
            "reachability change-surface gate FAILED "
            f"({len(violations)} violation(s)); 4987 §9.4:",
            file=sys.stderr,
        )
        for violation in violations:
            print(f"  {violation.render()}", file=sys.stderr)
        return 1

    print(
        f"reachability change-surface OK: the relay_reachability surface owns "
        f"{len(tree_files(repo_root))} file(s)"
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
