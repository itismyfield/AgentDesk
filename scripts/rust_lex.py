"""Shared Rust lexical string/comment stripper for guard scripts.

This module extracts string literals, char literals, and comments from Rust
source code while preserving column positions. It maintains cross-line state
for multi-line constructs (strings, raw strings, block comments).

Used by multiple guard scripts to blank prose and syntax that would otherwise
cause false matches. Blanked output keeps character and brace counts honest
for downstream analysis.

Cross-line state: an unbalanced `{` inside a multi-line raw string poisons
downstream brace-depth tracking without this stripper, hiding later code
under test-only cfg conditions.

Patterns handled:
  * Normal strings with escapes: "…"
  * Byte strings: b"…"
  * Raw strings: r"…", r#"…"#, br"…", b"…" (handled separately)
  * Char literals: '…' (lifetimes like 'a do not match)
  * Line comments: // (rest of line stripped)
  * Block comments: /* … */ (nested depth tracked)
"""

from __future__ import annotations

import re
from dataclasses import dataclass
from pathlib import Path
from typing import Iterator


class ParseError(ValueError):
    pass


def cfg_item_end(code: str, start: int, scan_balanced) -> int:
    """Accept a gated range only when its boundary invariants hold."""
    end = _cfg_item_end(code, start, scan_balanced)
    if re.match(r"\s*(?:else\b|=>|\.(?!\.)|\?)", code[end:]):
        raise ParseError(f"cfg range ends before continuation at offset {end}")
    span = code[start:end]
    if re.search(r"#\[\s*cfg\s*\(\s*not\s*\(\s*test\s*\)\s*\)\s*\]", span):
        raise ParseError(f"cfg range includes production cfg at offset {start}")
    depth = arrows = 0
    for match in re.finditer(r"=>|[(){}\[\]]", span):
        token = match[0]
        if token == "=>" and depth == 0:
            arrows += 1
        depth += (token in "([{") - (token in ")]}")
    if arrows > 1:
        raise ParseError(f"cfg range includes multiple match arms at offset {start}")
    return end


def _cfg_item_end(code: str, start: int, scan_balanced) -> int:
    """Find a gated item/list element's end without consuming its parent delimiter."""
    pos = start
    while attr := re.match(r"\s*#\[", code[pos:]):
        _, pos = scan_balanced(code, pos + attr.end() - 1, "[", "]")
    item = re.match(r"\s*(?:pub(?:\([^)]*\))?\s+)?(?:fn|const|static|struct|enum|union|impl|mod|use|type|trait|macro_rules|async|unsafe|extern)\b", code[pos:])
    binding = re.match(r"\s*let\b", code[pos:])
    statement = re.match(r"\s*(?:'\w+\s*:\s*)?(?:(?:if|match|for|while|loop)\b|\{)", code[pos:])
    angles = 0
    while pos < len(code):
        char = code[pos]
        if char in "([{":
            block_element = char == "{" and re.search(r"(?:=>\s*(?:unsafe\s*|'\w+\s*:\s*)?|!)\s*$", code[start:pos])
            _, pos = scan_balanced(code, pos, char, {"(": ")", "[": "]", "{": "}"}[char])
            if angles:
                continue
            if item and char == "{":
                return pos
            if char == "{" and not binding:
                comma = re.match(r"\s*,", code[pos:])
                if comma:
                    return pos + comma.end()
                continuation = r"(?:else\b|[.?])" if statement else r"(?:else\b|if\b|=>|[|.?+*/%&^<>-]|as\b|==|!=)"
                if block_element or not re.match(r"\s*" + continuation, code[pos:]):
                    return pos
        elif char == "<" and not (item or binding or statement):
            prefix = code[start:pos].rstrip()
            if angles or prefix.endswith(("::", "=>")) or not re.search(r"\bif\b|=>", prefix):
                angles += 1
            pos += 1
        elif angles:
            if char in "})];" or code.startswith("=>", pos):
                raise ParseError("generic field boundary is uncertain")
            if char == ">" and code[pos - 1] != "-":
                angles -= 1
            pos += 1
        elif char in "})]":
            return pos
        elif char == ";" or (not (item or binding) and char == ","):
            return pos + 1
        else:
            pos += 1
    if angles:
        raise ParseError("generic field boundary is uncertain")
    return pos


# Char literal (so `'"'` / `'{'` cannot desync the scanners). Lifetimes (`'a`)
# do not match and fall through harmlessly.
_CHAR_LITERAL = re.compile(r"'(\\.|[^'\\])'")

# Raw / byte string openers: r"…", r#"…"#, br"…"; b"…" is handled separately.
_RAW_STRING_OPEN = re.compile(r'(?:r|br)(#*)"')


class StripState:
    """Cross-line lexer state: strings and block comments span lines."""

    __slots__ = ("in_string", "raw_hashes", "block_depth")

    def __init__(self) -> None:
        self.in_string = False  # inside a normal "…" / b"…" string
        self.raw_hashes: int | None = None  # inside r"…" / r#"…"# (hash count)
        self.block_depth = 0  # nested /* … */ depth


