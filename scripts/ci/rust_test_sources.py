#!/usr/bin/env python3
"""Rust test sources: which #[test] fns the crate roots reach, and on which platforms they compile.

  inventory  walk src/lib.rs through `mod`, `#[path]` and `include!`, keeping each test's cfg chain
  check      fail on test files no crate root reaches, missing module/include files, unreadable cfg and
             test-only `.join()`/`.recv()` waits without a cap; the allowlist may only lose rows against
             --allowlist-base (HEAD^1: the PR base in CI; a base without the file accepts the approved first list only)
  compare    compare the source inventory for one platform with an unfiltered nextest list
  groups     verify the root lib-test groups against independently recorded test IDs
  removed    per platform, tests a base checkout compiles that this tree no longer compiles, and tests
             runnable there that `#[ignore]` (plain or cfg_attr) now skips here; this tree must read
             cleanly, the base may lack mod/include! files as long as no test file becomes unreachable

A compiled list cannot see a test file that no `mod` connects, so the orphan check stays source based.
Nothing here runs cargo.
"""

import argparse
from bisect import bisect_right
from collections import Counter, defaultdict
from dataclasses import dataclass, field
import hashlib
import json
from pathlib import Path
import re
import subprocess
import sys
import tomllib


TEST_ATTRS = {("test",), ("tokio", "test"), ("async_std", "test"), ("actix_rt", "test")}
# Rust `target_os` value per supported CI platform.
PLATFORMS = {"linux": "linux", "macos": "macos", "windows": "windows"}
RAW_STRING = re.compile(r'b?r(#{0,255})"')
CHAR_LITERAL = re.compile(r"'(?:\\u\{[0-9A-Fa-f_]{1,6}\}|\\x[0-9A-Fa-f]{2}|\\.|[^\\'\n])'")
IDENT = re.compile(r"[A-Za-z_][A-Za-z0-9_]*")
# cfg_attr payload attributes that change which files compile or which fns are tests.
GATING_CFG_ATTR = {"path", "test", "cfg"}
MANIFEST_DIR_INCLUDE = ("concat", "!", "(", "env", "!", "(", "CARGO_MANIFEST_DIR", ")")
# adk-runtime's build.rs sets ADK_REPO_ROOT to the checkout root for sources shared from the root `src/`.
REPO_ROOT_INCLUDE = ("concat", "!", "(", "env", "!", "(", "ADK_REPO_ROOT", ")")
# Test-only `.join()`/`.recv()` calls must go through these capped helpers; a call nested in one is bounded.
BOUNDED_CALLS = {"timeout", "timeout_at", "join_within", "recv_within", "await_within"}
UNBOUNDED_WAITS = {"join": "thread join", "recv": "channel recv"}
WAIT_HELPER = "src/test_support/wait.rs"
WAIT_ALLOWLIST = "scripts/ci/test_wait_allowlist.txt"
RELOCATIONS = "scripts/ci/rust_test_relocations.txt"
ROOT_LIBTEST_GROUPS = "scripts/ci/root_libtest_groups.txt"
ROOT_LIBTEST_GROUP_EXPECTATIONS = "scripts/ci/root_libtest_group_expectations.tsv"
# sha256 of the approved first allowlist (sorted rows, one per line): a base without the file accepts only it.
INITIAL_ALLOWLIST_SHA256 = "e4dc90257fd137fc9c276e2385d5288073dd9b1350fb187e9657d26f60e7c09d"
WAIT_CALL = re.compile(r"\b(?:join|recv)\b")
# After `#[cfg(test)]`, one of these starts an item or block whose gate is its `{...}` block (or ends at `;`);
# anything else (a `let`, expression, field or parameter) stays gated to its own `;`, `,` or `)`.
BLOCK_WORDS = {"fn", "mod", "impl", "struct", "enum", "union", "trait", "type", "static", "const", "use", "pub",
               "async", "unsafe", "extern", "macro_rules", "if", "match", "for", "while", "loop"}
# Macros whose tokens are never compiled or run, so an attribute or call inside them gates nothing.
INERT_MACROS = {"stringify"}


@dataclass(frozen=True)
class RustToken:
    value: str
    line: int
    kind: str = "punct"
    # Source offset of the token; metadata only, so it takes no part in equality.
    start: int = field(default=-1, compare=False)


