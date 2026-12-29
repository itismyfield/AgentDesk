"""Recognize complete inline tool-card messages without treating them as answers."""

import re
from typing import Any


def is_tool_card(content: str) -> bool:
    lines = [line for line in content.splitlines() if line.strip()]
    return bool(lines) and all(line.startswith("-# ▸ ") for line in lines)


def _calls(text: str) -> int:
    total = 0
    for line in text.splitlines():
        if line.startswith('-# ▸ '):
            folded = re.search(r' ×([0-9]+)(?: |$)|^\-# ▸ 도구 ([0-9]+)개$', line)
            total += int(folded[1] or folded[2]) if folded else 1
            if line.startswith('-# ▸ REPL '):
                total += sum(map(int, re.findall(r' ([0-9]+)(?= · |\))', line)))
    return total


def tool_card_body(message: dict[str, Any], *, min_calls: int = 0) -> str | None:
    content = message.get("content") or ""
    if not isinstance(content, str) or not is_tool_card(content):
        return None
    return content if not min_calls or _calls(content) >= min_calls else None