def strip_line(line: str, state: StripState) -> str:
    """Blank out string-literal/comment content, preserving column positions."""
    out: list[str] = []
    i = 0
    n = len(line)
    while i < n:
        if state.block_depth > 0:
            if line.startswith("/*", i):
                state.block_depth += 1
                out.append("  ")
                i += 2
            elif line.startswith("*/", i):
                state.block_depth -= 1
                out.append("  ")
                i += 2
            else:
                out.append(" ")
                i += 1
            continue
        if state.raw_hashes is not None:
            closer = '"' + "#" * state.raw_hashes
            if line.startswith(closer, i):
                state.raw_hashes = None
                out.append(" " * len(closer))
                i += len(closer)
            else:
                out.append(" ")
                i += 1
            continue
        if state.in_string:
            if line[i] == "\\" and i + 1 < n:
                out.append("  ")
                i += 2
            else:
                if line[i] == '"':
                    state.in_string = False
                out.append(" ")
                i += 1
            continue
        # --- normal code ---
        if line.startswith("//", i):
            break  # line comment: drop the rest of the line
        if line.startswith("/*", i):
            state.block_depth = 1
            out.append("  ")
            i += 2
            continue
        raw = _RAW_STRING_OPEN.match(line, i)
        if raw:
            state.raw_hashes = len(raw.group(1))
            out.append(" " * (raw.end() - i))
            i = raw.end()
            continue
        if line[i] == '"' or line.startswith('b"', i):
            skip = 2 if line[i] == "b" else 1
            state.in_string = True
            out.append(" " * skip)
            i += skip
            continue
        if line[i] == "'":
            m = _CHAR_LITERAL.match(line, i)
            if m:
                out.append(" " * (m.end() - i))
                i = m.end()
                continue
        out.append(line[i])
        i += 1
    return "".join(out)


# Structural segmentation. `strip_line` blanks strings AND comments, so it
# cannot answer "did the code change?" -- a literal edit would read as blank on
# both sides. `lex_segments` keeps literal bytes and labels each run instead.

# Char literal including escapes (`'\''`, `'\u{2F}'`) and the `b'x'` byte form.
# Lifetimes (`'a`) do not match and fall through as ordinary code.
_CHAR_LITERAL_FULL = re.compile(
    r"b?'(?:\\(?:x[0-9A-Fa-f]{2}|u\{[0-9A-Fa-f_]+\}|.)|[^'\\\n])'"
)

# String openers, raw form first so `r#"` never degrades to `r` + `#"`.
_STRING_OPEN_FULL = re.compile(r'b?r(?P<hashes>#*)"|b?"')

# Only these can begin a literal or comment, so a code run skips the rest.
_SPECIAL_STARTS = frozenset('/"\'rb')

CODE = "code"
LITERAL = "literal"
COMMENT = "comment"
SPACE = "space"


def _scan_block_comment(line: str, start: int, state: StripState) -> int:
    i, n = start, len(line)
    while i < n and state.block_depth > 0:
        if line.startswith("/*", i):
            state.block_depth += 1
            i += 2
        elif line.startswith("*/", i):
            state.block_depth -= 1
            i += 2
        else:
            i += 1
    return i


def _scan_quoted_string(line: str, start: int, state: StripState) -> int:
    i, n = start, len(line)
    while i < n:
        if line[i] == "\\":
            i += 2
            continue
        if line[i] == '"':
            state.in_string = False
            return i + 1
        i += 1
    return n


def _scan_raw_string(line: str, start: int, state: StripState) -> int:
    closer = '"' + "#" * (state.raw_hashes or 0)
    end = line.find(closer, start)
    if end < 0:
        return len(line)
    state.raw_hashes = None
    return end + len(closer)


def lex_segments(line: str, state: StripState) -> list[tuple[str, str]]:
    """Split one line into labelled ``(kind, text)`` runs, literal-aware.

    Kinds are ``code``, ``literal`` (delimiters included), ``comment``
    (delimiters included) and ``space``. `state` carries the cross-line
    string/raw-string/block-comment position, so callers feed lines in order.
    Concatenating every ``text`` reproduces the line exactly.
    """

    segments: list[tuple[str, str]] = []
    i, n = 0, len(line)
    while i < n:
        if state.block_depth > 0:
            end = _scan_block_comment(line, i, state)
            segments.append((COMMENT, line[i:end]))
            i = end
            continue
        if state.raw_hashes is not None:
            end = _scan_raw_string(line, i, state)
            segments.append((LITERAL, line[i:end]))
            i = end
            continue
        if state.in_string:
            end = _scan_quoted_string(line, i, state)
            segments.append((LITERAL, line[i:end]))
            i = end
            continue
        if line.startswith("//", i):
            segments.append((COMMENT, line[i:]))
            i = n
            continue
        if line.startswith("/*", i):
            state.block_depth = 1
            end = _scan_block_comment(line, i + 2, state)
            segments.append((COMMENT, line[i:end]))
            i = end
            continue
        opener = _STRING_OPEN_FULL.match(line, i)
        if opener:
            if opener.group("hashes") is None:
                state.in_string = True
                end = _scan_quoted_string(line, opener.end(), state)
            else:
                state.raw_hashes = len(opener.group("hashes"))
                end = _scan_raw_string(line, opener.end(), state)
            segments.append((LITERAL, line[i:end]))
            i = end
            continue
        char_literal = _CHAR_LITERAL_FULL.match(line, i)
        if char_literal:
            segments.append((LITERAL, char_literal.group(0)))
            i = char_literal.end()
            continue
        if line[i].isspace():
            end = i
            while end < n and line[end].isspace():
                end += 1
            segments.append((SPACE, line[i:end]))
            i = end
            continue
        end = i + 1
        while end < n and not line[end].isspace():
            if line[end] in _SPECIAL_STARTS and (
                line.startswith("//", end)
                or line.startswith("/*", end)
                or _STRING_OPEN_FULL.match(line, end)
                or _CHAR_LITERAL_FULL.match(line, end)
            ):
                break
            end += 1
        segments.append((CODE, line[i:end]))
        i = end
    return segments


