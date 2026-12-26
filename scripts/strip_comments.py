#!/usr/bin/env python3
"""Find Rust and TypeScript comments that are not safety notes, license notices or consumed markers; strip the Rust ones."""

from __future__ import annotations

import argparse
from collections.abc import Iterator
from dataclasses import dataclass
from io import StringIO
import os
from pathlib import Path
import re
import subprocess
import sys

if __package__:
    from .generate_cli_reference import CLAP_DERIVES, ParseError, clap_doc_lines, poise_doc_lines
    from .rust_lex import COMMENT, StripState, lex_segments
else:
    from generate_cli_reference import CLAP_DERIVES, ParseError, clap_doc_lines, poise_doc_lines
    from rust_lex import COMMENT, StripState, lex_segments

REPO_ROOT = Path(__file__).resolve().parent.parent
MARKER_FILE = Path(__file__).with_name("comment_markers.txt")
LICENSE = re.compile(
    r"^[ \t]*(?://[!/]?|/\*[!*]?|\*)?[ \t]*"
    r"(?:@license[ \t]+\S|SPDX-License-Identifier:|SPDX-FileCopyrightText:|Copyright\b|"
    r"Licensed under\b|License[ \t]*:|MIT License,|All rights reserved\b|Ported from [^\r\n]+ \(MIT\):)",
    re.IGNORECASE | re.MULTILINE,
)
TS_EXPRESSION_WORDS = set("await case default delete do else in instanceof new return throw typeof void yield".split())
TS_REGEX = re.compile(r"(?P<value>/(?![*/])(?:\\.|\[(?:\\.|[^\]\\\n])*\]|[^/\\\[\n])+/\w*)")
TSX_OPEN = r"<[\w$.:-]*"
TSX_TAG = re.compile(r"(?P<push>(?!<(?:const\s|([\w$]+)\s*(?:[,=]|extends\b|>\s*\((?![\s\S]*</\2\s*>))))"
                     r"(?=<[\w$>])" + TSX_OPEN + ")")
TS_COMMENT = r"(?P<comment>//[^\r\n]*|/\*[\s\S]*?(?:\*/|\Z))|"
TS_STRING = r""""(?:\\[\s\S]|[^"\\\n])*"|'(?:\\[\s\S]|[^'\\\n])*'"""
TS_CODE = re.compile(
    TS_COMMENT + r"(?P<value>" + TS_STRING + r"|(?:\.\s*)?[\w$]+)|"
    r"(?P<skip>\s+|\+\+|--|!(?!=))|(?P<push>[{(`\[])|(?P<pop>[})\]])|(?P<operator>=>|[\s\S])")
TS_NESTED = {
    "`": re.compile(r"(?P<push>\$\{)|(?P<pop>`)|(?P<skip>(?:\\[\s\S]|\$(?!\{)|[^\\`$])+)"),
    "<": re.compile(TS_COMMENT + r"""(?P<push>[{<])|(?P<pop>/\s*>)|(?P<body>>)|(?P<skip>"[^"]*"|'[^']*'|[\s\S])"""),
    ">": re.compile(r"(?P<body></)|(?P<push>\{|" + TSX_OPEN + r")|(?P<skip>[^<{]+)"),
    "T": re.compile(TS_COMMENT + r"(?P<push>[<`])|(?P<pop>>)|(?P<skip>=>|" + TS_STRING + r"|[\s\S])"),
}


@dataclass(frozen=True)
class Comment:
    start: int
    end: int
    first_line: int
    last_line: int


def load_markers() -> list[tuple[re.Pattern[str], re.Pattern[str], str]]:
    return [
        (re.compile(path), re.compile(marker), context)
        for path, marker, context, _reader in (
            row.split("\t") for row in MARKER_FILE.read_text(encoding="utf-8").splitlines()
        )
    ]


def comments(text: str) -> Iterator[Comment]:
    state = StripState()
    offset = 0
    start, first = 0, 0
    for line, raw in enumerate(StringIO(text), 1):
        row_end = offset + len(raw)
        for kind, segment in lex_segments(raw, state):
            end = offset + len(segment)
            if kind == COMMENT:
                if not first:
                    start, first = offset, line
                if end < row_end or not state.block_depth:
                    yield Comment(start, end, first, line)
                    first = 0
            offset += len(segment)
    if first:
        raise ValueError(f"unterminated block comment at line {first}")


def ts_comments(text: str, jsx: bool) -> Iterator[Comment]:
    modes, expression, word, offset = [";"], True, ";", 0
    while modes and offset < len(text):
        token = expression and (TS_REGEX.match(text, offset) or jsx and TSX_TAG.match(text, offset))
        token = token or TS_NESTED.get(modes[-1], TS_CODE).match(text, offset)
        kind, value = token.lastgroup, token.group()
        if kind == "comment":
            yield Comment(*token.span(), *(text.count("\n", 0, edge) + 1 for edge in token.span()))
        elif kind == "push":
            if value[0] == "<":
                mode = "T" if modes[-1] in {"<", "T"} else "<"
            elif value == "(" and word in {"for", "if", "while", "with", "switch", "catch"}:
                mode = "for" if word == "for" else "control"
            elif value == "{" and (
                word in {";", ")", "):type", "=>", "do", "else", "try", "catch", "finally"}
                or word == ":" and modes[-1] == ";"
            ):
                mode = ";"
            else:
                mode = value[-1]
            modes.append(mode)
            expression, word = mode not in TS_NESTED, mode
        elif kind == "pop":
            expression = modes.pop() in {";", "control", "for"}
            word = ";" if expression else value
        elif kind == "body":
            modes[-1] = "T" if modes[-1] == ">" else ">"
        elif kind != "skip":
            expression = kind == "operator" or value in TS_EXPRESSION_WORDS
            if modes[-1] == "for":
                if value in {";", "=", "in"}:
                    modes[-1] = "control"
                elif value == "of" and word not in {"for", "const", "let", "var"}:
                    modes[-1], expression = "control", True
            if word == ")" and value == ":":
                word = "):"
            elif word == "):" and kind == "value":
                word = "):type"
            elif (word, value) != ("for", "await"):
                word = value
        offset = token.end()
    if len(modes) != 1:
        raise ValueError("unbalanced TypeScript nesting")


