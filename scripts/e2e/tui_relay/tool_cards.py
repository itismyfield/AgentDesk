"""Recognize complete inline tool-card messages without treating them as answers."""

import re
from typing import Any


def is_tool_card(content: str) -> bool:
    lines = [line for line in content.splitlines() if line.strip()]
    return bool(lines) and all(line.startswith("-# ▸ ") for line in lines)


def _line_calls(line: str) -> int:
    label, _, detail = line.removeprefix("-# ▸ ").partition("  ")
    if folded := re.fullmatch(r"도구 ([0-9]+)개|.+ ×([0-9]+)", label):
        return int(folded[1] or folded[2])
    if label == "Bash":
        batch = re.fullmatch(r"Bash · [^·]+((?: · Bash){1,2})  [✓·?✗]", detail)
        if batch:
            return 1 + batch[1].count(" · Bash")
    if label == "REPL" and (group := re.search(r"\(([^()]+)\)  [✓·?✗]$", detail)):
        return sum(map(int, re.findall(r" ([0-9]+)(?= · |$)", group[1]))) or 1
    return 1


def tool_card_body(message: dict[str, Any], *, min_calls: int = 0) -> str | None:
    content = message.get("content") or ""
    if not isinstance(content, str) or not is_tool_card(content):
        return None
    if min_calls and sum(_line_calls(line) for line in content.splitlines() if line.strip()) < min_calls:
        return None
    return content
