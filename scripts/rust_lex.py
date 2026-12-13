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
from bisect import bisect_left
from dataclasses import dataclass
from functools import lru_cache
from pathlib import Path
from typing import Iterator


class ParseError(ValueError):
    pass


TOKEN = re.compile(r"(?:r#)?[A-Za-z_]\w*|[0-9][A-Za-z0-9_]*|::|->|=>|[^\s]")


@dataclass(frozen=True)
class Token:
    value: str
    start: int
    line: int
    kind: str = "code"


def tokens(text):
    result, state, offset, line = [], StripState(), 0, 1
    for raw in text.splitlines(keepends=True):
        continued = state.in_string or state.raw_hashes is not None
        for kind, part in lex_segments(raw, state):
            if kind == "literal":
                if continued:
                    continued = False
                    old = result.pop()
                    result.append(Token(old.value + part, old.start, old.line, "literal"))
                else:
                    result.append(Token(part, offset, line, "literal"))
            elif kind == "code":
                result.extend(Token(m[0].removeprefix("r#"), offset + m.start(), line) for m in TOKEN.finditer(part))
            offset += len(part)
            line += part.count("\n")
    if state.in_string or state.raw_hashes is not None or state.block_depth:
        raise ParseError(f"unclosed Rust literal or comment at line {line}")
    return result


def pairs(ts):
    stack, result = [], {}
    for i, token in enumerate(ts):
        if token.kind == "literal":
            continue
        if token.value in {"(", "[", "{"}:
            stack.append(i)
        elif token.value in {")", "]", "}"}:
            if not stack or ts[stack[-1]].value != {")": "(", "]": "[", "}": "{"}[token.value]:
                raise ParseError(f"unbalanced Rust delimiter at line {token.line}")
            start = stack.pop()
            result[start] = i
    if stack:
        raise ParseError(f"unclosed Rust delimiter at line {ts[stack[-1]].line}")
    return result


_ESCAPE = re.compile(
    r"\\(?:x([0-9A-Fa-f]{2})|u\{([0-9A-Fa-f_]+)\}|\n\s*|(.))", re.S
)
_SIMPLE_ESCAPES = {"n": "\n", "r": "\r", "t": "\t", "0": "\0"}


def literal_content(token: str, *, strict: bool = False) -> str:
    if strict:
        token = token.replace("\r\n", "\n")
    raw = re.fullmatch(r'b?r(#*)"(.*)"\1', token, flags=re.S)
    if raw:
        if strict and (token.startswith("b") or '"' + raw.group(1) in raw.group(2)):
            raise ParseError("expected a Rust string literal")
        return raw.group(2)
    quoted = re.fullmatch(r"b?([\"'])(.*)\1", token, flags=re.S)
    if strict and not re.fullmatch(r'"(?:\\.|[^"\\])*"', token, flags=re.S):
        raise ParseError("expected a Rust string literal")
    body = quoted.group(2) if quoted else token

    def decode(match: re.Match[str]) -> str:
        hex_byte, unicode, simple = match.groups()
        if hex_byte:
            if strict and int(hex_byte, 16) > 127:
                raise ParseError("non-ASCII Rust hex escape")
            return chr(int(hex_byte, 16))
        if unicode is not None:
            digits = unicode.replace("_", "")
            if strict and (not digits or unicode.startswith("_") or len(digits) > 6
                           or 0xd800 <= int(digits, 16) <= 0xdfff or int(digits, 16) > 0x10ffff):
                raise ParseError("invalid Rust Unicode escape")
            if not digits or int(digits, 16) > 0x10FFFF:
                return "\0"
            return chr(int(digits, 16))
        if simple is None:
            return ""
        if strict and simple not in _SIMPLE_ESCAPES and simple not in {'"', "'", "\\"}:
            raise ParseError("invalid Rust escape")
        return _SIMPLE_ESCAPES.get(simple, simple)

    return _ESCAPE.sub(decode, body)


