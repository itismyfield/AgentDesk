"""Check: direct Discord HTTP send/edit calls outside the outbound module.

Outbound Discord traffic must funnel through ``src/services/discord/outbound``
or ``src/services/message_outbox.rs``. Raw REST client construction belongs to
``src/services/discord`` and its definition file. Direct ``serenity::http::Http::send_message``
/ ``edit_message`` / ``ChannelId::send_message`` calls in other modules are
the regression we keep re-introducing (see #1282 background).
"""

from __future__ import annotations

import re
from typing import Iterable

from ..common import (
    Finding,
    is_allowlisted,
    line_of,
    read_text,
    rel_posix,
    stable_finding_key,
    strip_rust_comments,
)
from . import CheckSpec

ALLOWED_PARENTS = (
    "src/services/discord/outbound",
    "src/services/discord/answer_port",
    "src/services/message_outbox.rs",
    "src/services/discord/http",
)

RAW_HTTP_PARENTS = ("src/services/discord/", "src/services/discord_http.rs")
_RAW_HTTP_NAMES = {"build_discord_reqwest_client", "discord_api_base_url", "discord_api_url"}

_METHOD_NAMES = ("send_message", "send_files", "edit_message", "create_message")
_METHOD_PATTERN = "|".join(map(re.escape, _METHOD_NAMES))

PATTERN = re.compile(
    rf"\.\s*(?:{_METHOD_PATTERN})\s*\("
    rf"|\b(?:ChannelId|UserId|GuildChannel|PrivateChannel|Http)::(?:{_METHOD_PATTERN})\b",
)

FN_PATTERN = re.compile(r"\b(?:async\s+)?fn\s+([A-Za-z0-9_]+)\s*\(")


def _enclosing_fn(text: str, offset: int) -> str:
    matches = list(FN_PATTERN.finditer(text[:offset]))
    if not matches:
        return "<module>"
    return matches[-1].group(1)


def _snippet_context(text: str, offset: int, match_text: str) -> str:
    start = max(0, offset - 160)
    end = min(len(text), offset + 160)
    return f"{_enclosing_fn(text, offset)}::{match_text}::{' '.join(text[start:end].split())}"


def _raw_http(allowlist: set[str]) -> Iterable[Finding]:
    from ci.rust_test_sources import production_tokens
    from ..common import REPO_ROOT, is_test_rs, production_rust_files

    crates = (path for path in sorted((REPO_ROOT / "crates").rglob("*.rs")) if not is_test_rs(path))
    for path in (*production_rust_files(), *crates):
        rel = rel_posix(path)
        if rel.startswith(RAW_HTTP_PARENTS):
            continue
        text = read_text(path)
        if "HttpOutbound" not in text and not any(name in text for name in _RAW_HTTP_NAMES):
            continue
        key = stable_finding_key("raw_discord_http", rel, "file")
        tokens = production_tokens(path) or []
        values = [token.value for token in tokens]
        for index, token in enumerate(tokens):
            literal = (
                values[index : index + 2] == ["HttpOutbound", "{"]
                and values[max(index - 1, 0)] not in {"struct", "impl", "for", ">"}
            )
            constructor = literal or values[index : index + 4] == ["HttpOutbound", ":", ":", "new"]
            if not constructor and token.value not in _RAW_HTTP_NAMES:
                continue
            if token.kind == "string" or is_allowlisted(allowlist, rel, token.line, key):
                continue
            name = "HttpOutbound" if constructor else token.value
            yield Finding(
                rule="direct_discord_sends",
                severity="error",
                file=rel,
                line=token.line,
                message=f"raw Discord HTTP outside src/services/discord: `{name}`",
                extra={"allowlist_key": key},
            )


def _run(allowlist: set[str]) -> Iterable[Finding]:
    from ..common import production_rust_files

    findings: list[Finding] = list(_raw_http(allowlist))
    for path in production_rust_files():
        rel = rel_posix(path)
        if any(rel.startswith(parent) for parent in ALLOWED_PARENTS):
            continue
        text = read_text(path)
        if "/*" not in text and not any(name in text for name in _METHOD_NAMES):
            continue
        stripped = strip_rust_comments(text)
        for match in PATTERN.finditer(stripped):
            line = line_of(stripped, match.start())
            match_text = match.group(0).strip()
            key = stable_finding_key(
                "direct_discord_sends",
                rel,
                _snippet_context(stripped, match.start(), match_text),
            )
            if is_allowlisted(allowlist, rel, line, key):
                continue
            findings.append(
                Finding(
                    rule="direct_discord_sends",
                    severity="error",
                    file=rel,
                    line=line,
                    message=f"direct Discord send/edit call: `{match_text}`",
                    extra={"allowlist_key": key},
                )
            )
    findings.sort(key=lambda f: (f.file, f.line or 0))
    return findings


CHECK = CheckSpec(
    key="direct_discord_sends",
    title="Direct Discord send/edit",
    description=(
        "Direct serenity send_message/edit_message/reply calls outside the "
        "outbound queue (src/services/discord/outbound/, message_outbox.rs), "
        "and raw Discord HTTP outside src/services/discord."
    ),
    hard_gate=True,
    runner=_run,
)
