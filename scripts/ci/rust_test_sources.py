#!/usr/bin/env python3
"""Rust test sources: which #[test] fns the crate roots reach, and on which platforms they compile.

  inventory  walk src/lib.rs through `mod`, `#[path]` and `include!`, keeping each test's cfg chain
  check      fail on test files no crate root reaches, missing module/include files and unreadable cfg
  compare    compare the source inventory for one platform with an unfiltered nextest list
  removed    per platform, tests a base checkout compiles that this tree no longer compiles, and tests
             runnable there that `#[ignore]` (plain or cfg_attr) now skips here; this tree must read
             cleanly, the base may lack mod/include! files as long as no test file becomes unreachable

A compiled list cannot see a test file that no `mod` connects, so the orphan check stays source based.
Nothing here runs cargo.
"""

import argparse
from bisect import bisect_right
from contextlib import suppress
from dataclasses import dataclass, field
from functools import cache
from hashlib import sha256
from itertools import starmap
import json
import marshal
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile
import time
import tomllib

TEST_ATTRS = {("test",), ("tokio", "test"), ("async_std", "test"), ("actix_rt", "test")}
# Rust `target_os` value per supported CI platform.
PLATFORMS = {"linux": "linux", "macos": "macos", "windows": "windows"}
RAW_STRING = re.compile(r'b?r(#{0,255})"')
CHAR_LITERAL = re.compile(r"'(?:\\u\{[0-9A-Fa-f_]{1,6}\}|\\x[0-9A-Fa-f]{2}|\\.|[^\\'\n])'")
QUOTED_END = re.compile(r'\\.|"', re.S)
IDENT = re.compile(r"[A-Za-z_][A-Za-z0-9_]*")
PLAIN_TOKEN = re.compile(r'(?!b?r#{0,255}"|b"|r#)[A-Za-z_][A-Za-z0-9_]*|[#!\[\]{}();=:]')
TRIVIA = re.compile(r"(?:\s+|//[^\n]*|[0-9&|+\-?@%^~`\\,*$<>.]+)+")
EXTENDED_TRIVIA = re.compile(r"(?:\s+|//[^\n]*|[0-9&|+\-?@%^~`\\]+)+")
WALK_TOKENS = {"#", "{", "}", ";", "fn", "mod", "include"}
# cfg_attr payload attributes that change which files compile or which fns are tests.
GATING_CFG_ATTR = {"path", "test", "cfg"}
MANIFEST_DIR_INCLUDE = ("concat", "!", "(", "env", "!", "(", "CARGO_MANIFEST_DIR", ")")
# adk-runtime's build.rs sets ADK_REPO_ROOT to the checkout root for sources shared from the root `src/`.
REPO_ROOT_INCLUDE = ("concat", "!", "(", "env", "!", "(", "ADK_REPO_ROOT", ")")
# Macros whose tokens are never compiled or run, so an attribute or call inside them gates nothing.
INERT_MACROS = {"stringify"}


@dataclass(frozen=True, slots=True)
class RustToken:
    value: str
    line: int
    kind: str = "punct"
    # Source offset of the token; metadata only, so it takes no part in equality.
    start: int = field(default=-1, compare=False)


@dataclass
class _SourceSnapshot:
    text: str

    def read_text(self, encoding):
        return self.text


_LEX_CODE = ("ci/rust_test_sources.py", "rust_lex.py")
_VIEW_CODE = (*_LEX_CODE, "generate_inventory_docs.py")
_PRODUCTION_CODE = (*_LEX_CODE, "rust_cfg.py", "rust_production.py")
_TOKEN_CODE = (*_PRODUCTION_CODE, "generate_inventory_docs.py")
SQL_CODE = (*_TOKEN_CODE, "rust_sql_inventory.py", "audit_maintainability/__init__.py",
            "audit_maintainability/common.py", "audit_maintainability/rust_accessor_scan.py")
_ANALYZERS = {
    b"tokens": _TOKEN_CODE,
    b"sql": SQL_CODE,
    b"text": (*_PRODUCTION_CODE, "check_config_snapshot_readers.py"),
    b"views": _VIEW_CODE,
    b"giant-base-modules": (*_VIEW_CODE, "rust_cfg.py", "giant_file_progress.py",
                            "audit_maintainability/checks/giant_files.py",
                            "audit_maintainability/checks/giant_file_ratchet.py"),
}


@cache
def _analysis_hash(kind):
    scripts = Path(__file__).resolve().parents[1]
    digest = sha256(sys.version.encode())
    for name in _ANALYZERS[kind]:
        digest.update(name.encode() + b"\0")
        digest.update(sha256((scripts / name).read_bytes()).digest())
    return digest.digest()


@cache
def _prune(directory, day):
    marker = directory / f".prune-{day}"
    try:
        marker.touch(exist_ok=False)
    except FileExistsError:
        return
    cutoff = time.time() - 86400
    deadline = time.monotonic() + 0.1
    with os.scandir(directory) as entries:
        for entry in entries:
            if not (entry.name.endswith(".marshal") or entry.name.startswith(".prune-")):
                continue
            with suppress(FileNotFoundError):
                if entry.is_file(follow_symlinks=False) and entry.stat(follow_symlinks=False).st_mtime < cutoff:
                    os.unlink(entry.path)
                    if time.monotonic() >= deadline:
                        marker.unlink(missing_ok=True)
                        return


