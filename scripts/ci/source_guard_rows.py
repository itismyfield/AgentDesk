"""Parse the source-text test guard allowlist."""

import re


SOURCE_GUARD_TOOLS = frozenset({"lexer", "direct", "include_str", "scanner"})
SOURCE_GUARD_ROW_RE = re.compile(
    r"(\S+) ((?:[A-Za-z_][A-Za-z0-9_]*::)+[A-Za-z_][A-Za-z0-9_]*) \| ([^|]*?) \| (.*)"
)


def parse_source_guard_rows(text: str, source) -> tuple[dict[tuple[str, str], str], list[str]]:
    lines = text.splitlines()
    findings: list[str] = []
    if len(lines) < 2 or not all(line.startswith("# ") for line in lines[:2]):
        findings.append(f"{source}:1: needs its two `# ` header comment lines")
    rows: dict[tuple[str, str], str] = {}
    for line_no, line in enumerate(lines[2:], start=3):
        match = SOURCE_GUARD_ROW_RE.fullmatch(line)
        if match is None:
            findings.append(f"{source}:{line_no}: expected `<crate> <module path>::<test> | <tool> | <reason>`")
            continue
        crate, test_id, tool, reason = match.groups()
        if tool not in SOURCE_GUARD_TOOLS:
            findings.append(f"{source}:{line_no}: tool `{tool}` is not one of {sorted(SOURCE_GUARD_TOOLS)}")
        if not reason.strip():
            findings.append(f"{source}:{line_no}: `{test_id}` needs a reason")
        if (crate, test_id) in rows:
            findings.append(f"{source}:{line_no}: `{test_id}` is listed twice")
        rows[crate, test_id] = line
    return rows, findings
