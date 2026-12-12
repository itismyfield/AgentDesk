#!/usr/bin/env python3
"""Check deployable files and public skills for operator-specific values."""

from __future__ import annotations

import argparse
import re
import subprocess
import sys
from pathlib import Path

from generate_env_reference import blank_test_modules, is_test_file
from portable_privacy import PRIVATE_HOST
from rust_lex import LITERAL, StripState, lex_segments
from test_only_module_skip_pin import PINNED_TEST_ONLY_MODULE_FILES


SPECIFIC_USER_HOME = re.compile(r"/Users/(?!(?:REPLACE_ME|user|me|example)(?![A-Za-z0-9._-]))[A-Za-z0-9._-]+")
SIGNING_IDENTITY = re.compile(r"Developer ID Application:\s*[A-Za-z]")
SCANNED_TREES = ("src", "scripts", "dashboard")
SKIPPED_PARTS = {"node_modules", "dist", "target"}

# Report the rule, never the matched value. Operator-specific literals belong in a local list.
SKILL_RULES = (
    ("private-path", r"/(?:Users|home)/[\w.-]+|[A-Z]:[\\/]Users[\\/]\w"
     r"|\b(?:Obsidian|Remote)[_-]?Vault\b"),
    # RFC 1918 and the Tailscale range (100.64.0.0/10); loopback stays allowed.
    ("private-ip", r"(?<![\d.])(?:10(?:\.\d{1,3}){3}|172\.(?:1[6-9]|2\d|3[01])(?:\.\d{1,3}){2}"
     r"|192\.168(?:\.\d{1,3}){2}|100\.(?:6[4-9]|[7-9]\d|1[01]\d|12[0-7])(?:\.\d{1,3}){2})(?!\.?\d)"),
    ("nickname", r"(?<![가-힣])[가-힣](?:부장|회장)(?![가-힣])"),
    ("email", r"[\w.+-]+@[\w.-]+\.[A-Z]{2,}\b"),
    ("discord-id", r"(?<![0-9])[0-9]{17,20}(?![0-9])"),
    ("vault-item", r"\bop://|\bop\s+item\s+get\s+[\"']?[\w-]"
     r"|1Password[^\n]{0,40}(?:항목|item)\s*[:=]\s*[\"']?[\w-]"),
    ("literal-credential", r"\b(?:gh[pousr]_|github_pat_|sk-)[A-Za-z0-9_-]{16,}\b"
     r"|\b(?:tskey-[A-Za-z0-9_-]{10,}|(?:AIza|mfa\.)[A-Za-z0-9_-]{30,})\b"
     r"|\b[A-Za-z0-9_-]{20,}\.[A-Za-z0-9_-]{6}\.[A-Za-z0-9_-]{20,}\b"
     r"|\bBearer[ \t]+[A-Za-z0-9._~+/-]{16,}"
     r"|(?<![A-Za-z0-9])(?:token|api[_ -]?key|secret)[\"']?\s*[:=]\s*[\"']?[A-Za-z0-9._~+/-]{16,}"),
)
SKILL_PATTERNS = (("host", PRIVATE_HOST),) + tuple(
    (label, re.compile(pattern, re.IGNORECASE)) for label, pattern in SKILL_RULES
)

DEPLOYABLE_PATTERNS = (
    ("private-path", SPECIFIC_USER_HOME),
    ("signing-identity", SIGNING_IDENTITY),
    *((label, pattern) for label, pattern in SKILL_PATTERNS if label in {"host", "private-ip", "nickname"}),
)

DEFAULT_PATTERNS = (
    "policies/**/*",
    "routines/**/*.js",
    "agentdesk.example.yaml",
    "Makefile",
)


def iter_tree_paths(root: Path) -> list[Path]:
    if (root / ".git").exists():
        listed = subprocess.check_output(["git", "-C", str(root), "ls-files", "-z", "--", *SCANNED_TREES])
        return [root / name for name in listed.decode("utf-8").split("\0") if name]
    return [path for tree in SCANNED_TREES for path in (root / tree).rglob("*")]


def iter_default_paths(root: Path) -> list[Path]:
    paths: list[Path] = list(iter_tree_paths(root))
    for pattern in DEFAULT_PATTERNS:
        paths.extend(root.glob(pattern))
    return sorted({
        path for path in paths
        if path.is_file() and not path.is_symlink()
        and not any(part.startswith(".") or part in SKIPPED_PARTS for part in path.relative_to(root).parts)
    })