def rust_tokens(text, *, extended=False):
    """Tokenize the Rust subset needed for attributes, items, macros and brace scopes."""
    tokens, index, line = [], 0, 1
    while index < len(text):
        char = text[index]
        if char.isspace():
            line += char == "\n"
            index += 1
            continue
        if text.startswith("//", index):
            end = text.find("\n", index)
            index = len(text) if end < 0 else end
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
            opening = index
            start_line, index = line, index + (2 if char == "b" else 1)
            value = []
            while index < len(text) and text[index] != '"':
                step = 2 if text[index] == "\\" else 1
                value.append(text[index:index + step])
                line += text[index:index + step].count("\n")
                index += step
            tokens.append(RustToken("".join(value), start_line, "string", opening))
            index += 1
            continue
        if char == "'":
            literal = CHAR_LITERAL.match(text, index)
            if literal:
                index = literal.end()
                continue
        if extended and text.startswith("r#", index):
            raw_ident = IDENT.match(text, index + 2)
            if raw_ident:
                tokens.append(RustToken(raw_ident.group(), line, "ident", index))
                index = raw_ident.end()
                continue
        ident = IDENT.match(text, index)
        if ident:
            tokens.append(RustToken(ident.group(), line, "ident", index))
            index = ident.end()
            continue
        if char in "#![]{}();=:" or extended and char in ",*$<>.'":
            tokens.append(RustToken(char, line, "punct", index))
        index += 1
    return tokens


def production_tokens(path, *, unreadable=None, diagnostic_path=None):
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
    raw = path.read_text("utf-8")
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
                end = cfg_item_end(code, start, scan_balanced)
                if code[end - 1:end] == "," and "<" in code[start:end]:
                    raise ValueError("generic field boundary is uncertain")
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


def root_libtest_groups(repo_root):
    """Read the same group labels as build.rs."""
    path = repo_root / ROOT_LIBTEST_GROUPS
    content = path.read_bytes().decode("utf-8").replace("\r\n", "\n")
    groups = content.removesuffix("\n").split("\n")
    if (not groups or len(set(groups)) != len(groups)
            or any(re.fullmatch(r"g[1-9][0-9]*", group) is None for group in groups)):
        raise ValueError(f"{path}: expected distinct group labels g1, g2, ...")
    return groups


def root_libtest_cfgs(groups, selected=None):
    return {f"adk_omit_root_libtest_{group}": selected is not None and group != selected for group in groups}


@dataclass
class Inventory:
    # Test ID -> every (site, cfg chain) that declares it; cfg-disjoint duplicates keep one entry each.
    tests: dict = field(default_factory=dict)
    reached: set = field(default_factory=set)
    # Reached file -> every cfg chain it is reached under.
    file_cfgs: dict = field(default_factory=dict)
    # Reached file -> each chain's cfg source texts (`_cfg_text`); all test-only means the whole file is test code.
    file_cfg_texts: dict = field(default_factory=dict)
    # Reached file -> every module path its items live in; more than one means one file, several modules.
    modules: dict = field(default_factory=dict)
    # A file can own different child directories under plain mod and #[path] loads.
    module_dirs: dict = field(default_factory=dict)
    errors: list = field(default_factory=list)
    # The subset of errors that name a mod or include! target file that does not exist.
    missing_files: list = field(default_factory=list)
    unreadable: list = field(default_factory=list)
    # Declaration site -> its ignore conditions: () for a plain #[ignore], else a cfg_attr predicate.
    ignores: dict = field(default_factory=dict)
    # Test declaration site -> its outer attributes in order, as (kind, value) tokens.
    attrs: dict = field(default_factory=dict)
    # Production occurrences retain inherited cfgs, including mutually exclusive targets.
    sources: list = field(default_factory=list)
    logical_modules: set = field(default_factory=set)
    read_failures: list = field(default_factory=list)
    source_tokens: dict = field(default_factory=dict)
    cfg_flags: dict = field(default_factory=dict)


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


