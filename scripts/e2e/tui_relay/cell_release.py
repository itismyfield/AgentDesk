"""Archive a verification leg's Discord threads before recording CELL_RELEASE."""

from __future__ import annotations

import argparse
import json
import re
import subprocess
import sys
from pathlib import Path


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(prog="run_tui_relay.py cell-release", description=__doc__)
    parser.add_argument("--cell", required=True)
    parser.add_argument("--run-id", required=True)
    parser.add_argument("--parent-channel-id", required=True)
    parser.add_argument("--event-writer", required=True, type=Path)
    parser.add_argument("--agentdesk-bin", default="agentdesk")
    receipts = parser.add_mutually_exclusive_group(required=True)
    receipts.add_argument("--receipt", action="append", type=Path)
    receipts.add_argument("--no-threads", action="store_true")
    args = parser.parse_args(argv)
    for label, token in (("--cell", args.cell), ("--run-id", args.run_id)):
        if not re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9_.-]*", token) or "--" in token:
            parser.error(f"{label} must be a single identifier without '--'")
    parent = args.parent_channel_id
    if not _discord_id(parent):
        parser.error("--parent-channel-id must be a Discord ID")

    try:
        threads = dict.fromkeys(
            thread for path in args.receipt or ()
            if (thread := _created_thread(path, parent, args.run_id)) is not None
        )
        for thread in threads:
            result = subprocess.run(
                [args.agentdesk_bin, "discord", "thread-archive", thread, "--expect-parent", parent, "--json"],
                check=True, stdout=subprocess.PIPE, text=True, timeout=30,
            )
            archived = json.loads(result.stdout)
            if not isinstance(archived, dict) or (
                archived.get("id") != thread or archived.get("parent_channel_id") != parent
                or archived.get("archived") is not True
            ):
                raise ValueError(f"archive was not confirmed for thread {thread}")
        subprocess.run(
            ["bash", str(args.event_writer), f"CELL_RELEASE {args.cell} {args.run_id}"],
            check=True, timeout=30,
        )
    except (OSError, ValueError, subprocess.SubprocessError) as error:
        print(f"CELL_RELEASE {args.cell} {args.run_id} failed: {error}", file=sys.stderr)
        return 1
    return 0


def _discord_id(value: object) -> bool:
    return isinstance(value, str) and bool(re.fullmatch(r"[1-9][0-9]{0,19}", value)) and int(value) < 2**64


def _created_thread(path: Path, parent: str, run_id: str) -> str | None:
    receipt = json.loads(path.read_text(encoding="utf-8"))
    if not isinstance(receipt, dict):
        raise ValueError(f"{path}: expected a Discord thread-create receipt")
    thread = receipt.get("id")
    name = receipt.get("name")
    if (
        receipt.get("kind") != "thread" or receipt.get("parent_channel_id") != parent
        or not _discord_id(thread) or not isinstance(name, str) or not name.startswith(f"{run_id}--")
        or not isinstance(receipt.get("created"), bool)
    ):
        raise ValueError(f"{path}: receipt does not match the leg and its parent channel")
    return thread if receipt["created"] else None
