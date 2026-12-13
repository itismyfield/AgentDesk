#!/usr/bin/env python3
"""Check portable paths in deployable files and private values in public skills."""

from __future__ import annotations

import argparse
import re
import sys
from pathlib import Path


SPECIFIC_USER_HOME = re.compile(r"/Users/(?!(?:REPLACE_ME|user|me|example)(?:/|$))[A-Za-z0-9._-]+")

# Report the rule, never the matched value. Operator-specific literals belong in a local list.
SKILL_RULES = (
    ("private-path", r"/(?:Users|home)/[\w.-]+|[A-Z]:[\\/]Users[\\/]\w"
     r"|\b(?:Obsidian|Remote)[_-]?Vault\b"),
    # RFC 1918 and the Tailscale range (100.64.0.0/10); loopback stays allowed.
    ("private-ip", r"(?<![\d.])(?:10(?:\.\d{1,3}){3}|172\.(?:1[6-9]|2\d|3[01])(?:\.\d{1,3}){2}"
     r"|192\.168(?:\.\d{1,3}){2}|100\.(?:6[4-9]|[7-9]\d|1[01]\d|12[0-7])(?:\.\d{1,3}){2})(?!\.?\d)"),
    ("nickname", r"(?<![가-힣])[가-힣](?:부장|회장)(?![가-힣])"),
    ("host", r"(?<![\w-])(?:mac-?(?:book|mini)|win-(?:desktop|wsl))(?:-[\w-]+)?(?![\w-])"
     r"|\b[\w.-]+\.(?:ts\.net|local)\b"),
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
SKILL_PATTERNS = tuple((label, re.compile(pattern, re.IGNORECASE)) for label, pattern in SKILL_RULES)

DEFAULT_PATTERNS = (
    "scripts/_defaults.sh",
    "scripts/_deploy_policy_generation.sh",
    "scripts/auto-queue-monitor.sh",
    "scripts/auto_queue_monitor_state.py",
    "scripts/build-release.sh",
    "scripts/deploy.sh",
    "scripts/deploy-dashboard.sh",
    "scripts/deploy-release.sh",
    "scripts/lib/deploy_*.sh",
    "scripts/ensure-agentdesk-cli.sh",
    "scripts/install.sh",
    "scripts/queue-stability-batch.sh",
    "scripts/setup-hooks.sh",
    "scripts/resolve-python-runner.sh",
    "scripts/pg_tunnel.sh",
    "scripts/launchd-migrated/*.sh",
    "scripts/launchd-migrated/*.py",
    "scripts/check-portable-paths.py",
    "scripts/operator-init-portable.py",
    "scripts/portable-operator-migration-dry-run.py",
    "policies/**/*",
    "routines/**/*.js",
    "agentdesk.example.yaml",
)


def iter_default_paths(root: Path) -> list[Path]:
    paths: list[Path] = []
    for pattern in DEFAULT_PATTERNS:
        paths.extend(
            path
            for path in root.glob(pattern)
            if path.is_file()
            and not any(part.startswith(".") for part in path.relative_to(root).parts)
        )
    return sorted(set(paths))


def rel_display(path: Path, root: Path) -> str:
    try:
        return path.relative_to(root).as_posix()
    except ValueError:
        return path.as_posix()


def scan_file(path: Path) -> list[tuple[int, str]]:
    hits: list[tuple[int, str]] = []
    text = path.read_text(encoding="utf-8")
    for line_no, line in enumerate(text.splitlines(), start=1):
        if SPECIFIC_USER_HOME.search(line):
            hits.append((line_no, line.strip()))
    return hits


def scan_skills(root: Path, private_terms: Path | None) -> int:
    skills = root / "skills"
    patterns = list(SKILL_PATTERNS)
    if private_terms is not None:
        patterns.extend(
            ("local-private-term", re.compile(re.escape(term), re.IGNORECASE))
            for line in private_terms.read_text(encoding="utf-8").splitlines()
            if (term := line.strip()) and not term.startswith("#")
        )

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
            for number, line in enumerate(path.read_text(encoding="utf-8").splitlines(), 1):
                for label, pattern in patterns:
                    if pattern.search(line):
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
    if args.paths and (args.skills_only or args.private_terms is not None):
        parser.error("explicit paths cannot be combined with a skills check")
    skills_status = scan_skills(root, args.private_terms) if not args.paths else 0
    if args.skills_only:
        return skills_status
    paths = [path.resolve() for path in args.paths] if args.paths else iter_default_paths(root)

    failures: list[str] = []
    for path in paths:
        if not path.is_file():
            continue
        for line_no, line in scan_file(path):
            failures.append(f"{rel_display(path, root)}:{line_no}: {line}")

    if failures:
        print("ERROR: operator-specific /Users/<name> paths found in portable deployable surfaces:", file=sys.stderr)
        for failure in failures:
            print(f"  {failure}", file=sys.stderr)
        return 1

    print(f"OK: scanned {len(paths)} portable deployable file(s)")
    return skills_status


if __name__ == "__main__":
    raise SystemExit(main())