def walk(root, repo_root, inventory=None, *, production=False, manifest_dir=None):
    """Add every test the crate root reaches to the inventory, following mod, #[path] and include!."""
    root, repo_root = root.resolve(), repo_root.resolve()
    inv = inventory if inventory is not None else Inventory()
    if manifest_dir is None:
        manifest_dir = next((directory for directory in root.parents
                             if directory.is_relative_to(repo_root) and (directory / "Cargo.toml").is_file()), repo_root)
    else:
        manifest_dir = manifest_dir.resolve()
    if not production and manifest_dir == repo_root and (repo_root / ROOT_LIBTEST_GROUPS).is_file():
        inv.cfg_flags = root_libtest_cfgs(root_libtest_groups(repo_root))
    # (file, module names, children directory, directory its own #[path] resolves against, cfg chain, its source texts)
    queue = [(root, (), module_directory(root, crate_root=True), root.parent, (), ())]
    seen = set()
    while queue:
        source, outer, base_dir, path_dir, file_cfgs, file_texts = queue.pop()
        identity = (source.resolve(), outer, file_cfgs, file_texts)
        if identity in seen:
            continue
        seen.add(identity)
        if production and any(_cfg_requires_test_text(cfg) for cfg in file_texts):
            continue
        if production and not source.resolve().is_relative_to(repo_root.resolve()):
            inv.errors.append(f"{source}: source is outside repository root")
            continue
        if not source.is_file():
            if production:
                inv.read_failures.append(f"{source}: source is missing or not a file")
            continue
        inv.reached.add(source.resolve())
        inv.file_cfgs.setdefault(source.resolve(), set()).add(file_cfgs)
        inv.file_cfg_texts.setdefault(source.resolve(), set()).add(file_texts)
        inv.modules.setdefault(source.resolve(), set()).add(outer)
        inv.module_dirs.setdefault(source.resolve(), set()).add(base_dir)
        try:
            text = source.read_text("utf-8")
            if production:
                if source.resolve() not in inv.source_tokens:
                    inv.source_tokens[source.resolve()] = production_tokens(
                        source, unreadable=inv.unreadable, diagnostic_path=source.relative_to(repo_root).as_posix())
                tokens = inv.source_tokens[source.resolve()]
            else:
                tokens = rust_tokens(text)
        except (OSError, UnicodeError) as exc:
            if not production:
                raise
            inv.read_failures.append(f"{source}: {type(exc).__name__}: {exc}")
            continue
        if production and tokens is None:
            continue
        if production:
            inv.sources.append((source.resolve(), outer, file_cfgs))
            inv.logical_modules.add(outer)
        # A `#[path = "../x.rs"]` load must name the file the same way as a plain `mod` does.
        resolved = source.resolve()
        rel = resolved.relative_to(repo_root) if resolved.is_relative_to(repo_root) else source.relative_to(repo_root)
        scopes, cfg_stack = [], [(0, file_cfgs, file_texts)]
        depth, pending_path, pending_test, pending_cfgs, pending_ignore, pending_attrs = 0, None, False, (), (), ()
        pending_texts = ()
        index = 0
        while index < len(tokens):
            token = tokens[index]
            names = outer + tuple(s[1] for s in scopes)
            directory = scopes[-1][2] if scopes else base_dir
            # A #[path] in an inline module resolves under that module; at file level, beside the file.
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
                    # Included text keeps this module's names, but rustc resolves its mod and #[path] beside the included file.
                    queue.append((target, names, target.parent, target.parent, cfgs + pending_cfgs, texts + pending_texts))
            if token.kind == "punct" and token.value == "{":
                depth += 1
                if pending_cfgs:
                    cfg_stack.append((depth, cfgs + pending_cfgs, texts + pending_texts))
                pending_cfgs, pending_attrs, pending_texts = (), (), ()
            elif token.kind == "punct" and token.value == "}":
                # A tail-expression attribute ends with its block; it must not reach the next item.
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


def workspace_packages(repo_root):
    """Explicit workspace member manifests, with the root package first."""
    manifest = repo_root / "Cargo.toml"
    if not manifest.is_file():
        return [(manifest, {})]
    cargo = tomllib.loads(manifest.read_text("utf-8"))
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


def workspace_lib_roots(repo_root):
    repo_root = repo_root.resolve()
    libraries = {}
    for manifest, cargo in workspace_packages(repo_root):
        root = (manifest.parent / cargo.get("lib", {}).get("path", "src/lib.rs")).resolve()
        if "lib" in cargo and not root.is_file():
            raise ValueError(f"library root not found: {root.relative_to(repo_root)}")
        if root.is_file():
            binary = cargo.get("package", {}).get("name", "agentdesk")
            if binary in libraries:
                raise ValueError(f"duplicate library package: {binary}")
            libraries[binary] = (manifest, root)
    return libraries


def crate_roots(repo_root):
    roots = [root for _, root in workspace_lib_roots(repo_root).values()]
    for manifest, _ in workspace_packages(repo_root):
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


