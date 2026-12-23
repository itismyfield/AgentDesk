#!/usr/bin/env python3
"""Cut one channel's incident window into a fake-provider replay bundle without conversation text."""
from __future__ import annotations

import argparse
import datetime as dt
import json
import re
import sys
from pathlib import Path

SCHEMA = "agentdesk.e2e_replay.v1"
IDLE_CAP_MS = 2000
HOOKS = {"session_start": "SessionStart", "user_prompt_submit": "UserPromptSubmit", "stop": "Stop"}
TEXT_KEYS = {"text", "content", "prompt", "message", "last_assistant_message", "thinking", "answer",
             "stream", "after_text", "summary", "output", "stdout", "stderr"}
MARK = re.compile(r"[a-z][a-z0-9-]*\d{4}|⟦redacted:[a-z-]+⟧")
SECRETS = [re.compile(pattern) for pattern in (
    r"[MNO][A-Za-z\d_-]{23,27}\.[A-Za-z\d_-]{6}\.[A-Za-z\d_-]{27,40}",
    r"\bsk-(?:ant-)?[A-Za-z0-9_-]{16,}",
    r"\bgh[pousr]_[A-Za-z0-9]{30,}",
    r"\bxox[abposr]-[A-Za-z0-9-]{10,}",
    r"\b(?:AKIA|ASIA)[0-9A-Z]{16}\b",
    r"(?i)\bbearer\s+[A-Za-z0-9._~+/-]{16,}",
    r"-----BEGIN [A-Z ]*PRIVATE KEY",
    r"\beyJ[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}\.",
    r"(?i)(?:token|secret|password|api[_-]?key)[\"']?\s*[:=]\s*[\"']?[^\s\"',]{8,}",
)]
PERSONAL = [re.compile(r"/(?:Users|home)/[^/\s\"']+"), re.compile(r"[A-Za-z]:\\Users\\[^\\\s\"']+")]
RECORD_KEYS = {"type", "subtype", "uuid", "apiBlockIndex", "isSidechain", "isMeta", "hookCount", "hasOutput",
               "message", "attachment"}
MESSAGE_KEYS = {"id", "role", "type", "content", "stop_reason"}
ATTACHMENT_KEYS = {"type", "hookName", "hookEvent", "exitCode"}


def scan(value, key=None, path="$", tool=False):
    found = []
    if isinstance(value, dict):
        for name, item in value.items():
            found += [f"{path}: secret-shaped key" for pattern in SECRETS if pattern.search(name)]
            found += [f"{path}: personal path in key" for pattern in PERSONAL if pattern.search(name)]
            inside = tool or (value.get("type") == "tool_use" and name == "input")
            found += scan(item, name, f"{path}.{name}", inside)
    elif isinstance(value, list):
        for index, item in enumerate(value):
            found += scan(item, key, f"{path}[{index}]", tool)
    elif isinstance(value, str):
        found += [f"{path}: secret-shaped value" for pattern in SECRETS if pattern.search(value)]
        found += [f"{path}: personal path" for pattern in PERSONAL if pattern.search(value)]
        if (tool or key in TEXT_KEYS) and not MARK.fullmatch(value):
            found.append(f"{path}: conversation text is not a marker")
    return found


def leaks(bundle):
    found = scan(bundle)
    found += [f"$.steps.{marker}: step key is not a marker" for marker in (bundle.get("steps") or {})
              if not MARK.fullmatch(marker)]
    source = bundle.get("source") or {}
    found += [f"$.source.{field}: required metadata missing" for field in ("provider", "cli_version")
              if not isinstance(source.get(field), str) or not source[field]]
    return found


def instant(text):
    return dt.datetime.fromisoformat(text.replace("Z", "+00:00"))


def millis(later, earlier):
    return max(0, round((later - earlier).total_seconds() * 1000))


def paced(timed, origin):
    events, previous, clock = [], origin, 0
    for moment, event in sorted(timed, key=lambda item: item[0]):
        clock += min(millis(moment, previous), IDLE_CAP_MS)
        previous = max(previous, moment)
        events.append(event if isinstance(event, str) else dict(event, at_ms=clock))
    return events


def lines(path):
    return [json.loads(line) for line in Path(path).read_text().splitlines() if line.strip()]


def prompt_row(row):
    content = (row.get("message") or {}).get("content")
    return row.get("type") == "user" and isinstance(content, str) and not row.get("isMeta")


def redact(row, marks):
    kept = {key: value for key, value in row.items() if key in RECORD_KEYS}
    if "attachment" in kept:
        kept["attachment"] = {key: value for key, value in kept["attachment"].items() if key in ATTACHMENT_KEYS}
    message = kept.get("message")
    if not isinstance(message, dict):
        return kept
    message = {key: value for key, value in message.items() if key in MESSAGE_KEYS}
    blocks = []
    for block in message.get("content") if isinstance(message.get("content"), list) else []:
        kind = block.get("type")
        if kind == "text":
            blocks.append({"type": "text", "text": marks(block)})
        elif kind == "tool_use":
            blocks.append({"type": "tool_use", "id": block.get("id"), "name": block.get("name"), "input": {}})
        elif kind == "tool_result":
            blocks.append({"type": "tool_result", "tool_use_id": block.get("tool_use_id"),
                           "content": "⟦redacted:tool-result⟧"})
    if isinstance(message.get("content"), str):
        blocks = "⟦redacted:user-text⟧"
    message["content"] = blocks
    kept["message"] = message
    return kept


