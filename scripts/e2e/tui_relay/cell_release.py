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
    parser.add_argument("--receipt", action="append", type=Path, default=[])
    parser.add_argument("--routine-receipt", action="append", nargs=2, type=Path,
                        metavar=("ATTACH_RESPONSE", "RUNS_RESPONSE"), default=[])
    parser.add_argument("--no-threads", action="store_true")
    args = parser.parse_args(argv)
    if args.no_threads == bool(args.receipt or args.routine_receipt):
        parser.error("provide thread receipts, routine receipts, or --no-threads")
    for label, token in (("--cell", args.cell), ("--run-id", args.run_id)):
        if not re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9_.-]*", token) or "--" in token:
            parser.error(f"{label} must be a single identifier without '--'")
    parent = args.parent_channel_id
    if not _discord_id(parent):
        parser.error("--parent-channel-id must be a Discord ID")

    try:
        threads = [_thread_receipt(path, parent, args.run_id) for path in args.receipt]
        for attachment, runs in args.routine_receipt:
            threads.extend(_routine_threads(attachment, runs, args.run_id))
        for thread in dict.fromkeys(threads):
            result = subprocess.run(
                [args.agentdesk_bin, "discord", "thread-archive", thread, "--expect-parent", parent,
                 "--remove-owner", "--json"],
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


def _receipt(path: Path) -> dict:
    value = json.loads(path.read_text(encoding="utf-8"))
    if not isinstance(value, dict):
        raise ValueError(f"{path}: expected a JSON receipt object")
    return value


def _owned_name(value: object, run_id: str) -> bool:
    return isinstance(value, str) and value.startswith(f"{run_id}--")


def _thread_receipt(path: Path, parent: str, run_id: str) -> str:
    receipt = _receipt(path)
    thread = receipt.get("id")
    if (
        receipt.get("kind") != "thread" or receipt.get("parent_channel_id") != parent
        or not _discord_id(thread) or not _owned_name(receipt.get("name"), run_id)
        or not isinstance(receipt.get("created"), bool)
    ):
        raise ValueError(f"{path}: receipt does not match the leg and its parent channel")
    return thread


def _routine_threads(attachment: Path, runs_path: Path, run_id: str) -> list[str]:
    routine = _receipt(attachment).get("routine")
    if (not isinstance(routine, dict) or not _owned_name(routine.get("name"), run_id)
            or not isinstance(routine.get("id"), str) or not routine["id"]
            or "discord_thread_id" not in routine or routine["discord_thread_id"] is not None):
        raise ValueError(f"{attachment}: expected this leg's fresh routine attachment")
    runs = _receipt(runs_path).get("runs")
    if not isinstance(runs, list) or not runs:
        raise ValueError(f"{runs_path}: expected routine run records")
    threads = []
    for run in runs:
        if (not isinstance(run, dict) or run.get("routine_id") != routine["id"]
                or not run.get("finished_at") or not isinstance(run.get("run_spec"), dict)):
            raise ValueError(f"{runs_path}: expected completed runs of the attached routine")
        thread = run["run_spec"].get("discord_thread_id")
        if thread is not None:
            if not _discord_id(thread):
                raise ValueError(f"{runs_path}: invalid Discord thread ID in routine run")
            threads.append(thread)
    return threads