def lib_inventory(repo_root):
    """Lib-target tests plus every file any crate root reaches (for the orphan check)."""
    manifests = {root: manifest.parent for manifest, root in workspace_lib_roots(repo_root).values()}
    root = next(iter(manifests), repo_root / "src/lib.rs")
    lib = walk(root, repo_root, manifest_dir=manifests.get(root))
    reached = Inventory(reached=set(lib.reached))
    for other in crate_roots(repo_root):
        if other != root:
            walk(other, repo_root, reached, manifest_dir=manifests.get(other))
    lib.reached = reached.reached
    for path, chains in reached.file_cfgs.items():
        lib.file_cfgs.setdefault(path, set()).update(chains)
    for path, chains in reached.file_cfg_texts.items():
        lib.file_cfg_texts.setdefault(path, set()).update(chains)
    for path, directories in reached.module_dirs.items():
        lib.module_dirs.setdefault(path, set()).update(directories)
    lib.errors += [e for e in reached.errors if e not in lib.errors]
    lib.missing_files += [e for e in reached.missing_files if e not in lib.missing_files]
    lib.unreadable += [u for u in reached.unreadable if u not in lib.unreadable]
    return lib


def lib_tests_by_binary(repo_root):
    """Binary ID -> (manifest directory, library-local inventory)."""
    return {binary: (manifest.parent, lib_inventory(repo_root) if index == 0 else
                     walk(root, repo_root, manifest_dir=manifest.parent))
            for index, (binary, (manifest, root)) in enumerate(workspace_lib_roots(repo_root).items())}


def orphans(repo_root, inventory):
    """Test-bearing files under src/ that no crate root reaches through mod, #[path] or include!."""
    return sorted(str(p.relative_to(repo_root)) for p in (repo_root / "src").rglob("*.rs")
                  if p.resolve() not in inventory.reached and has_test_attr(p))


def cfg_holds(predicate, target_os, features, cfg_flags=None):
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
        return (cfg_flags[word] if cfg_flags is not None and word in cfg_flags else flags.get(word)), i + 1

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
        verdicts = [[cfg_holds(p, target_os, features, inventory.cfg_flags) for p in chain]
                    for _, chain in declarations]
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
    states = [_ignored_on(inv.ignores.get(site, ()), target_os, features, inv.cfg_flags)
              for site, chain in inv.tests[test_id]
              if all(cfg_holds(p, target_os, features, inv.cfg_flags) is True for p in chain)]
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
                states = [_ignored_on(inv.ignores.get(site, ()), target_os, features, inv.cfg_flags)
                          for site, chain in inv.tests[name]
                          if all(cfg_holds(p, target_os, features, inv.cfg_flags) is True for p in chain)]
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


def _declarations(repo_root, libraries, same_binary=False):
    """Unambiguous declaration key -> (binary, test ID); same_binary keys also hold every test attribute."""
    owners = defaultdict(set)
    declarations = defaultdict(list)
    for binary, (manifest_dir, inventory) in libraries.items():
        features = default_features(manifest_dir)
        for file in inventory.modules:
            owners[file].add(binary)
        for name, sites in inventory.tests.items():
            # A complementary non-test module declaration cannot declare a second lib test.
            sites = [(site, cfg) for site, cfg in sites
                     if any(all(cfg_holds(predicate, target, features, inventory.cfg_flags) is not False for predicate in cfg)
                            for target in PLATFORMS.values())]
            if len(sites) != 1:
                continue
            site, cfg = sites[0]
            # A cfg chain is a conjunction: order and repeats do not change when the test compiles.
            cfg = tuple(sorted({canonical_cfg(p) for p in cfg}))
            filename = site.rsplit(":", 1)[0]
            key = (filename, name.rsplit("::", 1)[-1], cfg, tuple(inventory.ignores.get(site, ())))
            if same_binary:
                key = (*key, inventory.attrs.get(site, ()))
            declarations[key].append((binary, name))
    return {key: ids[0] for key, ids in declarations.items()
            if len(ids) == 1 and owners[(repo_root / key[0]).resolve()] == {ids[0][0]}}


def explicit_relocations(head_root):
    """RELOCATIONS rows as ((binary, file, ID) before, (binary, file, ID) after)."""
    path = head_root / RELOCATIONS
    rows = []
    for number, line in enumerate(path.read_text("utf-8").splitlines() if path.is_file() else (), 1):
        words = line.split("#", 1)[0].split()
        if words and len(words) != 6:
            raise ValueError(f"{RELOCATIONS}:{number}: expected 6 fields, found {len(words)}")
        if words:
            rows.append((tuple(words[:3]), tuple(words[3:])))
    if len({before[0::2] for before, _ in rows}) != len(rows) or len({after[0::2] for _, after in rows}) != len(rows):
        raise ValueError(f"{RELOCATIONS}: a test ID appears in more than one row")
    return rows