def binding_rows(path, channel, since, until):
    rows = [row for row in lines(path) if row.get("channel_id") == channel
            and since <= instant(row["committed_at"]) <= until]
    observed = [[next(iter(row["new"])), row["cause"], (row.get("evidence") or {}).get("hook_event")] for row in rows]
    hooks = sorted({(instant(row.get("published_at") or row["evidence"]["received_at"]), HOOKS[event])
                    for row in rows if (event := (row.get("evidence") or {}).get("hook_event")) in HOOKS})
    appeared = [instant(row["committed_at"]) for row in rows if "resolved" in row["new"]]
    return observed, hooks, appeared


def discord_inputs(path, channel, since, until):
    inputs = {}
    intake = re.compile(r"\bintake_stage\s+msg_id=(\d+)\s+stage=hourglass\b")
    source = re.compile(rf"\bchannel_id={channel}\b")
    sgr = re.compile(r"\x1b\[[0-9;]*m")
    for line in Path(path).read_text().splitlines():
        line = sgr.sub("", line)
        found = intake.search(line)
        if found and source.search(line):
            recorded = instant(line.split(maxsplit=1)[0])
            if since <= recorded <= until:
                inputs.setdefault(found.group(1), recorded)
    return sorted(inputs.values())


def issue_tag(text):
    if not re.fullmatch(r"\d{4,}", text):
        raise argparse.ArgumentTypeError("expected at least four digits")
    return text


def bundle(args):
    since, until = instant(args.since), instant(args.until)
    observed, hooks, appeared = binding_rows(args.binding_events, args.channel, since, until)
    transcript = [row for row in lines(args.transcript) if "timestamp" in row
                  and since <= instant(row["timestamp"]) <= until]
    prompts = [instant(row["timestamp"]) for row in transcript if prompt_row(row)]
    inputs = discord_inputs(args.dcserver_log, args.channel, since, until)
    if len(inputs) != len(prompts):
        raise SystemExit(f"{len(inputs)} Discord inputs but {len(prompts)} transcript prompts; "
                         "provider-initiated turns are not replayable")
    versions = sorted({row["version"] for row in transcript if row.get("version")})
    first_turn = prompts[0] if prompts else until
    opening = [(moment, {"hook": name, "detached": True}) for moment, name in hooks
               if moment < first_turn and name == "SessionStart"]
    early = [row for row in transcript if instant(row["timestamp"]) < first_turn]
    texts = iter(range(1, 1 << 30))
    created = [moment for moment in appeared if moment < first_turn] or [instant(row["timestamp"]) for row in early]
    opening.append((created[0] if created else min((moment for moment, _ in opening), default=first_turn),
                    {"create": {}}))
    opening += [(instant(row["timestamp"]), {"record": redact(row, lambda _: f"note{next(texts)}-{args.tag}")})
                for row in early]
    startup = paced(opening, min((moment for moment, _ in opening), default=first_turn))
    steps, schedule, stops = {}, [], []
    for index, began in enumerate(prompts):
        ended = prompts[index + 1] if index + 1 < len(prompts) else until
        marker, answer = f"in{index + 1}-{args.tag}", f"out{index + 1}-{args.tag}"
        rows = [row for row in transcript if began < instant(row["timestamp"]) < ended and not prompt_row(row)]
        final = max((at for at, row in enumerate(rows) if row.get("type") == "assistant"
                     and any(block.get("type") == "text" for block in row["message"].get("content", []))), default=-1)
        opened = min(inputs[index], began)
        closed = min(inputs[index + 1], ended) if index + 1 < len(prompts) else ended
        owned = [(moment, name) for moment, name in hooks if opened <= moment < closed and name != "SessionStart"]
        timed = [(began, "user")]
        timed += [(moment, {"hook": name}) for moment, name in owned if name != "Stop"]
        if not any(name == "UserPromptSubmit" for _, name in owned):
            timed.append((began, {"hook": "UserPromptSubmit", "synthesized": True}))
        for at, row in enumerate(rows):
            label = answer if at == final else None
            timed.append((instant(row["timestamp"]), {"record": redact(
                row, lambda _, label=label: label or f"note{next(texts)}-{args.tag}")}))
        last = max(moment for moment, _ in timed)
        recorded_stop = [moment for moment, name in owned if name == "Stop"]
        stop = recorded_stop[0] if recorded_stop else last
        timed.append((stop, {"hook": "Stop"} if recorded_stop else {"hook": "Stop", "synthesized": True}))
        timed.append((max(stop, last), "ready"))
        stops.append(stop)
        steps[marker] = {"answer": answer, "events": paced(timed, min(moment for moment, _ in timed))}
        if index and inputs[index] >= stops[index - 1]:
            gap = millis(inputs[index], stops[index - 1])
            schedule.append({"after_text": f"out{index}-{args.tag}", "at_ms": min(gap, IDLE_CAP_MS),
                             "message": marker})
        else:
            gap = millis(inputs[index], inputs[index - 1]) if index else 0
            schedule.append({"at_ms": min(gap, IDLE_CAP_MS), "message": marker})
    return {"schema": SCHEMA,
            "source": {"provider": "claude", "cli_version": versions[-1] if versions else "unrecorded",
                       "incident": args.incident, "window": [args.since, args.until]},
            "observed_binding": observed, "startup": startup, "steps": steps, "inputs": schedule}


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--channel", type=int, required=True)
    parser.add_argument("--since", required=True)
    parser.add_argument("--until", required=True)
    parser.add_argument("--binding-events", required=True)
    parser.add_argument("--transcript", required=True)
    parser.add_argument("--dcserver-log", required=True)
    parser.add_argument("--incident", required=True)
    parser.add_argument("--tag", required=True, type=issue_tag)
    parser.add_argument("--out", required=True)
    args = parser.parse_args(argv)
    result = bundle(args)
    found = leaks(result)
    if found:
        print("\n".join(found), file=sys.stderr)
        return 1
    Path(args.out).write_text(json.dumps(result, indent=1, ensure_ascii=False) + "\n")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