def rel_display(path: Path, root: Path) -> str:
    try:
        return path.relative_to(root).as_posix()
    except ValueError:
        return path.as_posix()


def scan_file(path: Path, patterns, *, deployable=False) -> list[tuple[int, str]]:
    text = path.read_text(encoding="utf-8")
    candidates = [(label, pattern) for label, pattern in patterns if pattern.search(text)]
    if not candidates:
        return []
    lines = text.split("\n")
    source = lines
    if deployable and path.suffix == ".rs":
        state = StripState()
        source = [
            " ".join(run for kind, run in lex_segments(line, state) if kind == LITERAL)
            for line in blank_test_modules(text, keep_comments=False).split("\n")
        ]
    hits = []
    for number, line in enumerate(lines, 1):
        for label, pattern in candidates:
            value = line
            if deployable and label in {"host", "nickname", "private-ip"}:
                if line.lstrip().startswith(("#", "//")):
                    continue
                value = source[number - 1]
            if pattern.search(value):
                hits.append((number, label))
    return hits


def scan_skills(root: Path, patterns) -> int:
    skills = root / "skills"
    if skills.is_symlink() or not skills.is_dir():
        print("ERROR: skills/ must be a directory in the checkout", file=sys.stderr)
        return 1
    count = hits = 0
    for path in sorted(skills.rglob("*")):
        # A symlink may point outside the public tree. Do not read its target.
        if path.is_symlink() or not (path.is_file() or path.is_dir()):
            print("ERROR: non-regular entry in skills/", file=sys.stderr)
            hits += 1
            continue
        rel = path.relative_to(skills).as_posix()
        if any(pattern.search(rel) for _, pattern in patterns):
            print("ERROR: private value in a skills/ path", file=sys.stderr)
            hits += 1
            shown = "skills/<redacted>"
        else:
            shown = f"skills/{rel}"
        if path.is_dir():
            continue
        count += 1
        try:
            for number, label in scan_file(path, patterns):
                hits += 1
                print(f"{shown}:{number}: {label}", file=sys.stderr)
        except (OSError, UnicodeError):
            hits += 1
            print(f"{shown}: cannot scan as UTF-8 text", file=sys.stderr)
    print(f"Skills privacy: {hits} hit(s) in {count} file(s)")
    return int(hits != 0 or count == 0)


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--root", type=Path, default=Path.cwd())
    parser.add_argument("--skills-only", action="store_true", help="Scan the entire skills/ tree only")
    parser.add_argument("--private-terms", type=Path, help="Optional local file of additional literals, one per line")
    parser.add_argument("paths", nargs="*", type=Path, help="Explicit files to scan instead of the default deployable set")
    args = parser.parse_args(argv)

    root = args.root.resolve()
    if args.paths and args.skills_only:
        parser.error("explicit paths cannot be combined with a skills check")
    terms = tuple(
        ("local-private-term", re.compile(re.escape(term), re.IGNORECASE))
        for line in args.private_terms.read_text(encoding="utf-8").splitlines()
        if (term := line.strip()) and not term.startswith("#")
    ) if args.private_terms else ()
    skills_status = scan_skills(root, SKILL_PATTERNS + terms) if not args.paths else 0
    if args.skills_only:
        return skills_status
    paths = [path.resolve() for path in args.paths] if args.paths else iter_default_paths(root)

    failures: list[str] = []
    scanned = 0
    for path in paths:
        if not path.is_file():
            continue
        name = rel_display(path, root)
        fixture = not args.paths and (
            is_test_file(path) or name in PINNED_TEST_ONLY_MODULE_FILES
            or {"tests", "__tests__", "e2e", "fixtures", "test_support"}.intersection(Path(name).parts)
            or ".test." in path.name or path.name.startswith("test_")
        )
        patterns = terms if fixture else DEPLOYABLE_PATTERNS + terms
        if not patterns:
            continue
        if any(pattern.search(name) for _, pattern in terms):
            failures.append("<redacted>: local-private-term")
            name = "<redacted>"
        try:
            for line_no, label in scan_file(path, patterns, deployable=not args.paths):
                failures.append(f"{name}:{line_no}: {label}")
            scanned += 1
        except UnicodeDecodeError:
            continue

    if failures:
        print("ERROR: operator-specific values found in portable deployable surfaces:", file=sys.stderr)
        for failure in failures:
            print(f"  {failure}", file=sys.stderr)
        return 1

    print(f"OK: scanned {scanned} portable deployable file(s)")
    return skills_status


if __name__ == "__main__":
    raise SystemExit(main())