def _explicit_moves(head_root, base_libs, head_libs):
    """Listed moves whose two sides each declare the test once, at the listed file, with equal name, cfg,
    ignore and test attributes."""
    moves = {}
    for before, after in explicit_relocations(head_root):
        declared = []
        for libs, (binary, filename, name) in ((base_libs, before), (head_libs, after)):
            inventory = libs[binary][1] if binary in libs else Inventory()
            sites = inventory.tests.get(name, ())
            if len(sites) == 1 and sites[0][0].rsplit(":", 1)[0] == filename:
                site, cfg = sites[0]
                declared.append((name.rsplit("::", 1)[-1], tuple(sorted({canonical_cfg(p) for p in cfg})),
                                 tuple(inventory.ignores.get(site, ())), inventory.attrs.get(site, ())))
        if len(declared) == 2 and declared[0] == declared[1]:
            moves[before[0::2]] = (after[0::2], (before[1], declared[0][0], after[1]))
    return moves


def _source_losses(base_root, head_root, base, head, base_libs, head_libs):
    before = _declarations(base_root, base_libs)
    after = _declarations(head_root, head_libs)
    moves = {origin: (after[key], key) for key, origin in before.items()
             if key in after and origin[0] != after[key][0]}
    # Within one binary only the module path may change: same file, name, cfg conjunction and test attributes.
    before, after = _declarations(base_root, base_libs, True), _declarations(head_root, head_libs, True)
    moves.update((origin, (after[key], key)) for key, origin in before.items()
                 if key in after and origin[0] == after[key][0])
    # A move that also changes the file counts only when RELOCATIONS names both sides.
    moves.update(_explicit_moves(head_root, base_libs, head_libs))
    # Two origins claiming one head test would hide a deletion, so neither counts.
    targets = Counter(target for target, _ in moves.values())
    moves = {origin: move for origin, move in moves.items() if targets[move[0]] == 1}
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


def _ignored_on(conditions, target_os, features, cfg_flags=None):
    verdicts = [True if not c else cfg_holds(c, target_os, features, cfg_flags) for c in conditions]
    return True if True in verdicts else (None if None in verdicts else False)


@dataclass(frozen=True)
class GroupExpectation:
    owner: str
    platforms: frozenset
    ignored: bool


def _group_expectations(repo_root, binary, groups):
    path = repo_root / ROOT_LIBTEST_GROUP_EXPECTATIONS
    lines = path.read_bytes().split(b"\n")
    if lines.pop() or not lines or lines != sorted(lines):
        raise ValueError(f"{path}: expected nonempty byte-sorted TSV rows, each ending in LF")
    expectations = {}
    for number, line in enumerate(lines, 1):
        fields = line.decode("utf-8").split("\t")
        if len(fields) != 5:
            raise ValueError(f"{path}:{number}: expected 5 TSV fields")
        binary_id, test_id, owner, platforms, ignored = fields
        platform_set = frozenset(platforms.split(","))
        if (binary_id != binary or not test_id or any(char.isspace() for char in test_id) or owner not in groups
                or platforms != ",".join(platform for platform in PLATFORMS if platform in platform_set)
                or not platforms or ignored not in ("true", "false")):
            raise ValueError(f"{path}:{number}: invalid root lib-test group expectation")
        if test_id in expectations:
            raise ValueError(f"{path}:{number}: duplicate test ID {test_id}")
        expectations[test_id] = GroupExpectation(owner, platform_set, ignored == "true")
    return expectations


def _group_test_states(inventory, target_os, features, cfg_flags):
    """Retain each active declaration and its ignored state, plus undecided declarations."""
    active, unknown = defaultdict(list), defaultdict(list)
    for test_id, declarations in inventory.tests.items():
        for site, chain in declarations:
            verdicts = [cfg_holds(predicate, target_os, features, cfg_flags) for predicate in chain]
            if False in verdicts:
                continue
            if None in verdicts:
                unknown[test_id].append(site)
                continue
            ignored = _ignored_on(inventory.ignores.get(site, ()), target_os, features, cfg_flags)
            active[test_id].append((site, ignored))
    return active, unknown


