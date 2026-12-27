"""Check: legacy SQLite references after the Postgres cutover."""

from __future__ import annotations

import re
from typing import Iterable

from ..common import (
    Finding,
    is_allowlisted,
    line_of,
    operational_shell_scripts,
    read_text,
    rel_posix,
    strip_rust_comments,
)
from . import CheckSpec

PATTERN = re.compile(
    r"\brusqlite\b"
    r"|\bSqliteConnection\b"
    r"|\bSqlitePool\b"
    r"|\.sqlite\b"
    r"|sqlx::Sqlite\b",
)

CANDIDATE_MARKERS = ("sqlite", "Sqlite", "/*")

SCRIPT_PATTERN = re.compile(r"\bsqlite3\b|agentdesk\.sqlite")


def _run(allowlist: set[str]) -> Iterable[Finding]:
    from ..common import production_rust_files

    findings: list[Finding] = []
    for path in production_rust_files():
        rel = rel_posix(path)
        source = read_text(path)
        if not any(marker in source for marker in CANDIDATE_MARKERS):
            continue
        text = strip_rust_comments(source)
        for match in PATTERN.finditer(text):
            line = line_of(text, match.start())
            if is_allowlisted(allowlist, rel, line):
                continue
            findings.append(
                Finding(
                    rule="legacy_sqlite_refs",
                    severity="error",
                    file=rel,
                    line=line,
                    message=f"legacy SQLite reference: `{match.group(0)}`",
                )
            )
    for path in operational_shell_scripts():
        rel = rel_posix(path)
        text = read_text(path)
        for match in SCRIPT_PATTERN.finditer(text):
            line = line_of(text, match.start())
            if is_allowlisted(allowlist, rel, line):
                continue
            findings.append(
                Finding(
                    rule="legacy_sqlite_refs",
                    severity="error",
                    file=rel,
                    line=line,
                    message=f"operational script uses stale runtime SQLite path: `{match.group(0)}`",
                )
            )
    findings.sort(key=lambda f: (f.file, f.line or 0))
    return findings


CHECK = CheckSpec(
    key="legacy_sqlite_refs",
    title="Legacy SQLite references",
    description=(
        "rusqlite / Sqlite* / .sqlite references in production Rust, plus "
        "sqlite3 / agentdesk.sqlite in operational shell scripts. Surfaces fossils after the Postgres cutover."
    ),
    hard_gate=True,
    runner=_run,
)
