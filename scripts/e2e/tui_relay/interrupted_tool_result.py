"""Read the native transcript evidence for the E8322 interrupted Bash call."""

from __future__ import annotations

import re

from .normal_intake_evidence import content, tool_result
from .wait_timeout import marker_identity

RUN_BOUNDARY = re.compile(r"\[E2E:E8322:([^:\]\s]+):(START|AFTER)\]")
PLACEHOLDER = "[Tool call interrupted: the session ended before this call's result was recorded"
INTERRUPT_PREFIXES = ("[Tool call interrupted:", "[Request interrupted by user")


def blocks(row, kind):
    value = row.get("message", {}).get("content")
    if isinstance(value, list):
        yield from (block for block in value if isinstance(block, dict) and block.get("type") == kind)


def prompt(row):
    if (row.get("type") != "user" or row.get("isMeta") or row.get("isCompactSummary")
            or tool_result(row)):
        return ""
    text = content(row).strip()
    if text.startswith(("<task-notification>", "[Request interrupted by user")):
        return ""
    return text


def descends_from(rows, target, line, row):
    by_uuid = {}
    for position, entry in rows:
        uuid = entry.get("uuid")
        if uuid:
            by_uuid[uuid] = None if uuid in by_uuid else (position, entry)
    while line > target:
        parent = by_uuid.get(row.get("parentUuid"))
        if parent is None or parent[0] >= line:
            return False
        line, row = parent
    return line == target


def result_text(block):
    value = block.get("content")
    if isinstance(value, list) and all(isinstance(part, dict) and part.get("type") == "text"
                                       and isinstance(part.get("text"), str) for part in value):
        value = "\n".join(part["text"] for part in value)
    return value.strip() if isinstance(value, str) else ""


def witness(rows, *, run_id, session_id):
    locations = {}
    report = {"verdict": "UNEVALUABLE", "rows": locations}
    rows = [(line, row) for line, row in rows if row.get("sessionId") == session_id and not row.get("isSidechain")]
    prompts = {line: RUN_BOUNDARY.findall(text) for line, row in rows if (text := prompt(row))}
    run_names = {run_id, marker_identity(run_id)}
    starts = [line for line, markers in prompts.items()
              for run, phase in markers if phase == "START" and run in run_names]
    locations["start"] = starts
    if len(starts) != 1 or len(prompts[starts[0]]) != 1:
        return report
    start = starts[0]
    later_prompts = [(line, markers) for line, markers in prompts.items() if line > start]
    turn_end = next((line for line, _ in later_prompts), float("inf"))
    run_end = next((line for line, markers in later_prompts if markers), float("inf"))

    calls = [(line, row, block) for line, row in rows if row.get("type") == "assistant"
             for block in blocks(row, "tool_use")]
    bash_calls = [(line, row, block) for line, row, block in calls
                  if start < line < turn_end and block.get("name") == "Bash"]
    locations["tool_use"] = [line for line, _, _ in bash_calls]
    if len(bash_calls) != 1:
        return report
    call_line, call_row, call = bash_calls[0]
    tool_id = call.get("id")
    if (not isinstance(tool_id, str) or not tool_id.strip() or not isinstance(call.get("input"), dict)
            or sum(block.get("id") == tool_id for _, _, block in calls) != 1
            or not descends_from(rows, start, call_line, call_row)):
        return report

    # Resume can append a result after another input. The session and unique tool ID
    # bind both results to the original call even when their parent UUIDs differ.
    results = [(line, row, block) for line, row in rows if row.get("type") == "user"
               for block in blocks(row, "tool_result") if block.get("tool_use_id") == tool_id]
    locations["tool_result"] = [line for line, _, _ in results]
    if len(results) != 2:
        return report
    (first, _, placeholder), (second, _, actual) = results
    if not call_line < first < second < run_end:
        return report
    if any(row.get("sourceToolAssistantUUID") not in (None, call_row.get("uuid")) for _, row, _ in results):
        return report
    placeholder_text, actual_text = result_text(placeholder), result_text(actual)
    if (placeholder_text.startswith(PLACEHOLDER) and placeholder_text.endswith("]")
            and actual_text and not actual_text.startswith(INTERRUPT_PREFIXES)):
        report["verdict"] = "WITNESSED"
    return report
