#!/usr/bin/env python3
"""Reject message_outbox producers that bypass the validated service boundary."""

from __future__ import annotations

import re
import sys
from pathlib import Path

OUTBOX_CANDIDATE = re.compile(r"_outbox", re.IGNORECASE)
INSERT = re.compile(r"INSERT\s+INTO\s+message_outbox\b", re.IGNORECASE)
CANONICAL = {
    Path("src/db/message_outbox/notice.rs"),
    Path("src/db/replay_disposition/hold_notice/outbox.rs"),
    Path("src/services/message_outbox.rs"),
    Path("src/services/message_outbox_recovery.rs"),
}
TEST_ONLY_PATHS = {
    Path("src/services/message_outbox_circuit_authority_tests.rs"),
    Path("src/services/message_outbox_recovery_tests.rs"),
}


def audit(root: Path) -> list[str]:
    findings: list[str] = []
    for path in sorted((root / "src").rglob("*.rs")):
        relative = path.relative_to(root)
        if relative in CANONICAL or relative in TEST_ONLY_PATHS:
            continue
        text = path.read_text(encoding="utf-8")
        if not OUTBOX_CANDIDATE.search(text):
            continue
        matches = list(INSERT.finditer(text))
        for match in matches:
            line = text.count("\n", 0, match.start()) + 1
            findings.append(
                f"{relative}:{line}: raw INSERT INTO message_outbox must use "
                "services::message_outbox validated helpers"
            )
    return findings


def main() -> int:
    findings = audit(Path.cwd())
    if findings:
        print("message_outbox raw-insert audit failed:", file=sys.stderr)
        for finding in findings:
            print(f"  {finding}", file=sys.stderr)
        return 1
    print("message_outbox raw-insert audit passed")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