def blank_block_comments(text: str, spans: list[Comment]) -> str:
    parts = []
    cursor = 0
    for span in spans:
        if text.startswith("/*", span.start):
            parts.append(text[cursor:span.start])
            parts.append(re.sub(r"[^\r\n]", " ", text[span.start:span.end]))
            cursor = span.end
    parts.append(text[cursor:])
    return "".join(parts)


def runtime_doc_lines(text: str, path: str) -> dict[str, set[int]]:
    clap = any(derive in text for derive in CLAP_DERIVES)
    if "///" not in text or not (clap or "poise" in text):
        return {"clap": set(), "poise": set()}
    code = blank_block_comments(text, list(comments(text)))
    return {"clap": clap_doc_lines(code, path), "poise": poise_doc_lines(code)}


def removable_comments(text: str, path: str, markers) -> Iterator[Comment]:
    rules = [(marker, context) for scope, marker, context in markers if scope.fullmatch(path)]
    typescript = path.endswith((".ts", ".tsx"))
    docs = {"clap": set(), "poise": set()} if typescript else runtime_doc_lines(text, path)
    safety_line, safety_indent = 0, None
    for comment in ts_comments(text, path.endswith(".tsx")) if typescript else comments(text):
        value = text[comment.start:comment.end]
        line_start = text.rfind("\n", 0, comment.start) + 1
        prefix = text[line_start:comment.start]
        standalone = not prefix.strip() and value.startswith("//") and not value.startswith(("///", "//!"))
        continuation = standalone and comment.first_line == safety_line + 1 and prefix == safety_indent
        if not typescript and (value.startswith("// SAFETY:") or continuation):
            safety_line = comment.last_line
            safety_indent = prefix if standalone else None
            continue
        if LICENSE.search(value):
            continue
        contexts = {
            "": True,
            "clap": comment.first_line in docs["clap"],
            "poise": comment.first_line in docs["poise"],
            "port": any(port in prefix or port in value for port in ("8791", "8799")),
        }
        if not any(rule.match(value) and contexts[context] for rule, context in rules):
            yield comment


def comment_lines(text: str, removals: list[Comment]) -> Iterator[tuple[int, str]]:
    for comment in removals:
        for line, content in enumerate(StringIO(text[comment.start:comment.end]), comment.first_line):
            yield line, content.rstrip("\r\n")


def strip(text: str, removals: list[Comment]) -> str:
    pieces = []
    cursor = 0
    touched = set()
    for comment in removals:
        pieces.append(text[cursor:comment.start])
        pieces.append(re.sub(r"[^\r\n]", " ", text[comment.start:comment.end]))
        cursor = comment.end
        touched.update(range(comment.first_line, comment.last_line + 1))
    pieces.append(text[cursor:])
    return "".join(
        raw for number, raw in enumerate(StringIO("".join(pieces)), 1)
        if number not in touched or raw.strip()
    )


def rust_paths(paths: list[Path]) -> list[Path]:
    files = set()
    for path in paths:
        if path.is_dir():
            for directory, subdirs, names in os.walk(path):
                subdirs[:] = [name for name in subdirs if name not in {"target", ".git"}]
                for name in names:
                    source = Path(directory, name)
                    if source.suffix == ".rs" and not source.is_symlink():
                        files.add(source.resolve())
        elif path.suffix == ".rs" and path.is_file() and not path.is_symlink():
            files.add(path.resolve())
        else:
            raise ValueError(f"{path}: expected a Rust file or directory")
    return sorted(files)


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("paths", type=Path, nargs="+")
    parser.add_argument("--check", action="store_true", help="print removable comment lines and exit 1")
    args = parser.parse_args()
    found = False
    try:
        markers = load_markers()
        for path in rust_paths(args.paths):
            name = path.relative_to(REPO_ROOT).as_posix() if path.is_relative_to(REPO_ROOT) else path.as_posix()
            text = path.read_bytes().decode("utf-8")
            removals = list(removable_comments(text, name, markers))
            if not removals:
                continue
            found = True
            if args.check:
                lines = {line for line, _ in comment_lines(text, removals)}
                for line in sorted(lines):
                    print(f"{name}:{line}")
                continue
            formatted = subprocess.run(
                ["rustfmt", "--edition", "2024", "--config", "skip_children=true"],
                cwd=path.parent, input=strip(text, removals).encode("utf-8"),
                stdout=subprocess.PIPE, check=True,
            )
            path.write_bytes(formatted.stdout)
    except (OSError, ParseError, ValueError, subprocess.CalledProcessError) as error:
        print(f"ERROR: {error}", file=sys.stderr)
        return 2
    return int(args.check and found)


if __name__ == "__main__":
    raise SystemExit(main())