def _test_group_findings(label, test_id, platform, expectation, selections, groups):
    default = selections["default"][0].get(test_id, ())
    owners = [group for group in groups if test_id in selections[group][0]]
    found = ",".join(owners) or "none"
    problems = []
    if expectation is not None:
        applicable = platform in expectation.platforms
        expected = expectation.owner if applicable else "none"
        expected_ignored = expectation.ignored if applicable else None
        if bool(default) != applicable:
            presence = "active" if applicable else "absent"
            problems.append(f"{label} (default): expected {presence}")
        if owners != ([expectation.owner] if applicable else []):
            problems.append(f"{label}: expected owner {expected}, found {found}")
    else:
        expected_ignored = default[0][1] if len(default) == 1 else None
        if len(owners) != (1 if default else 0):
            expected = "exactly one owner" if default else "no owner"
            problems.append(f"{label}: expected {expected}, found {found}")
    for name, (active, unknown) in selections.items():
        if test_id in unknown:
            problems.append(f"{label} ({name}): cfg unknown at {', '.join(unknown[test_id])}")
        sites = active.get(test_id, ())
        if len(sites) > 1:
            problems.append(f"{label} ({name}): duplicate declarations at {', '.join(site for site, _ in sites)}")
        for site, ignored in sites:
            if ignored is None:
                problems.append(f"{label} ({name}): ignore unknown at {site}")
            elif expected_ignored is not None and expected_ignored != ignored:
                problems.append(f"{label} ({name}): expected ignored={str(expected_ignored).lower()}, "
                                f"found {str(ignored).lower()} at {site}")
    return problems


def root_libtest_group_findings(repo_root, mode):
    groups = root_libtest_groups(repo_root)
    root_libraries = [(binary, root) for binary, (manifest, root) in workspace_lib_roots(repo_root).items()
                      if manifest.parent == repo_root]
    if not root_libraries:
        raise ValueError(f"{repo_root}: no root library sources")
    binary, root = root_libraries[0]
    expectations = _group_expectations(repo_root, binary, groups)
    inventory = walk(root, repo_root, manifest_dir=repo_root)
    features = default_features(repo_root)
    choices = {"default": inventory.cfg_flags,
               **{group: root_libtest_cfgs(groups, group) for group in groups}}
    tracked = set(expectations)
    if mode == "complete":
        tracked.update(inventory.tests)
    problems = inventory.errors + inventory.unreadable
    platforms = {}
    for platform, target_os in PLATFORMS.items():
        selections = {name: _group_test_states(inventory, target_os, features, flags) for name, flags in choices.items()}
        platforms[platform] = {
            "default": len(selections["default"][0]),
            "groups": {group: len(selections[group][0]) for group in groups},
            "expected_projection": {group: len(expectations.keys() & selections[group][0].keys()) for group in groups},
        }
        for test_id in sorted(tracked):
            label = f"{platform} {binary}::{test_id}"
            problems.extend(_test_group_findings(label, test_id, platform, expectations.get(test_id), selections, groups))
    return {"mode": mode, "expected_rows": len(expectations), "platforms": platforms}, problems


def _cfg_requires_test_text(expression, strict=False):
    """`rust_cfg.cfg_requires_test` for a cfg predicate's source text, comments ignored; the script may run from any cwd."""
    try:
        from rust_cfg import cfg_requires_test
        from rust_lex import COMMENT, blank_segments
    except ModuleNotFoundError:
        sys.path.append(str(Path(__file__).resolve().parents[1]))
        from rust_cfg import cfg_requires_test
        from rust_lex import COMMENT, blank_segments
    return cfg_requires_test(blank_segments(expression, {COMMENT})[0], strict=strict)


def _cfg_text(text, predicate):
    """Source text inside one `cfg(...)` attribute's parentheses, so a verdict sees its literals as written."""
    if len(predicate) < 2 or predicate[0].value != "(" or predicate[-1].value != ")":
        return ""
    return text[predicate[0].start + 1:predicate[-1].start]