def production_cache(repo, parent=None):
    if os.environ.get("GITHUB_ACTIONS") == "true":
        return None
    try:
        if parent is None:
            if not (repo / ".git").exists():
                return None
            git = subprocess.run(["git", "-C", str(repo), "rev-parse", "--path-format=absolute", "--git-common-dir"],
                                 capture_output=True, check=True, text=True)
            parent = Path(git.stdout.strip()) / "adk-module-layer-cache"
        directory = parent / "production"
        if parent.is_symlink() or directory.is_symlink():
            return None
        directory.mkdir(parents=True, exist_ok=True)
        _prune(directory, int(time.time() // 86400))
        return directory
    except (OSError, ValueError, subprocess.CalledProcessError):
        return None


def _source_text(data):
    return data.decode("utf-8").replace("\r\n", "\n").replace("\r", "\n")


def cached_analysis(cache, kind, path, repo, raw, compute, *, data=None, encode=None, decode=None):
    if cache is None or os.environ.get("GITHUB_ACTIONS") == "true":
        return compute()
    try:
        analyzer = _analysis_hash(kind)
    except (KeyError, OSError):
        return compute()
    if data is None:
        try:
            data = path.read_bytes()
            current = _source_text(data)
        except (OSError, UnicodeError):
            return compute()
        if current != raw:
            return compute()
    key = sha256(analyzer + kind + os.fsencode(path.relative_to(repo).as_posix()) + b"\0" + data).digest()
    entry = cache / (key.hex() + ".marshal")
    try:
        stored = entry.read_bytes()
        payload = stored[32:]
        if sha256(key + payload).digest() == stored[:32]:
            value = marshal.loads(payload)
            if time.time() - entry.stat().st_mtime > 3600:
                os.utime(entry, follow_symlinks=False)
            return decode(value) if decode else value
    except (OSError, ValueError, TypeError, EOFError):
        pass
    result = compute()
    payload = marshal.dumps(encode(result) if encode else result)
    try:
        temp = tempfile.NamedTemporaryFile(dir=cache, suffix=".marshal", delete=False)
        try:
            with temp:
                temp.write(sha256(key + payload).digest() + payload)
            os.replace(temp.name, entry)
        except OSError:
            Path(temp.name).unlink(missing_ok=True)
    except OSError:
        pass
    return result


def production_source(path, repo, cache, *, unreadable=None, production_text=None):
    data = path.read_bytes() if cache else None
    raw = _source_text(data) if data is not None else path.read_text("utf-8")

    def compute():
        source = _SourceSnapshot(raw)
        messages = []
        result = production_text(source) if production_text else production_tokens(
            source, raw=raw, unreadable=messages, diagnostic_path=path.relative_to(repo).as_posix())
        return result, messages

    def encode(value):
        result, messages = value
        return ([(t.value, t.line, t.kind, t.start) for t in result], messages) if result else value

    def decode(value):
        result, messages = value
        return (list(starmap(RustToken, result)), messages) if result else value

    result, messages = cached_analysis(cache, b"text" if production_text else b"tokens", path, repo, raw,
                                       compute, data=data, encode=None if production_text else encode,
                                       decode=None if production_text else decode)
    if unreadable is not None:
        unreadable.extend(messages)
    return raw, result


def quoted_end(text, start):
    return next((m.start() for m in QUOTED_END.finditer(text, start) if m[0] == '"'), len(text))


def rust_tokens(text, *, extended=False):
    """Tokenize the Rust subset needed for attributes, items, macros and brace scopes."""
    tokens, index, line, trivia_pattern = [], 0, 1, EXTENDED_TRIVIA if extended else TRIVIA
    while index < len(text):
        trivia = trivia_pattern.match(text, index)
        if trivia:
            line, index = line + trivia.group().count("\n"), trivia.end()
            continue
        char = text[index]
        plain = PLAIN_TOKEN.match(text, index)
        if plain:
            tokens.append(RustToken(plain.group(), line, "ident" if char == "_" or char.isalpha() else "punct", index))
            index = plain.end()
            continue
        if text.startswith("/*", index):
            depth, index = 1, index + 2
            while index < len(text) and depth:
                if text.startswith("/*", index):
                    depth, index = depth + 1, index + 2
                elif text.startswith("*/", index):
                    depth, index = depth - 1, index + 2
                else:
                    line += text[index] == "\n"
                    index += 1
            continue
        raw = RAW_STRING.match(text, index) if char in "br" else None
        if raw:
            marker = '"' + raw.group(1)
            start = raw.end()
            end = text.find(marker, start)
            end = len(text) if end < 0 else end
            tokens.append(RustToken(text[start:end], line, "string", index))
            line += text[start:end].count("\n")
            index = min(len(text), end + len(marker))
            continue
        if char == '"' or text.startswith('b"', index):
            start = index + (2 if char == "b" else 1)
            end = quoted_end(text, start)
            tokens.append(RustToken(text[start:end], line, "string", index))
            line += text.count("\n", start, end)
            index = end + 1
            continue
        if char == "'":
            literal = CHAR_LITERAL.match(text, index)
            if literal:
                index = literal.end()
                continue
        raw_ident = (IDENT.match(text, index + 2)
                     if extended and text.startswith("r#", index) else None)
        ident = raw_ident or IDENT.match(text, index)
        if ident:
            tokens.append(RustToken(ident.group(), line, "ident", index))
            index = ident.end()
            continue
        if extended and char in ",*$<>.'":
            tokens.append(RustToken(char, line, "punct", index))
        index += 1
    return tokens


def production_tokens(path, *, raw=None, unreadable=None, diagnostic_path=None, test_ranges=None):
    """Return production tokens, or None when a file-level test gate excludes the file."""
    try:
        from rust_production import _production_text, production_lines
        from rust_lex import StripState, cfg_item_end, strip_line
        from rust_cfg import find_test_only_cfg_attributes
        from generate_inventory_docs import scan_balanced
    except ModuleNotFoundError:
        from scripts.rust_production import _production_text, production_lines
        from scripts.rust_lex import StripState, cfg_item_end, strip_line
        from scripts.rust_cfg import find_test_only_cfg_attributes
        from scripts.generate_inventory_docs import scan_balanced
    raw = path.read_text("utf-8") if raw is None else raw
    tokens = rust_tokens(raw, extended=True)
    state = StripState()
    code = "".join(strip_line(line, state).ljust(len(line)) for line in raw.splitlines(keepends=True))
    matches = list(find_test_only_cfg_attributes(code, source=raw))
    gated = {match.start() for match in matches if not match.is_inner}
    inner = {match.start() for match in matches if match.is_inner}
    containers, braces = {}, []
    for token in tokens:
        if token.start in inner:
            if not braces:
                if test_ranges is not None:
                    test_ranges.append((0, len(raw)))
                return None
            containers[token.start] = braces[-1]
        if token.kind == "punct" and token.value == "{":
            braces.append(token.start)
        elif token.kind == "punct" and token.value == "}" and braces:
            braces.pop()
    for index, token in enumerate(tokens):
        span = attribute_span(tokens, index)
        if span is not None:
            attr = tokens[span[0] + 1:span[1] - 1]
            path_end = next((n for n, t in enumerate(attr) if t.value in ("(", "=")), len(attr))
            names = tuple(t.value for t in attr[:path_end] if t.kind == "ident")
            if names in TEST_ATTRS:
                gated.add(token.start)
    parameter_gates, parameter_ranges, same_line = set(), {}, {}
    if gated and "|" in code:
        list(production_lines(path, parameter_gates=parameter_gates, parameter_ranges=parameter_ranges))
    for match in matches:
        line = raw.count("\n", 0, match.attribute_end() - 1)
        same_line.setdefault(line, []).append(match.start())
    for starts in same_line.values():
        if len(starts) < 2:
            continue
        for start in starts:
            queried, ends = set(), {}
            list(production_lines(path, parameter_gates=queried, parameter_ranges=ends, gate_start=start))
            parameter_gates.discard(start)
            parameter_ranges.pop(start, None)
            parameter_gates.update(queried)
            parameter_ranges.update(ends)
    ranges, exact, handled_gates = [], True, set()
    for start in sorted(gated | inner):
        if ranges and start < ranges[-1][1]:
            continue
        try:
            if start in inner:
                _, end = scan_balanced(code, containers[start], "{", "}")
                end -= 1  # Keep the enclosing module's closing delimiter.
            else:
                if start in parameter_gates:
                    if start not in parameter_ranges:
                        raise ValueError("closure parameter boundary is uncertain")
                    ranges.append((start, parameter_ranges[start]))
                    handled_gates.add(start)
                    if unreadable is not None:
                        unreadable.append(f"{diagnostic_path if diagnostic_path is not None else path}:"
                                          f"{raw.count(chr(10), 0, start) + 1} uncertain test-only range: closure parameter boundary is uncertain")
                    continue
                end = cfg_item_end(raw, start)
        except ValueError as exc:
            exact = False
            if unreadable is not None:
                unreadable.append(f"{diagnostic_path if diagnostic_path is not None else path}:"
                                  f"{raw.count(chr(10), 0, start) + 1} uncertain test-only range: {exc}")
            continue
        if ranges and start <= ranges[-1][1]:
            ranges[-1] = (ranges[-1][0], max(ranges[-1][1], end))
        else:
            ranges.append((start, end))
    if test_ranges is not None:
        test_ranges.extend(ranges)
    range_starts = [start for start, _ in ranges]
    masked = _production_text(path, handled_gates=handled_gates).splitlines() if not exact else ()
    starts, offset = [], 0
    for line in raw.splitlines(keepends=True):
        starts.append(offset)
        offset += len(line)
    result = []
    for token in tokens:
        region = bisect_right(range_starts, token.start) - 1
        if region >= 0 and token.start < ranges[region][1]:
            continue
        column = token.start - starts[token.line - 1]
        line = masked[token.line - 1] if token.line <= len(masked) else ""
        if exact or token.kind == "string" or column < len(line) and not line[column].isspace():
            result.append(token)
    return result


def attribute_span(tokens, index):
    """(opening bracket, exclusive end) of a real `#[...]` or `#![...]` at index, else None."""
    if tokens[index].kind != "punct" or tokens[index].value != "#":
        return None
    bracket = index + 1
    if bracket < len(tokens) and tokens[bracket].value == "!" and tokens[bracket].kind == "punct":
        bracket += 1
    if bracket >= len(tokens) or tokens[bracket].value != "[" or tokens[bracket].kind != "punct":
        return None
    end, depth = bracket + 1, 1
    while end < len(tokens) and depth:
        if tokens[end].kind == "punct":
            depth += (tokens[end].value == "[") - (tokens[end].value == "]")
        end += 1
    return bracket, end


def _paren(token):
    """+1/-1 for a real parenthesis token; a string such as "(" is not one."""
    return token.kind == "punct" and (token.value == "(") - (token.value == ")")


def cfg_attr_payload(tokens):
    """Attribute names after the predicate of `(PRED, attr, ...)`, nested cfg_attr included; commas are not tokens."""
    values = [t.value for t in tokens]
    if len(values) < 3 or _paren(tokens[0]) != 1:
        return {"cfg"}
    i = 2
    if _paren(tokens[2]) == 1:
        depth, i = 1, 3
        while i < len(values) and depth:
            depth += _paren(tokens[i])
            i += 1
    elif values[2:3] == ["="]:
        i = 4
    names, depth, nested = set(), 0, None
    for n in range(i, len(values) - 1):
        if depth == 0 and tokens[n].kind == "ident":
            names.add(values[n])
            if values[n] == "cfg_attr":
                nested = n + 1
        depth += _paren(tokens[n])
        if nested is not None and depth == 0 and n >= nested:
            names |= cfg_attr_payload(tokens[nested:n + 1])
            nested = None
    return names


@dataclass
class Inventory:
    # Test ID -> every (site, cfg chain) that declares it; cfg-disjoint duplicates keep one entry each.
    tests: dict = field(default_factory=dict)
    reached: set = field(default_factory=set)
    file_cfgs: dict = field(default_factory=dict)
    # Reached file -> each chain's cfg source texts (`_cfg_text`); all test-only means the whole file is test code.
    file_cfg_texts: dict = field(default_factory=dict)
    # Reached file -> every module path its items live in; more than one means one file, several modules.
    modules: dict = field(default_factory=dict)
    module_dirs: dict = field(default_factory=dict)
    errors: list = field(default_factory=list)
    missing_files: list = field(default_factory=list)
    unreadable: list = field(default_factory=list)
    ignores: dict = field(default_factory=dict)
    # Test declaration site -> its outer attributes in order, as (kind, value) tokens.
    attrs: dict = field(default_factory=dict)
    # Production occurrences retain inherited cfgs, including mutually exclusive targets.
    sources: list = field(default_factory=list)
    logical_modules: set = field(default_factory=set)
    read_failures: list = field(default_factory=list)
    source_tokens: dict = field(default_factory=dict)
    source_texts: dict = field(default_factory=dict)


def _include_target(tokens, index, source, manifest_dir, repo_root):
    """Path an `include!(...)` at tokens[index] names, None for a non-literal form."""
    args = [t for t in tokens[index + 3:index + 5 + len(MANIFEST_DIR_INCLUDE)]
            if t.kind != "punct" or t.value != ","][:len(MANIFEST_DIR_INCLUDE) + 1]
    if tokens[index + 3].kind == "string":
        return source.parent / tokens[index + 3].value
    prefix = tuple(t.value for t in args[:-1])
    if args[-1].kind == "string" and prefix in (MANIFEST_DIR_INCLUDE, REPO_ROOT_INCLUDE):
        return (manifest_dir if prefix == MANIFEST_DIR_INCLUDE else repo_root) / args[-1].value.lstrip("/")
    return None


def module_directory(source, *, explicit_path=False, crate_root=False):
    """Directory for child modules, retaining how the source file was loaded."""
    owns_dir = crate_root or explicit_path or source.name == "mod.rs"
    return source.parent if owns_dir else source.parent / source.stem


def walk(root, repo_root, inventory=None, *, production=False, manifest_dir=None, read=None, cache_parent=None):
    """Add every test the crate root reaches to the inventory, following mod, #[path] and include!."""
    root, repo_root = root.resolve(), repo_root.resolve()
    cache = production_cache(repo_root, cache_parent) if production else None
    inv = inventory if inventory is not None else Inventory()
    if manifest_dir is None:
        manifest_dir = next((directory for directory in root.parents
                             if directory.is_relative_to(repo_root) and (directory / "Cargo.toml").is_file()), repo_root)
    # (file, module names, children directory, directory its own #[path] resolves against, cfg chain, its source texts)
    queue = [(root, (), module_directory(root, crate_root=True), root.parent, (), ())]
    seen = set()
    while queue:
        source, outer, base_dir, path_dir, file_cfgs, file_texts = queue.pop()
        resolved = source.resolve()
        identity = (resolved, outer, file_cfgs, file_texts)
        if identity in seen:
            continue
        seen.add(identity)
        if production and any(_cfg_requires_test_text(cfg) for cfg in file_texts):
            continue
        if production and not resolved.is_relative_to(repo_root):
            inv.errors.append(f"{source}: source is outside repository root")
            continue
        if not source.is_file():
            if production:
                inv.read_failures.append(f"{source}: source is missing or not a file")
            continue
        inv.reached.add(resolved)
        inv.file_cfgs.setdefault(resolved, set()).add(file_cfgs)
        inv.file_cfg_texts.setdefault(resolved, set()).add(file_texts)
        inv.modules.setdefault(resolved, set()).add(outer)
        inv.module_dirs.setdefault(resolved, set()).add(base_dir)
        try:
            if production:
                if resolved not in inv.source_tokens:
                    inv.source_texts[resolved], inv.source_tokens[resolved] = production_source(
                        source, repo_root, cache, unreadable=inv.unreadable)
                text, tokens = inv.source_texts[resolved], inv.source_tokens[resolved]
            else:
                text = source.read_text("utf-8") if read is None else read(resolved)
                tokens = rust_tokens(text)
        except (OSError, UnicodeError) as exc:
            if not production:
                raise
            inv.read_failures.append(f"{source}: {type(exc).__name__}: {exc}")
            continue
        if production and tokens is None:
            continue
        if production:
            inv.sources.append((resolved, outer, file_cfgs))
            inv.logical_modules.add(outer)
        rel = resolved.relative_to(repo_root) if resolved.is_relative_to(repo_root) else source.relative_to(repo_root)
        scopes, cfg_stack = [], [(0, file_cfgs, file_texts)]
        depth, pending_path, pending_test, pending_cfgs, pending_ignore, pending_attrs = 0, None, False, (), (), ()
        pending_texts = ()
        index = 0
        while index < len(tokens):
            token = tokens[index]
            if token.value not in WALK_TOKENS or token.kind == "string":
                index += 1
                continue
            names = outer + tuple(s[1] for s in scopes)
            directory = scopes[-1][2] if scopes else base_dir
            redirect_dir = scopes[-1][2] if scopes else path_dir
            cfgs, texts = cfg_stack[-1][1], cfg_stack[-1][2]
            site = f"{rel}:{token.line}"
            span = attribute_span(tokens, index)
            if span is not None:
                bracket, end = span
                attr = tokens[bracket + 1:end - 1]
                path_end = next((n for n, item in enumerate(attr) if item.value in ("(", "=", "]")), len(attr))
                attr_path = tuple(item.value for item in attr[:path_end] if item.kind == "ident")
                outer_attr = bracket == index + 1
                pending_test = pending_test or attr_path in TEST_ATTRS
                if outer_attr:
                    pending_attrs += (tuple((item.kind, item.value) for item in attr),)
                if attr_path == ("path",) and outer_attr:
                    pending_path = next((item.value for item in attr if item.kind == "string"), pending_path)
                elif attr_path == ("cfg",):
                    predicate = tuple(item.value for item in attr[path_end:])
                    cfg_text = _cfg_text(text, attr[path_end:])
                    if outer_attr:
                        pending_cfgs += (predicate,)
                        pending_texts += (cfg_text,)
                    else:
                        cfg_stack[-1] = (cfg_stack[-1][0], cfg_stack[-1][1] + (predicate,), cfg_stack[-1][2] + (cfg_text,))
                elif attr_path == ("ignore",) and outer_attr:
                    pending_ignore += ((),)
                elif attr_path == ("cfg_attr",) and GATING_CFG_ATTR & cfg_attr_payload(attr[path_end:]):
                    inv.unreadable.append(f"{site} cfg_attr can change compilation or test status")
                elif attr_path == ("cfg_attr",) and "ignore" in cfg_attr_payload(attr[path_end:]):
                    predicate = _cfg_attr_predicate(attr[path_end:])
                    if predicate is None:
                        inv.unreadable.append(f"{site} cfg_attr ignore with an unreadable predicate")
                    else:
                        pending_ignore += (predicate,)
                index = end
                continue
            if token.kind == "ident" and token.value == "fn" and index + 1 < len(tokens):
                if pending_test and tokens[index + 1].kind == "ident":
                    test_id = "::".join(names + (tokens[index + 1].value,))
                    inv.tests.setdefault(test_id, []).append((site, cfgs + pending_cfgs))
                    if pending_ignore:
                        inv.ignores[site] = pending_ignore
                    inv.attrs[site] = pending_attrs
                pending_path, pending_test, pending_cfgs, pending_ignore, pending_attrs = None, False, (), (), ()
                pending_texts = ()
            elif token.kind == "ident" and token.value == "mod" and index + 2 < len(tokens) \
                    and tokens[index + 1].kind == "ident":
                name = tokens[index + 1].value
                cursor = index + 2
                while cursor < len(tokens) and tokens[cursor].value not in (";", "{"):
                    cursor += 1
                if cursor < len(tokens) and tokens[cursor].value == "{":
                    depth += 1
                    scopes.append((depth, name, redirect_dir / pending_path if pending_path else directory / name))
                    cfg_stack.append((depth, cfgs + pending_cfgs, texts + pending_texts))
                    if production:
                        inv.logical_modules.add(names + (name,))
                    index = cursor + 1
                    pending_path, pending_test, pending_cfgs, pending_attrs, pending_texts = None, False, (), (), ()
                    continue
                if cursor < len(tokens):
                    candidates = ((redirect_dir / pending_path,) if pending_path
                                  else (directory / f"{name}.rs", directory / name / "mod.rs"))
                    child = next((c for c in candidates if c.is_file()), None)
                    if child is None:
                        inv.errors.append(f"{site} mod {name}: no file at "
                                          f"{', '.join(str(c.relative_to(repo_root)) if c.is_relative_to(repo_root) else str(c) for c in candidates)}")
                        inv.missing_files.append(inv.errors[-1])
                    else:
                        queue.append((child, names + (name,), module_directory(child, explicit_path=pending_path is not None),
                                      child.parent, cfgs + pending_cfgs, texts + pending_texts))
                    pending_path, pending_test, pending_cfgs, pending_texts = None, False, (), ()
            elif token.kind == "ident" and token.value == "include" and index + 3 < len(tokens) \
                    and tokens[index + 1].value == "!" and tokens[index + 2].value == "(":
                target = _include_target(tokens, index, source, manifest_dir, repo_root)
                if target is None:
                    inv.unreadable.append(f"{site} include! with a non-literal path")
                elif not target.is_file():
                    inv.errors.append(f"{site} include! names missing file {target}")
                    inv.missing_files.append(inv.errors[-1])
                else:
                    queue.append((target, names, target.parent, target.parent, cfgs + pending_cfgs, texts + pending_texts))
            if token.kind == "punct" and token.value == "{":
                depth += 1
                if pending_cfgs:
                    cfg_stack.append((depth, cfgs + pending_cfgs, texts + pending_texts))
                pending_cfgs, pending_attrs, pending_texts = (), (), ()
            elif token.kind == "punct" and token.value == "}":
                depth, pending_cfgs, pending_attrs, pending_texts = depth - 1, (), (), ()
                while scopes and scopes[-1][0] > depth:
                    scopes.pop()
                while len(cfg_stack) > 1 and cfg_stack[-1][0] > depth:
                    cfg_stack.pop()
            elif token.kind == "punct" and token.value == ";":
                pending_path, pending_test, pending_cfgs, pending_ignore, pending_attrs = None, False, (), (), ()
                pending_texts = ()
            index += 1
    return inv


def _cfg_attr_predicate(tokens):
    """`(PRED)` of `cfg_attr(PRED, ignore)` in cfg_holds form; None for a nested cfg_attr."""
    values = [t.value for t in tokens]
    if len(values) < 4 or _paren(tokens[0]) != 1 or "cfg_attr" in values[2:]:
        return None
    end = 2
    if _paren(tokens[2]) == 1:
        depth, end = 1, 3
        while end < len(values) and depth:
            depth += _paren(tokens[end])
            end += 1
    elif values[2] == "=":
        end = 4
    return ("(", *values[1:end], ")")


def workspace_packages(repo_root, cargo=None):
    """Explicit workspace member manifests, with the root package first."""
    manifest = repo_root / "Cargo.toml"
    if not manifest.is_file():
        return [(manifest, {})]
    cargo = tomllib.loads(manifest.read_text("utf-8")) if cargo is None else cargo
    workspace = cargo.get("workspace", {})
    excluded = {path.resolve() for pattern in workspace.get("exclude", []) for path in repo_root.glob(pattern)}
    members = set()
    for pattern in workspace.get("members", []):
        if pattern == ".":
            continue
        paths = list(repo_root.glob(pattern))
        if not paths:
            raise ValueError(f"workspace member not found: {pattern}")
        members.update(path.resolve() for path in paths)
    packages = [(manifest, cargo)] if "package" in cargo else []
    for member in sorted(members - excluded - {repo_root.resolve()}):
        path = member / "Cargo.toml"
        packages.append((path, tomllib.loads(path.read_text("utf-8"))))
    return packages


def workspace_lib_roots(repo_root, packages=None):
    repo_root = repo_root.resolve()
    libraries = {}
    for manifest, cargo in workspace_packages(repo_root) if packages is None else packages:
        root = (manifest.parent / cargo.get("lib", {}).get("path", "src/lib.rs")).resolve()
        if "lib" in cargo and not root.is_file():
            raise ValueError(f"library root not found: {root.relative_to(repo_root)}")
        if root.is_file():
            binary = cargo.get("package", {}).get("name", "agentdesk")
            if binary in libraries:
                raise ValueError(f"duplicate library package: {binary}")
            libraries[binary] = (manifest, root)
    return libraries


def crate_roots(repo_root, packages=None, libraries=None):
    packages = workspace_packages(repo_root) if packages is None else packages
    libraries = workspace_lib_roots(repo_root, packages) if libraries is None else libraries
    roots = [root for _, root in libraries.values()]
    for manifest, _ in packages:
        src = manifest.parent / "src"
        roots.extend((src / "main.rs", *sorted((src / "bin").glob("*.rs")),
                      *sorted((src / "bin").glob("*/main.rs"))))
    return [r for r in roots if r.is_file()]


def has_test_attr(path):
    tokens = rust_tokens(path.read_text("utf-8"))
    for index in range(len(tokens)):
        span = attribute_span(tokens, index)
        if span is not None:
            attr = tokens[span[0] + 1:span[1] - 1]
            path_end = next((n for n, item in enumerate(attr) if item.value in ("(", "=", "]")), len(attr))
            attr_path = tuple(item.value for item in attr[:path_end] if item.kind == "ident")
            if attr_path in TEST_ATTRS or attr_path == ("cfg_attr",) and "test" in cfg_attr_payload(attr[path_end:]):
                return True
    return False


def lib_inventory(repo_root, packages=None, libraries=None):
    packages = workspace_packages(repo_root.resolve()) if packages is None else packages
    libraries = workspace_lib_roots(repo_root, packages) if libraries is None else libraries
    manifests = {root: manifest.parent for manifest, root in libraries.values()}
    root = next(iter(manifests), repo_root / "src/lib.rs")
    lib = walk(root, repo_root, manifest_dir=manifests.get(root))
    reached = Inventory(reached=set(lib.reached))
    for other in crate_roots(repo_root, packages, libraries):
        if other != root:
            walk(other, repo_root, reached, manifest_dir=manifests.get(other))
    lib.reached = reached.reached
    for current, extra in ((lib.file_cfgs, reached.file_cfgs), (lib.file_cfg_texts, reached.file_cfg_texts),
                           (lib.module_dirs, reached.module_dirs)):
        for path, values in extra.items():
            current.setdefault(path, set()).update(values)
    lib.errors += [e for e in reached.errors if e not in lib.errors]
    lib.missing_files += [e for e in reached.missing_files if e not in lib.missing_files]
    lib.unreadable += [u for u in reached.unreadable if u not in lib.unreadable]
    return lib


def lib_tests_by_binary(repo_root):
    packages = workspace_packages(repo_root.resolve())
    libraries = workspace_lib_roots(repo_root, packages)
    return {binary: (manifest.parent, lib_inventory(repo_root, packages, libraries) if index == 0 else
                     walk(root, repo_root, manifest_dir=manifest.parent))
            for index, (binary, (manifest, root)) in enumerate(libraries.items())}


def orphans(repo_root, inventory):
    """Test-bearing files under src/ that no crate root reaches through mod, #[path] or include!."""
    return sorted(str(p.relative_to(repo_root)) for p in (repo_root / "src").rglob("*.rs")
                  if p.resolve() not in inventory.reached and has_test_attr(p))


def cfg_holds(predicate, target_os, features):
    """Evaluate one `cfg(...)` token tuple for a `cargo test --lib` build; None when unknown."""
    tokens = list(predicate)
    if len(tokens) < 3 or tokens[0] != "(" or tokens[-1] != ")":
        return None
    facts = {"target_os": target_os, "target_family": "windows" if target_os == "windows" else "unix"}
    flags = {"test": True, "debug_assertions": True, "unix": target_os != "windows",
             "windows": target_os == "windows"}

    def parse(i):
        word = tokens[i]
        if word in ("all", "any", "not") and tokens[i + 1] == "(":
            values, i = [], i + 2
            while tokens[i] != ")":
                value, i = parse(i)
                values.append(value)
            if word == "not":
                return (None if len(values) != 1 or values[0] is None else not values[0]), i + 1
            decided = word == "any"
            if decided in values:
                return decided, i + 1
            return (None if None in values else not decided), i + 1
        if tokens[i + 1] == "=":
            key, value = word, tokens[i + 2]
            if key == "feature":
                return value in features, i + 3
            return (facts[key] == value if key in facts else None), i + 3
        return flags.get(word), i + 1

    try:
        value, end = parse(1)
    except (IndexError, KeyError):
        return None
    return value if end == len(tokens) - 1 else None


def default_features(repo_root):
    """Features a plain `cargo test --lib` enables: `default` and what it names, transitively."""
    table = tomllib.loads((repo_root / "Cargo.toml").read_text("utf-8")).get("features", {})
    enabled, pending = set(), ["default"]
    while pending:
        name = pending.pop()
        if name in enabled:
            continue
        enabled.add(name)
        pending += [item for item in table.get(name, []) if "/" not in item and not item.startswith("dep:")]
    return frozenset(enabled - {"default"})


def platform_split(inventory, target_os, features):
    """(compiled, not compiled, unknown) test IDs for one platform; any declaration whose chain holds counts."""
    compiled, excluded, unknown = set(), set(), {}
    for test_id, declarations in inventory.tests.items():
        verdicts = [[cfg_holds(p, target_os, features) for p in chain] for _, chain in declarations]
        if any(all(v is True for v in chain) for chain in verdicts):
            compiled.add(test_id)
        elif all(False in chain for chain in verdicts):
            excluded.add(test_id)
        else:
            unknown[test_id] = [site for site, _ in declarations]
    return compiled, excluded, unknown


def compiled_lib_tests(repo_root, platform="linux", package=None):
    """Lib test IDs `cargo test --lib` (or `-p package`) compiles on one platform, read from the sources alone."""
    manifest_dir, root = repo_root, repo_root / "src/lib.rs"
    if package is not None:
        manifest, root = workspace_lib_roots(repo_root)[package]
        manifest_dir = manifest.parent
    inventory = walk(root, repo_root, manifest_dir=manifest_dir)
    return platform_split(inventory, PLATFORMS[platform], default_features(manifest_dir))[0]


def listed_lib_cases(path):
    """Library binary ID -> all its cases in an unfiltered nextest list."""
    doc = json.loads(Path(path).read_text())
    suites = doc.get("rust-suites") if isinstance(doc, dict) else None
    if not isinstance(suites, dict):
        raise ValueError("nextest list has no rust-suites object")
    libs = {}
    for suite in suites.values():
        if not isinstance(suite, dict) or suite.get("kind") != "lib":
            continue
        binary, tests = suite.get("binary-id"), suite.get("testcases")
        if (not isinstance(binary, str) or not binary or binary in libs or
                suite.get("status", "listed") != "listed" or not isinstance(tests, dict) or
                any(not isinstance(case, dict) or not isinstance(case.get("ignored"), bool)
                    for case in tests.values())):
            raise ValueError(f"invalid lib suite in nextest list: {binary!r}")
        libs[binary] = tests
    if not any(libs.values()):
        raise ValueError("nextest list contains no lib tests")
    return libs


def compare(inventory, listed, target_os, features, listed_ignored=frozenset()):
    compiled, _, unknown = platform_split(inventory, target_os, features)
    ignored = {t for t in compiled & listed if _source_ignored(inventory, t, target_os, features)}
    return {"static_only": sorted(compiled - listed), "cargo_only": sorted(listed - set(inventory.tests)),
            "unknown_cfg": sorted(set(unknown) - listed),
            "ignore_mismatch": sorted(ignored ^ (listed_ignored & compiled))}


def _source_ignored(inv, test_id, target_os, features):
    states = [_ignored_on(inv.ignores.get(site, ()), target_os, features) for site, chain in inv.tests[test_id]
              if all(cfg_holds(p, target_os, features) is True for p in chain)]
    return bool(states) and all(s is not False for s in states)


def platform_tests(repo_root, allow_missing_files=False):
    """{platform: (compiled, ignored) test IDs} for one tree; anything unreadable fails, since it cannot prove a loss.

    allow_missing_files also reads a tree whose only errors are absent mod/include! files, unless a test file
    under src/ is then unreachable: its tests would silently drop out of the comparison."""
    libraries = lib_tests_by_binary(repo_root)
    if not libraries:
        raise ValueError(f"{repo_root}: no library sources")
    found = {platform: (set(), set()) for platform in PLATFORMS}
    missing = set()
    for binary, (manifest_dir, inv) in libraries.items():
        features = default_features(manifest_dir)
        if inv.unreadable:
            raise ValueError(f"{repo_root}: unreadable attributes ({inv.unreadable[0]}); run `check` there")
        if allow_missing_files and inv.missing_files:
            stranded = orphans(repo_root, inv)
            if stranded:
                raise ValueError(f"{repo_root}: missing modules leave test sources unreachable: {stranded[0]}")
            missing.update(inv.missing_files)
        other = set(inv.errors) - missing
        for platform, target_os in PLATFORMS.items():
            compiled, _, unknown = platform_split(inv, target_os, features)
            if unknown or other:
                raise ValueError(f"{repo_root}: cfg unknown or sources missing on {platform}; run `check` there")
            found[platform][0].update((binary, name) for name in compiled)
            for name in compiled:
                states = [_ignored_on(inv.ignores.get(site, ()), target_os, features)
                          for site, chain in inv.tests[name]
                          if all(cfg_holds(p, target_os, features) is True for p in chain)]
                if None in states:
                    raise ValueError(f"{repo_root}: cfg_attr ignore of {name} is unknown on {platform}")
                if all(states):
                    found[platform][1].add((binary, name))
    return found, sorted(missing), libraries


TEST_SUPPORT_FORMS = (("any", "(", "test", "feature", "=", "test-support", ")"),
                      ("any", "(", "feature", "=", "test-support", "test", ")"))


def canonical_cfg(predicate):
    """A cfg token tuple with each `any(test, feature = "test-support")` read as `test`.

    Declaration keys compare lib test builds, where `test` holds, so both spellings compile the test alike."""
    out, i = [], 0
    while i < len(predicate):
        if tuple(predicate[i:i + 7]) in TEST_SUPPORT_FORMS:
            out.append("test")
            i += 7
            continue
        out.append(predicate[i])
        i += 1
    return tuple(out)


def _source_losses(base_root, head_root, base, head, base_libs, head_libs):
    if __package__:
        from .rust_test_relocations import relocation_moves
    else:
        from rust_test_relocations import relocation_moves
    moves = relocation_moves(base_root, head_root, base_libs, head_libs, PLATFORMS.values(), default_features, cfg_holds, canonical_cfg)
    by_binary = {key: {} for key in ("removed", "runnable_to_ignored", "present_tests")}
    relocated = {}
    for platform in PLATFORMS:
        old, old_ignored = base[platform]
        new, new_ignored = head[platform]
        removed, added = old - new, new - old
        relocated[platform] = sorted((a, b) for a, (b, _) in moves.items() if a in removed and b in added
                                     and (a in old_ignored) == (b in new_ignored))
        by_binary["removed"][platform] = sorted(removed)
        by_binary["runnable_to_ignored"][platform] = sorted((old - old_ignored) & new_ignored)
        by_binary["present_tests"][platform] = sorted(old | new)
    # The source-only prepush checker also consumes the original bare-name projection.
    legacy = {key: {platform: sorted({name for _, name in ids}) for platform, ids in rows.items()}
              for key, rows in by_binary.items()}
    for platform, pairs in relocated.items():
        moved = {origin for origin, _ in pairs}
        legacy["removed"][platform] = sorted({name for binary, name in by_binary["removed"][platform]
                                              if (binary, name) not in moved})
    accepted = sorted({pair for pairs in relocated.values() for pair in pairs})
    keys = [{"from": a, "to": b, "key": moves[a][1]} for a, b in accepted]
    return {**legacy, "by_binary": by_binary, "relocated": relocated, "relocation_keys": keys}


def _ignored_on(conditions, target_os, features):
    verdicts = [True if not c else cfg_holds(c, target_os, features) for c in conditions]
    return True if True in verdicts else (None if None in verdicts else False)


def _rust_cfg():
    try:
        import rust_cfg
    except ModuleNotFoundError:
        sys.path.append(str(Path(__file__).resolve().parents[1]))
        import rust_cfg
    return rust_cfg


def _cfg_requires_test_text(expression, strict=False):
    return _rust_cfg().cfg_requires_test(expression, strict=strict)


def _cfg_text(text, predicate):
    """Source text inside one `cfg(...)` attribute's parentheses, so a verdict sees its literals as written."""
    if len(predicate) < 2 or predicate[0].value != "(" or predicate[-1].value != ")":
        return ""
    return text[predicate[0].start + 1:predicate[-1].start]


def check_findings(repo_root):
    libraries = lib_tests_by_binary(repo_root)
    inv = next(iter(libraries.values()))[1] if libraries else lib_inventory(repo_root)
    found = [f"orphan test file: {path}" for path in orphans(repo_root, inv)]
    found += [f"missing source: {e}" for e in inv.errors]
    found += [f"unreadable: {u}" for u in inv.unreadable]
    for manifest_dir, inventory in libraries.values():
        features = default_features(manifest_dir)
        for platform, target_os in PLATFORMS.items():
            _, _, unknown = platform_split(inventory, target_os, features)
            found += [f"cfg unknown on {platform}: {t} ({', '.join(s)})" for t, s in sorted(unknown.items())]
    return sum(len(inventory.tests) for _, inventory in libraries.values()), found


def compare_libraries(libraries, listed, platform):
    if set(libraries) != set(listed):
        raise ValueError(f"lib suite selection mismatch: source={sorted(libraries)}, nextest={sorted(listed)}")
    result = {field: [] for field in ("static_only", "cargo_only", "unknown_cfg", "ignore_mismatch")}
    for binary, (manifest_dir, inventory) in libraries.items():
        cases = listed[binary]
        ignored = {name for name, case in cases.items() if case["ignored"]}
        diff = compare(inventory, set(cases), PLATFORMS[platform], default_features(manifest_dir), ignored)
        for field, names in diff.items():
            result[field].extend(names if len(libraries) == 1 else ((binary, name) for name in names))
    return result


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--repo-root", type=Path, default=Path(__file__).resolve().parents[2])
    sub = parser.add_subparsers(dest="command", required=True)
    i = sub.add_parser("inventory")
    i.add_argument("--platform", choices=sorted(PLATFORMS), help="only tests compiled there")
    i.add_argument("--json-out", required=True)
    sub.add_parser("check")
    c = sub.add_parser("compare")
    c.add_argument("--platform", choices=sorted(PLATFORMS), required=True)
    c.add_argument("--list", required=True, help="unfiltered `cargo nextest list --message-format json`")
    c.add_argument("--json-out", required=True)
    r = sub.add_parser("removed")
    r.add_argument("--base-root", type=Path, required=True, help="checkout of the comparison base")
    r.add_argument("--json-out", required=True)
    args = parser.parse_args(argv)
    root = args.repo_root.resolve()
    if args.command == "removed":
        # Head first and strict: only the base may lack files, and only mod/include! targets.
        try:
            head, _, head_libs = platform_tests(root)
        except (OSError, ValueError) as exc:
            print(f"ERROR head sources: {exc}", file=sys.stderr)
            return 1
        try:
            base_root = args.base_root.resolve()
            base, missing, base_libs = platform_tests(base_root, allow_missing_files=True)
        except (OSError, ValueError) as exc:
            print(f"ERROR base sources: {exc}", file=sys.stderr)
            return 1
        lost = _source_losses(base_root, root, base, head, base_libs, head_libs)
        lost.update(base_linux=sorted(base["linux"][0]), base_linux_ignored=sorted(base["linux"][1]))
        if missing:
            lost["base_missing_files"] = missing
        Path(args.json_out).write_text(json.dumps(lost, indent=1, sort_keys=True) + "\n")
        print(" · ".join(f"{p} -{len(lost['removed'][p])} ignored+{len(lost['runnable_to_ignored'][p])}"
                         f" relocated {len(lost['relocated'][p])}" for p in PLATFORMS))
        return 0
    try:
        if args.command == "check":
            test_count, found = check_findings(root)
            for line in found:
                print(f"ERROR {line}", file=sys.stderr)
            print(f"{test_count} lib tests reached; {len(found)} problem(s)")
            return 1 if found else 0
        if args.command == "inventory":
            inv = lib_inventory(root)
            ids = (platform_split(inv, PLATFORMS[args.platform], default_features(root))[0]
                   if args.platform else set(inv.tests))
            Path(args.json_out).write_text(json.dumps(sorted(ids), indent=0) + "\n")
            print(f"{len(ids)} tests")
            return 0
        result = compare_libraries(lib_tests_by_binary(root), listed_lib_cases(args.list), args.platform)
    except (OSError, ValueError) as exc:
        print(f"ERROR {exc}", file=sys.stderr)
        return 1
    Path(args.json_out).write_text(json.dumps(result, indent=1, sort_keys=True) + "\n")
    print(" · ".join(f"{k} {len(v)}" for k, v in sorted(result.items())))
    return 1 if result["static_only"] or result["unknown_cfg"] or result["ignore_mismatch"] else 0


if __name__ == "__main__":
    sys.exit(main())
