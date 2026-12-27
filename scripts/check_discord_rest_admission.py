#!/usr/bin/env python3
"""Reject a production Discord REST request that does not pass `admitted` (#10742)."""
from __future__ import annotations

from pathlib import Path
import re
import sys

from rust_production import _production_text
from test_only_module_skip_pin import whole_test_files

ROOT = Path(__file__).resolve().parents[1]
WRAPPERS = {"admitted"}
HTTP_CALL = re.compile(
    r"\b(?:http|rest)(?:\(\))?\s*\.\s*((?:get|create|edit|delete|send|add|remove|start|execute|broadcast|"
    r"follow|crosspost|join|leave|kick|ban|pin|unpin|modify)_\w+|request|fire)\s*(?:::<[^()]*>)?\("
)
MODEL_CALL = re.compile(
    r"(?<!\bview)\.\s*(to_channel|to_user|messages|message|say|reply|reply_ping|react|send_message|send_files|"
    r"direct_message|dm|broadcast_typing|edit|edit_message|edit_thread|delete|delete_messages?|"
    r"delete_reaction\w*|delete_reactions|create_(?:channel|command|dm_channel|reaction|thread\w*|forum_post|webhook)|"
    r"set_commands|get_(?:active_threads|message|commands?|archived\w*|thread_members?)|channels|member|members|"
    r"roles|pin|pins|unpin|join_thread|leave_thread|add_thread_member|remove_thread_member|webhooks)"
    r"\s*\(\s*[&*]*\s*[\w.]*\b(?:http|ctx|rest|serenity_context|cache_http)(?:\(\))?\s*[,)]"
)
RAW_SEND = re.compile(r"\.\s*(send)\s*\(\s*\)")
INTERACTION_REPLY = re.compile(r"create_interaction_response|\w*(?:original|followup)\w*")


def callers(source: str, position: int):
    depth = 0
    for index in range(position - 1, -1, -1):
        char = source[index]
        if char in ")]}":
            depth += 1
        elif char in "([{" and depth:
            depth -= 1
        elif char == "(":
            name = re.search(r"(\w+)\s*$", source[max(0, index - 80):index])
            if name:
                yield name[1]
        elif char == ";" and not depth:
            return


def unadmitted(source: str, bot_token: bool) -> list[tuple[int, str]]:
    patterns = [HTTP_CALL, MODEL_CALL] + [RAW_SEND] * bot_token
    return sorted(
        (source.count("\n", 0, call.start(1)) + 1, call[1])
        for pattern in patterns
        for call in pattern.finditer(source)
        if not INTERACTION_REPLY.fullmatch(call[1])
        and WRAPPERS.isdisjoint(callers(source, call.start()))
    )


def scan(root: Path) -> list[str]:
    sources = {path: path.read_text() for path in sorted((root / "src").rglob("*.rs"))}
    excluded = whole_test_files(sources)
    found = []
    for path, raw in sources.items():
        name = path.relative_to(root).as_posix()
        if path in excluded or name.startswith("src/cli/"):
            continue
        bot_token = '"Bot {' in raw
        if unadmitted(raw, bot_token):
            calls = unadmitted(_production_text(path), bot_token)
            found += [f"{name}:{line}: {call}" for line, call in calls]
    return found


if __name__ == "__main__":
    direct = scan(ROOT)
    for call in direct:
        print(f"{call} sends a Discord request outside admitted()", file=sys.stderr)
    sys.exit(bool(direct))