def unbounded_waits(raw, tokens, whole_file):
    """(line, kind) of every test-only `.join()`/`.recv()` that no bounded call (BOUNDED_CALLS) encloses.

    Test-only code: the whole file, a `#![cfg(test)]` block, and what follows a `#[cfg(test)]` or test
    attribute: an item's or bare `{}` block, or a statement, parameter or field up to its own `;`, `,` or `)`."""
    found, parens, gated, depth, brackets, index = [], [], [], 0, 0, 0
    pending = None  # (kind, paren depth, brace depth) of a gate still waiting for its block or end
    while index < len(tokens):
        token = tokens[index]
        span = attribute_span(tokens, index)
        if span is not None:
            bracket, end = span
            attr = tokens[bracket + 1:end - 1]
            path_end = next((n for n, item in enumerate(attr) if item.value in ("(", "=")), len(attr))
            names = tuple(item.value for item in attr[:path_end] if item.kind == "ident")
            gate = names in TEST_ATTRS or names == ("cfg_attr",) and "test" in cfg_attr_payload(attr[path_end:])
            if names == ("cfg",) and path_end < len(attr) and attr[path_end].value == "(":
                gate = _cfg_requires_test_text(raw[attr[path_end].start + 1:attr[-1].start])
            if gate and bracket != index + 1:
                if depth == 0:
                    whole_file = True
                elif not gated or gated[-1] != depth:
                    gated.append(depth)
            elif gate and pending is None:
                after = end
                while after < len(tokens) and attribute_span(tokens, after) is not None:
                    after = attribute_span(tokens, after)[1]
                first = tokens[after] if after < len(tokens) else None
                block = first is not None and (first.kind == "ident" and first.value in BLOCK_WORDS
                                               or first.kind == "punct" and first.value == "{")
                pending = ("block" if block else "span", len(parens), depth)
            index = end
            continue
        if token.kind == "ident" and token.value in INERT_MACROS and index + 2 < len(tokens) \
                and tokens[index + 1].value == "!" and tokens[index + 2].value in ("(", "[", "{"):
            index = _macro_end(tokens, index + 2)
            continue
        if token.kind == "punct":
            if token.value == "(":
                before = tokens[index - 1] if index else None
                parens.append(before.value if before is not None and before.kind == "ident" else None)
            elif token.value == ")":
                if parens:
                    parens.pop()
                if pending is not None and len(parens) < pending[1]:
                    pending = None
            elif token.value == "[":
                brackets += 1
            elif token.value == "]":
                brackets -= 1
            elif token.value == "{":
                depth += 1
                if pending is not None and pending[0] == "block":
                    gated.append(depth)
                    pending = None
            elif token.value == "}":
                if gated and gated[-1] == depth:
                    gated.pop()
                depth -= 1
                if pending is not None and depth < pending[2]:
                    pending = None
            elif token.value == ";" and not brackets and pending is not None and depth == pending[2]:
                pending = None
            elif token.value == "," and pending is not None and pending[0] == "span" \
                    and (len(parens), depth) == pending[1:]:
                pending = None
        elif token.kind == "ident" and token.value in UNBOUNDED_WAITS and index + 2 < len(tokens) \
                and index and tokens[index - 1].value == "." and tokens[index - 1].kind == "punct" \
                and tokens[index + 1].value == "(" and tokens[index + 2].value == ")" \
                and (whole_file or gated or pending is not None) and not BOUNDED_CALLS & set(parens):
            found.append((token.line, UNBOUNDED_WAITS[token.value]))
        index += 1
    return found


def _macro_end(tokens, opener):
    """Index just past the delimiter group that opens at tokens[opener]."""
    pairs, depth = {"(": ")", "[": "]", "{": "}"}, 0
    for index in range(opener, len(tokens)):
        if tokens[index].kind != "punct":
            continue
        if tokens[index].value in pairs:
            depth += 1
        elif tokens[index].value in pairs.values():
            depth -= 1
            if depth == 0:
                return index + 1
    return len(tokens)


def wait_allowlist(repo_root):
    """(entries, problems) of the unbounded-wait allowlist: one repo path per line, `#` comments without issue numbers."""
    path = repo_root / WAIT_ALLOWLIST
    entries, problems = [], []
    if not path.is_file():
        return entries, problems
    for number, line in enumerate(path.read_text("utf-8").splitlines(), 1):
        text = line.strip()
        if not text:
            continue
        if text.startswith("#"):
            if re.search(r"#\d+", text):
                problems.append(f"{WAIT_ALLOWLIST}:{number} comment names an issue number")
            continue
        if text in entries:
            problems.append(f"{WAIT_ALLOWLIST}:{number} duplicate entry {text}")
        entries.append(text)
    return entries, problems


def unbounded_wait_files(repo_root, inventory):
    """{repo path: [(line, kind)]} of the test code that waits without a cap."""
    root = repo_root.resolve()
    files = {path: chains for path, chains in inventory.file_cfg_texts.items()}
    for path in sorted((root / "tests").rglob("*.rs")):
        if "fixtures" not in path.relative_to(root).parts:
            files[path.resolve()] = None
    violations = {}
    for path in sorted(files):
        rel = path.relative_to(root).as_posix()
        if rel == WAIT_HELPER:
            continue
        chains = files[path]
        whole = chains is None or all(any(_cfg_requires_test_text(cfg) for cfg in chain) for chain in chains)
        raw = path.read_text("utf-8")
        if not WAIT_CALL.search(raw):
            continue
        hits = unbounded_waits(raw, rust_tokens(raw, extended=True), whole)
        if hits:
            violations[rel] = hits
    return violations