def blank_segments(text: str, *kind_sets: frozenset[str] | set[str]) -> tuple[str, ...]:
    """One copy of ``text`` per set of comment/literal kinds, those ``lex_segments`` runs blanked; offsets kept."""

    if any(kinds - {COMMENT, LITERAL} for kinds in kind_sets):
        raise ValueError("only comment and literal runs can be blanked")
    state = StripState()
    views: list[list[str]] = [[] for _ in kind_sets]
    for line in text.splitlines(keepends=True):
        if not (state.block_depth or state.in_string or state.raw_hashes is not None or _LEX_MARK.search(line)):
            for view in views:
                view.append(line)  # no comment or literal can start or continue here
            continue
        for kind, run in lex_segments(line, state):
            blank = re.sub(r"[^\n]", " ", run)
            for kinds, view in zip(kind_sets, views):
                view.append(blank if kind in kinds else run)
    return tuple("".join(view) for view in views)


def match_lines(pattern: re.Pattern[str], text: str) -> Iterator[tuple[re.Match[str], int]]:
    line, cursor = 1, 0
    for match in pattern.finditer(text):
        line += text.count("\n", cursor, match.start())
        cursor = match.start()
        yield match, line


# Every comment and literal opener contains one of these.
_LEX_MARK = re.compile(r"[/\"']")

# The older stripper keeps the b of byte chars and only recognizes single
# character escapes. Other line separators can also affect the two views.
_OTHER_LINE_BREAKS = r"[\v\f\x1c-\x1e\x85\u2028\u2029]"
_LEGACY_DIFFERENCE = re.compile(r"b'|'\\[xu]|" + _OTHER_LINE_BREAKS)
_NON_NEWLINE = re.compile(r"[^\n]")


@dataclass(frozen=True)
class RustSource:
    """Shared lexical views for the dormant census and its module resolver."""

    text: str
    active_views: tuple[str, str]
    code_lines: list[str]

    @classmethod
    def read(cls, path: Path) -> RustSource:
        text = path.read_text(encoding="utf-8")
        state = StripState()
        legacy_state = state
        structural_code = []
        comments_blanked = []
        code_lines = []
        for raw, line in zip(text.splitlines(keepends=True), text.splitlines()):
            # Keep a second state only while the older stripper can diverge.
            if legacy_state is not state or _LEGACY_DIFFERENCE.search(raw):
                if legacy_state is state:
                    legacy_state = StripState()
                    legacy_state.in_string = state.in_string
                    legacy_state.raw_hashes = state.raw_hashes
                    legacy_state.block_depth = state.block_depth
                legacy_code = strip_line(line, legacy_state).ljust(len(line))
            else:
                legacy_code = None
            if state.block_depth or state.in_string or state.raw_hashes is not None or _LEX_MARK.search(raw):
                code_runs = []
                comment_view_runs = []
                for kind, run in lex_segments(raw, state):
                    blank = _NON_NEWLINE.sub(" ", run) if kind in (COMMENT, LITERAL) else run
                    code_runs.append(blank)
                    comment_view_runs.append(blank if kind == COMMENT else run)
                structural_code.append("".join(code_runs))
                comments_blanked.append("".join(comment_view_runs))
            else:
                structural_code.append(raw)
                comments_blanked.append(raw)
            code_lines.append(structural_code[-1][:len(line)] if legacy_code is None else legacy_code)
            if legacy_state is not state and (
                legacy_state.in_string == state.in_string
                and legacy_state.raw_hashes == state.raw_hashes
                and legacy_state.block_depth == state.block_depth
            ):
                legacy_state = state
        return cls(text, ("".join(structural_code), "".join(comments_blanked)), code_lines)

    def cfg_code(self) -> str:
        # Composition checks split only on LF, unlike production line extraction.
        if re.search(_OTHER_LINE_BREAKS, self.text):
            state = StripState()
            return "\n".join(strip_line(line, state).ljust(len(line)) for line in self.text.split("\n"))
        return "\n".join(self.code_lines) + ("\n" if self.text.endswith("\n") else "")
