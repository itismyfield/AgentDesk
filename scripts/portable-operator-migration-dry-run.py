#!/usr/bin/env python3
"""Dry-run portable env overrides for legacy migrated launchd operators."""

from __future__ import annotations

import argparse
import json
import shlex
from pathlib import Path, PurePosixPath
from typing import Any


def resolve_args() -> argparse.Namespace:
    parser = argparse.ArgumentParser(description=__doc__)
    roots = parser.add_mutually_exclusive_group(required=True)
    roots.add_argument("--legacy-home", type=Path, help="Explicit old home carrying the release root.")
    roots.add_argument("--root", type=Path, help="Explicit AgentDesk release root.")
    vault = parser.add_mutually_exclusive_group()
    vault.add_argument("--obsidian-vault-root", type=Path, help="Explicit previous vault with the old layout.")
    vault.add_argument("--obsidian-remote-root", type=Path, help="Explicit previous remote vault layout.")
    parser.add_argument("--obsidian-agents-src", type=Path)
    parser.add_argument("--obsidian-skill-root", type=Path)
    parser.add_argument("--routine-root", type=Path, help="Operator-owned routine directory.")
    parser.add_argument("--routine", action="append", default=[], help="Relative script file in the operator-owned routine tree.")
    args = parser.parse_args()
    if args.routine and not args.routine_root:
        parser.error("--routine requires --routine-root")
    for item in args.routine:
        path = PurePosixPath(item)
        if path.is_absolute() or ".." in path.parts or "\\" in item or ":" in item or len(path.parts) == 0:
            parser.error("--routine requires a relative path inside --routine-root")
    return args


def build_plan(args: argparse.Namespace) -> dict[str, Any]:
    root = args.root or args.legacy_home / ".adk" / "release"
    previous = args.obsidian_remote_root
    if args.obsidian_vault_root:
        previous = args.obsidian_vault_root / "RemoteVault"
    sources = {"AGENTDESK_ROOT_DIR": root}
    if args.obsidian_agents_src or previous:
        sources["AGENTDESK_OBSIDIAN_AGENTS_SRC"] = args.obsidian_agents_src or previous / "adk-config" / "agents"
    if args.obsidian_skill_root or previous:
        sources["AGENTDESK_OBSIDIAN_SKILL_ROOT"] = args.obsidian_skill_root or previous / "99_Skills"
    env_overrides = {key: path.expanduser().as_posix() for key, path in sources.items()}
    return {
        "dry_run": True,
        "proposed_owner": "operator-local environment and routine definitions",
        "env_overrides": env_overrides,
        "additional_dirs": [args.routine_root.expanduser().as_posix()] if args.routine_root else [],
        "routine_overrides": {
            script_ref: {"script": (args.routine_root / script_ref).expanduser().as_posix()}
            for script_ref in args.routine
        },
        "launchd_env_lines": [f"export {key}={shlex.quote(value)}" for key, value in env_overrides.items()],
    }


def main() -> int:
    plan = build_plan(resolve_args())
    print(json.dumps(plan, indent=2, sort_keys=True))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
