"""Helpers for tailing Claude / Codex JSONL transcripts."""

from __future__ import annotations

import json
from pathlib import Path
from typing import Any, Iterable


def tail_jsonl_lines(path: Path) -> Iterable[tuple[int, dict[str, Any]]]:
    """Yield `(line_end_offset, parsed_json)` from the given JSONL file."""

    if not path.exists():
        return
    with path.open("rb") as fp:
        offset = 0
        for raw in fp:
            offset += len(raw)
            text = raw.decode("utf-8", errors="replace").strip()
            if not text:
                continue
            try:
                parsed = json.loads(text)
            except json.JSONDecodeError:
                continue
            yield offset, parsed