def type_arguments_end(values: list[str], opening: int) -> int:
    if values[opening:opening + 1] != ["<"]:
        raise ParseError("expected Rust type arguments")
    closing = {"(": ")", "[": "]", "{": "}"}
    stack = [">"]
    for i in range(opening + 1, len(values)):
        v = values[i]
        if v in closing:
            stack.append(closing[v])
        elif v == stack[-1]:
            stack.pop()
            if not stack:
                return i + 1
        elif v in {")", "]", "}"} or (stack[-1] == ">" and v in {";", "=>"}):
            break
        elif stack[-1] == ">" and v == "<":
            stack.append(">")
    raise ParseError(f"unclosed Rust type arguments at token {opening}")


@lru_cache(maxsize=1)
def _cfg_tokens(source):
    ts = tokens(source)
    matched = pairs(ts)
    starts = [t.start for t in ts]
    values = [("r#" if t.kind == CODE and source.startswith("r#", t.start) else "") + t.value for t in ts]
    return starts, values, matched, {end: begin for begin, end in matched.items()}


def _parent(values, reverse, index):
    while index:
        index -= 1
        if index in reverse:
            index = reverse[index]
        elif values[index] in {"(", "[", "{"}:
            return index
    return None


def _cfg_context(values, reverse, parent):
    if parent is None:
        return "block"
    if parent >= 2 and values[parent - 1] == "!" and values[parent - 2].removeprefix("r#").isidentifier():
        return "macro"
    if values[parent] == "[":
        return "expression"
    if parent >= 2 and values[parent - 1].removeprefix("r#").isidentifier() and values[parent - 2] in {"{", ",", "]"}:
        outer = _parent(values, reverse, parent)
        if outer is not None and values[outer] == "{" and _cfg_context(values, reverse, outer) == "enum":
            return "type"
    cursor = parent
    while cursor:
        cursor -= 1
        v = values[cursor]
        if v in {";", "{", "(", "[", "=>"} or v == "}" and values[cursor + 1] not in {">", ","}:
            break
        if cursor in reverse:
            cursor = reverse[cursor]
        elif v in {"struct", "union"}:
            return "type"
        elif v == "fn" and values[parent] == "(":
            args = cursor + 1 + values[cursor + 1].removeprefix("r#").isidentifier()
            if values[args] == "<":
                args = type_arguments_end(values, args)
            if args == parent:
                return "type"
        elif v in {"enum", "match"} and values[parent] == "{":
            return v
    return "expression" if values[parent] == "(" else "block"