def test_wait_findings(repo_root, inventory, violations=None):
    """Test code waiting without a cap: new violations and allowlist rows whose file no longer needs one."""
    if violations is None:
        violations = unbounded_wait_files(repo_root, inventory)
    allowed, found = wait_allowlist(repo_root)
    found += [f"unbounded wait allowlist: {rel} has no unbounded wait left; remove from {WAIT_ALLOWLIST}"
              for rel in allowed if rel not in violations]
    for rel, hits in sorted(violations.items()):
        if rel in allowed:
            continue
        found += [f"unbounded wait: {rel}:{line} {kind} without a cap; use test_support::wait "
                  f"(join_within/recv_within/await_within)" for line, kind in hits]
    return found


def base_allowlist(repo_root, rev):
    """Allowlist paths at git `rev`; None when the file does not exist there (its first introduction)."""
    result = subprocess.run(["git", "-C", str(repo_root), "show", f"{rev}:{WAIT_ALLOWLIST}"],
                            capture_output=True, text=True, check=False)
    if result.returncode:
        if "does not exist in" in result.stderr or "exists on disk, but not in" in result.stderr:
            return None
        raise ValueError(result.stderr.strip() or f"git show {rev}:{WAIT_ALLOWLIST} failed")
    return {line.strip() for line in result.stdout.splitlines() if line.strip() and not line.startswith("#")}


def allowlist_digest(entries):
    return hashlib.sha256(("\n".join(sorted(entries)) + "\n").encode()).hexdigest()


def allowlist_growth(current, base, violations, approved=None):
    """Rows the allowlist may not hold: new ones against `base`, or, where the base has no allowlist yet,
    anything but the approved first list, which must also equal the files that wait without a cap now."""
    if base is not None:
        return [f"unbounded wait allowlist: {rel} is new against the base allowlist; the allowlist only shrinks, "
                f"use test_support::wait instead" for rel in sorted(set(current) - base)]
    found = [f"unbounded wait allowlist: {rel} is listed but waits with a cap now; the first allowlist names "
             f"exactly the files that wait without one" for rel in sorted(set(current) - set(violations))]
    found += [f"unbounded wait allowlist: {rel} waits without a cap but is not listed; the first allowlist names "
              f"exactly the files that wait without one" for rel in sorted(set(violations) - set(current))]
    if allowlist_digest(current) != (approved or INITIAL_ALLOWLIST_SHA256):
        found.append(f"unbounded wait allowlist: {len(current)} rows differ from the approved first allowlist "
                     f"(sha256 {allowlist_digest(current)[:12]}); it cannot change in the PR that introduces it")
    return found


def check_findings(repo_root, allowlist_base="HEAD^1", approved=None):
    libraries = lib_tests_by_binary(repo_root)
    inv = next(iter(libraries.values()))[1] if libraries else lib_inventory(repo_root)
    found = [f"orphan test file: {path}" for path in orphans(repo_root, inv)]
    found += [f"missing source: {e}" for e in inv.errors]
    found += [f"unreadable: {u}" for u in inv.unreadable]
    violations = unbounded_wait_files(repo_root, inv)
    found += test_wait_findings(repo_root, inv, violations)
    try:
        found += allowlist_growth(wait_allowlist(repo_root)[0], base_allowlist(repo_root, allowlist_base),
                                  violations, approved)
    except ValueError as exc:
        found.append(f"unbounded wait allowlist: base {allowlist_base} unreadable ({exc}); pass --allowlist-base")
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
    k = sub.add_parser("check")
    k.add_argument("--allowlist-base", default="HEAD^1",
                   help="git rev whose unbounded-wait allowlist the current one may only shrink from")
    c = sub.add_parser("compare")
    c.add_argument("--platform", choices=sorted(PLATFORMS), required=True)
    c.add_argument("--list", required=True, help="unfiltered `cargo nextest list --message-format json`")
    c.add_argument("--json-out", required=True)
    g = sub.add_parser("groups")
    g.add_argument("--mode", choices=("partial", "complete"), required=True,
                   help="check expected test IDs only, or also require one group for every active root lib test")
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
        if missing:
            lost["base_missing_files"] = missing
        Path(args.json_out).write_text(json.dumps(lost, indent=1, sort_keys=True) + "\n")
        print(" · ".join(f"{p} -{len(lost['removed'][p])} ignored+{len(lost['runnable_to_ignored'][p])}"
                         f" relocated {len(lost['relocated'][p])}" for p in PLATFORMS))
        return 0
    try:
        if args.command == "groups":
            summary, found = root_libtest_group_findings(root, args.mode)
            for line in found:
                print(f"ERROR {line}", file=sys.stderr)
            print(json.dumps(summary))
            return 1 if found else 0
        if args.command == "check":
            test_count, found = check_findings(root, args.allowlist_base)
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