def cfg_item_end(source: str, start: int) -> int:
    starts, values, matched, reverse = _cfg_tokens(source)
    first = bisect_left(starts, start)
    parent = _parent(values, reverse, first)
    stop = matched[parent] if parent is not None else len(values)
    context = _cfg_context(values, reverse, parent)
    i = first
    while values[i:i + 2] == ["#", "["]:
        i = matched[i + 1] + 1
    if i >= stop:
        raise ParseError(f"missing cfg target at offset {start}")

    def finish(end):
        if values[end:end + 1] in (["else"], ["=>"], ["?"], ["."]) and values[end:end + 2] != [".", "."]:
            raise ParseError(f"cfg range ends before continuation at offset {starts[end]}")
        for j in range(first, end):
            if values[j] == "#" and values[j:j + 10] == ["#", "[", "cfg", "(", "not", "(", "test", ")", ")", "]"]:
                raise ParseError(f"cfg range includes production cfg at offset {start}")
        return starts[end - 1] + len(values[end - 1])

    head = i
    if values[head] == "pub":
        head += 1
        if head in matched and values[head] == "(":
            head = matched[head] + 1
    if head >= stop:
        raise ParseError(f"missing cfg item at offset {start}")
    keyword = values[head]
    if context == "macro":
        if values[parent - 2].removeprefix("r#") != "thread_local" or keyword != "static":
            raise ParseError("cfg boundary in macro fragment")
        context = "block"
    if context == "block":
        while head < stop and values[head] in {"const", "async", "unsafe", "default", "extern"}:
            if values[head] == "extern":
                keyword = "extern"
            head += 1
            if head < stop and values[head].startswith('"'):
                head += 1
        if head < stop and values[head] in {"fn", "trait", "impl", "struct", "union", "enum", "mod", "macro_rules"}:
            keyword = values[head]
    item = context == "block" and keyword in {"fn", "impl", "struct", "enum", "union", "mod", "trait", "macro_rules", "extern"}
    semicolon = context == "block" and (keyword in {"let", "type", "use", "static"} or
                                        keyword == "const" and values[i + 1:i + 2] != ["{"])
    arm = context == "match"
    unit = i
    body = None if arm else i
    type_context = context == "type" or item or keyword == "type"
    typed = type_context
    while i < stop:
        v = values[i]
        prev = values[i - 1] if i else None
        if v == ";" or v == "," and not (item or semicolon):
            if body is None:
                raise ParseError(f"missing match arm arrow at offset {start}")
            return finish(i + 1)
        if v == "|" and not typed and body is not None and (i == body or prev in {"move", "async", "return", ":", "="}):
            i += 1
            while i < stop and values[i] != "|":
                i = type_arguments_end(values, i) if values[i] == "<" else matched.get(i, i) + 1
            if i == stop:
                raise ParseError(f"unclosed closure parameters at offset {start}")
            i += 1
            continue
        if v == "=>":
            if body is not None:
                raise ParseError(f"cfg range includes multiple match arms at offset {start}")
            body = i + 1
        if v == "<":
            if values[i + 1:i + 2] == ["="] and starts[i + 1] == starts[i] + 1:
                typed = False
                i += 2
                continue
            if typed or prev in {"::", ":", "=", "=>", "as", "return", "&", "*", "!"} or i in {unit, body}:
                i = type_arguments_end(values, i)
                continue
        if v in {"as", "->"} or (semicolon and v == ":" and values[i - 2:i - 1] != ["'"]):
            typed = True
        elif typed and not type_context:
            if v in {"=", "+", "-", "/", "%", ".", "?", "|", "^", ">", "=>"} or v[0].isdigit():
                typed = False
            elif v in {"&", "*"} and (
                prev in {">", ")", "]"} or prev is not None and prev not in {"as", "const", "mut"}
                and prev.removeprefix("r#").isidentifier() and values[i - 2:i - 1] != ["'"]
            ):
                typed = False
        if i not in matched:
            i += 1
            continue
        opening = i
        i = matched[opening] + 1
        if v != "{":
            continue
        if not type_context:
            typed = False
        if item:
            return finish(i)
        if semicolon or body is None or context in {"type", "enum", "expression"}:
            continue
        label = body + 3 if values[body] == "'" and values[body + 2:body + 3] == [":"] else body
        direct = opening == label or prev == "!" or values[label:opening] == ["unsafe"]
        if not direct and values[label] not in {"if", "while", "loop", "for", "match", "async", "const", "try"}:
            continue
        following = values[i] if i < stop else None
        if following == ",":
            return finish(i + 1)
        if arm and direct:
            return finish(i)
        if following in {"else", "?"} or following == "." and values[i + 1:i + 2] != ["."]:
            continue
        if not direct and (following in {"in", "="} or following == "{" and prev in {"if", "while", "match", "in", "="}):
            continue
        if arm and following in {"(", "[", "as", "+", "-", "*", "/", "%", "&", "|", "^", "!", ">", "<"}:
            continue
        return finish(i)
    if body is None or item or semicolon:
        raise ParseError(f"unterminated cfg target at offset {start}")
    return finish(stop)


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
    requested = set().union(*kind_sets)
    if requested - {COMMENT, LITERAL}:
        raise ValueError("only comment and literal runs can be blanked")
    state = StripState()
    views: list[list[str]] = [[] for _ in kind_sets]
    for line in text.splitlines(keepends=True):
        if not (state.block_depth or state.in_string or state.raw_hashes is not None or _LEX_MARK.search(line)):
            for view in views:
                view.append(line)  # no comment or literal can start or continue here
            continue
        for kind, run in lex_segments(line, state):
            blank = _NON_NEWLINE.sub(" ", run) if kind in requested else run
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
