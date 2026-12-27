from __future__ import annotations

import argparse
import json
import os
import re
import subprocess
from collections import Counter, defaultdict
from concurrent.futures import ProcessPoolExecutor
from functools import partial
from pathlib import Path
from tempfile import TemporaryDirectory

from generate_inventory_docs import (
    _MOD_DECL_RE, _WORKSPACE_LIB_ROOT_RE, _module_file_declarations, is_test_file, scan_balanced,
)
from ci.clippy_diff import renamed_counts
from ci.rust_include_reads import read_blobs
from rust_cfg import demote_uncomposed_feature_mounts
from rust_lex import COMMENT, LITERAL, RustSource, blank_segments, cfg_item_end, match_lines
from rust_production import _production_text


ROOT = Path(__file__).resolve().parents[1]
BASELINE = "scripts/error_string_baseline.json"
METHODS = {"contains", "starts_with", "ends_with"}
ERROR_NAME = re.compile(r"(?:\w+_)?(?:err|error)(?:_text|_msg|_message|_str|_string)?|stderr")
TEST = re.compile(r"#\s*\[\s*(?:\w+\s*::\s*)?test\s*(?:\([^]]*\))?\s*\]")
STRING_METHODS = {
    "as_str", "as_deref", "to_string",
    "to_lowercase", "to_ascii_lowercase", "to_uppercase", "to_ascii_uppercase",
    "trim", "trim_start", "trim_end", "message",
}
CONVERSIONS = STRING_METHODS | {"as_ref", "clone", "to_owned", "into_owned", "unwrap", "unwrap_or_default"}
STRING_LITERAL = re.compile(r'(?:r#*)?"')
STRING_TYPE = re.compile(r"(?:&\s*(?:'\w+\s*)?str|String)\b")
CONSTANT = re.compile(r"\b(?:const|static)\s+(\w+)\s*:\s*")
IMPORT = re.compile(r"\buse\s+([^;]+);")
LEAF_ALIAS = re.compile(r"^(?P<path>.*?)\s+as\s+(?P<alias>[A-Za-z_][A-Za-z0-9_]*)$", re.DOTALL)
SYNTAX = re.compile(r"\w+|==|=>|::|->|!=|&&|\|\||\S")
CAPTURE = re.compile(r"(?<!\{)\{(\w+)(?=[:}])")
BINDING = re.compile(
    r"(?:\blet\s+(?:mut\s+)?(\w+)\s*(?::[^=;{}!]+)?|(?:^|(?<=[;{}]))\s*(\w+))\s*=(?!=|>)"
)
PARAM = re.compile(r"\b(\w+)\s*:\s*(?:&\s*(?:'\w+\s*)?(?:mut\s+)?)?(?:\w+\s*::\s*)*(\w*Error|String|str)\b")
ERROR_CLOSURE = re.compile(r"\(\s*(?:async\s+)?(?:move\s+)?\|\s*(?:mut\s+)?(\w+)\s*(?::\s*([^|]+))?\|")


def split_top_level(body):
    parts, current, depth = [], [], 0
    for char in body:
        depth += (char == "{") - (char == "}")
        if char == "," and depth == 0:
            parts.append("".join(current))
            current = []
        else:
            current.append(char)
    parts.append("".join(current))
    return [part.strip() for part in parts if part.strip()]


def use_leaf(text, prefix):
    alias = None
    if match := LEAF_ALIAS.match(text):
        text, alias = match["path"].strip(), match["alias"]
    segments = tuple(part.strip() for part in text.split("::") if part.strip())
    if segments == ("self",):
        return prefix, alias or (prefix[-1] if prefix else None)
    full = prefix + segments
    if segments and segments[-1] == "*":
        return full, None
    return full, alias or (segments[-1] if segments else None)


def expand_use_tree(tree, prefix=()):
    tree = tree.strip()
    if not tree:
        return []
    open_at = tree.find("{")
    if open_at == -1:
        return [use_leaf(tree, prefix)]
    head = tuple(part.strip() for part in tree[:open_at].split("::") if part.strip())
    depth = 0
    for close_at in range(open_at, len(tree)):
        depth += (tree[close_at] == "{") - (tree[close_at] == "}")
        if depth == 0:
            return [leaf for part in split_top_level(tree[open_at + 1:close_at])
                    for leaf in expand_use_tree(part, prefix + head)]
    return []


def prepare(item):
    path, relative, text, scan = item
    parent = re.search(r"\bmod\s+\w+\s*;", text)
    scan = scan and ("err" in text or "Err" in text) and ("==" in text or any(m in text for m in METHODS))
    production = not is_test_file(path) and "tests" not in relative.parts and not path.name.endswith("_test.rs")
    needed = production and (scan or parent or re.search(r"\b(?:const|static|use)\s", text))
    if not (parent or needed):
        return [], None, None
    text = text.replace("\r\n", "\n")
    views = blank_segments(text, {COMMENT, LITERAL}, {COMMENT})
    declarations = _module_file_declarations(path, text, parent_requires_test=is_test_file(path),
                                             views=views) if parent else []
    if not needed:
        return declarations, None, None
    code = _production_text(path, parsed=RustSource(text, views, views[0].splitlines()))
    for attr in TEST.finditer(code):
        end = cfg_item_end(text, attr.start())
        code = code[:attr.start()] + re.sub(r"[^\n]", " ", code[attr.start():end]) + code[end:]
    symbols = Symbols(module(relative.relative_to("src")), code, views[0], declarations)
    return declarations, symbols, (code, views[1]) if scan else None


def production_files(sources, declarations):
    excluded = set()
    while True:
        tests, production = set(), set()
        for parent, items in declarations.items():
            for item in items:
                targets = tests if parent in excluded or item.requires_test else production
                targets.update(item.child_paths)
        only = tests - production
        dirs = {p.parent for p in only if p.name == "mod.rs"}
        updated = only | {p for p in sources if not dirs.isdisjoint(p.parents)}
        if updated == excluded:
            return sources.keys() - excluded
        excluded = updated


def module(path):
    return path.parent.parts if path.name in {"main.rs", "lib.rs", "mod.rs"} else path.with_suffix("").parts


class Symbols:
    def __init__(self, owner, code, raw, declarations):
        self.owner = owner
        self.scopes = []
        for match in re.finditer(r"\bmod\s+(\w+)\s*\{", code):
            _, end = scan_balanced(code, match.end() - 1, "{", "}")
            self.scopes.append((match.end(), end, match[1]))
        self.mounts = []
        if declarations:
            self.mounts = [self.scope(m.start()) for m in _MOD_DECL_RE.finditer(raw) if m["kind"] == ";"]
        self.types = [(self.scope(m.start()), m[1], bool(STRING_TYPE.match(code, m.end())))
                      for m in CONSTANT.finditer(code)]
        self.imports = [(self.scope(m.start()), alias, parts) for m in IMPORT.finditer(code)
                        for parts, alias in expand_use_tree(m[1]) if parts]

    def scope(self, offset):
        return self.owner + tuple(name for start, end, name in self.scopes if start <= offset < end)


class Constants:
    def __init__(self, files, declarations):
        self.types = defaultdict(set)
        self.imports = defaultdict(set)
        self.children = defaultdict(set)
        self.parents = defaultdict(set)
        self.names = set()
        self.crates = {p.stem.removesuffix("_lib"): symbols.owner for p, symbols in files.items()
                       if _WORKSPACE_LIB_ROOT_RE.fullmatch(p.name)}
        for path, symbols in files.items():
            for parent, decl in zip(symbols.mounts, declarations.get(path, ()), strict=True):
                if decl.requires_test:
                    continue
                for child in decl.child_paths:
                    if child in files:
                        target = files[child].owner
                        self.children[parent, decl.name].add(target)
                        self.parents[target].add(parent)
            for owner, name, string in symbols.types:
                self.names.add(name)
                self.types[owner, name].add(string)
            for owner, alias, parts in symbols.imports:
                if alias and alias != parts[-1]:
                    self.names.add(alias)
                self.imports[owner, alias].add(parts)

    def resolve(self, owner, parts, seen):
        if not parts or (owner, parts) in seen:
            return set()
        seen.add((owner, parts))
        name, rest = parts[0], parts[1:]
        if name in self.crates:
            return self.resolve(self.crates[name], rest, seen)
        if name == "crate":
            return self.resolve((), rest, seen)
        if name == "self":
            return self.resolve(owner, rest, seen)
        if name == "super":
            parents = self.parents.get(owner, {owner[:-1]})
            return {v for parent in parents for v in self.resolve(parent, rest, seen)}
        key = owner, name
        if not rest and key in self.types:
            return {(key, typ) for typ in self.types[key]}
        if key in self.imports:
            if key in seen:
                return set()
            return {v for path in self.imports[key] for v in self.resolve(owner, path + rest, seen | {key})}
        if rest:
            child = owner + (name,)
            children = self.children.get(key, () if child in self.parents else (child,))
            return {v for child in children for v in self.resolve(child, rest, seen)}
        return {v for glob in self.imports.get((owner, None), ())
                for v in self.resolve(owner, glob[:-1] + parts, seen)}

    def is_string(self, symbols, offset, parts):
        if parts[-1] not in self.names:
            return False
        found = self.resolve(symbols.scope(offset), parts, set())
        return len(found) == 1 and next(iter(found))[1]


def classifications(code, literals, is_string):
    matches = list(match_lines(SYNTAX, code))
    words = [m[0] for m, _ in matches] + [""] * 4
    starts = [m.start() for m, _ in matches] + [len(code)]
    positions = {offset: i for i, offset in enumerate(starts)}
    pairs, stack = {}, []
    for i, word in enumerate(words):
        if word in ("(", "{", "["):
            stack.append(i)
        elif word in (")", "}", "]") and stack:
            opened = stack.pop()
            pairs[opened] = i
            pairs[i] = opened

    def boundary(i, stops):
        while i < len(matches) and words[i] not in stops:
            i = max(i, pairs.get(i, i)) + 1
        return i

    bindings = defaultdict(list)
    ends = [len(matches)]

    def bind(name, end, error, string):
        if error is None:
            error = bool(ERROR_NAME.fullmatch(name))
        bindings[name].append((end, error, string))

    def binding(name):
        for end, error, string in reversed(bindings.get(name, ())):
            if i < end:
                return error, string
        return bool(ERROR_NAME.fullmatch(name)), is_string(starts[i], (name,))

    def gap(j):
        return literals[starts[j] + len(words[j]):starts[j + 1]].strip()

    def operand(j):
        while words[j] == "?":
            j -= 1
        if STRING_LITERAL.match(gap(j)):
            return False, True
        word = words[j]
        if words[j - 1] == "::":
            first = j
            while first >= 2 and words[first - 1] == "::":
                first -= 2
            return False, is_string(starts[j], tuple(words[first:j + 1:2]))
        if words[j - 1] == ".":
            if word in {"message", "detail"}:
                return operand(j - 2)[0], False
            return bool(ERROR_NAME.fullmatch(word)) or None, False
        if word != ")" or j not in pairs:
            return binding(word)
        opening = pairs[j]
        method = words[opening - 1]
        if words[opening - 2] == ".":
            if method in {"err", "unwrap_err", "expect_err"}:
                return True, False
            if method in CONVERSIONS:
                error, string = operand(opening - 3)
                return error, string or method in STRING_METHODS
        elif words[opening - 2:opening] == ["format", "!"]:
            error = any(binding(name)[0] for name in CAPTURE.findall(gap(opening)))
            comma = opening + 1
            while comma < j:
                end = boundary(comma + 1, {",", ")"})
                error = error or bool(operand(end - 1)[0])
                comma = end
            return error, True
        elif not method.isidentifier() or method in {"if", "return", "match"}:
            return operand(j - 1)
        return None, False

    assignments = defaultdict(list)
    for match in BINDING.finditer(code):
        end = boundary(positions[match.end() - 1] + 1, {";", "}"})
        if words[end] == ";":
            assignments[end].append((match[1] or match[2], end - 1, False, None))

    def pattern(opening):
        if words[opening - 1].isidentifier() and words[opening - 1] not in {"let", "Err", "Ok", "Some"}:
            return
        after = pairs[opening] + 1
        if words[after] in ("if", "=>"):
            arrow = boundary(after, {"=>", "}", ")"})
            if words[arrow] != "=>":
                return
            body = arrow + 1
            end = pairs[body] if words[body] == "{" and body in pairs else boundary(body, {",", "}"})
            rhs = None
        else:
            before = opening - 1 if words[opening - 1] == "let" else opening - 2
            if words[before] != "let":
                return
            conditional = words[before - 1] in {"if", "while", "&&"}
            stop = boundary(after + 1, {"{", "&&"} if conditional else {";", "else"})
            rhs = stop - 1
            after = stop if conditional else boundary(stop, {";"})
            end = pairs.get(boundary(stop, {"{"}), ends[-1]) if conditional else ends[-1]
        error_end = -1
        for j in range(opening, pairs[opening]):
            if words[j] == "(" and words[j - 1] == "Err":
                error_end = max(error_end, pairs[j])
            elif (words[j].isidentifier() and words[j] not in {"ref", "mut", "_"}
                  and words[j + 1] in {",", ")"} and words[j - 1] != "::"):
                source = rhs if words[opening - 1] == "Some" else None
                assignments[after].append((words[j], source, j < error_end, end))

    for i, (_, line) in enumerate(matches):
        word = words[i]
        for name, rhs, error, scope in assignments.get(i, ()):
            origin, string = operand(rhs) if rhs is not None else (False, False)
            bind(name, scope or ends[-1], error or origin, string)
        if word == "{":
            ends.append(pairs.get(i, ends[-1]))
        elif word == "}" and len(ends) > 1:
            ends.pop()
        elif word == "fn":
            body = boundary(i + 1, {"{", ";"})
            if words[body] == "{":
                for name, typ in PARAM.findall(code[starts[i]:starts[body]]):
                    bind(name, pairs.get(body, ends[-1]), typ.endswith("Error") or None, typ in {"String", "str"})
        elif word == "(" and i in pairs and words[pairs[i] + 1] in {"if", "=>", "="}:
            pattern(i)
        elif word in {"map_err", "is_err_and", "inspect_err", "or_else", "unwrap_or_else"}:
            opening = i + 1
            if opening in pairs and (closure := ERROR_CLOSURE.match(code, starts[opening])):
                bind(closure[1], boundary(opening + 1, {",", ")"}), True,
                     bool(STRING_TYPE.fullmatch((closure[2] or "").strip())))
        elif word in METHODS and words[i - 1] == "." and words[i + 1] == "(":
            error, string = operand(i - 2)
            if error and (string or operand(boundary(i + 2, {",", ")"}) - 1)[1]):
                yield word, line
        elif word == "==":
            end = boundary(i + 1, {"||", "&&", ",", ";", ")", "}", "{", "=>"})
            left, right = operand(i - 1), operand(end - 1)
            if (left[0] or right[0]) and (left[1] or right[1]):
                yield word, line


def scan_file(item, constants):
    path, symbols, (code, literals) = item
    return path.as_posix(), list(classifications(code, literals, partial(constants.is_string, symbols)))


def collect(root, sources, wanted=None):
    if not sources or wanted == set():
        return {}
    inputs = [(root / name, Path(name), text, wanted is None or name in wanted) for name, text in sources.items()]
    files, declarations, scans = {}, {}, {}
    result = defaultdict(list)
    with ProcessPoolExecutor(max_workers=4) as pool:
        run = partial(pool.map, chunksize=16) if len(inputs) > 16 else map
        for (path, *_), (items, symbols, views) in zip(inputs, run(prepare, inputs)):
            if items:
                declarations[path] = items
            if symbols:
                files[path] = symbols
            if views:
                scans[path] = views
        declarations = demote_uncomposed_feature_mounts(declarations, lambda p: sources[p.relative_to(root).as_posix()])
        files = {p: files[p] for p in production_files(files, declarations)}
        constants = Constants(files, declarations)
        checks = [(p.relative_to(root), files[p], views) for p, views in scans.items() if p in files]
        for name, calls in run(partial(scan_file, constants=constants), checks):
            for kind, line in calls:
                result[name, kind].append(line)
    return result


def parse_baseline(text):
    data = json.loads(text)
    if not isinstance(data, dict) or any(
        not isinstance(row, dict) or not row or any(
            kind not in METHODS | {"=="} or type(n) is not int or n < 1 for kind, n in row.items()
        ) for row in data.values()
    ):
        raise ValueError(f"invalid counts in {BASELINE}")
    return Counter({(path, kind): n for path, row in data.items() for kind, n in row.items()})


def admitted(root, ref, current):
    def git(*args):
        return subprocess.check_output(["git", "-C", root, *args], text=True, stderr=subprocess.PIPE)

    base = git("rev-parse", "--verify", "--end-of-options", f"{ref}^{{commit}}").strip()
    if git("ls-tree", "--name-only", base, "--", BASELINE).strip():
        return parse_baseline(git("show", f"{base}:{BASELINE}"))
    paths = git("ls-tree", "-r", "-z", "--name-only", base, "--", "src").split("\0")
    sources = read_blobs(str(root), base, [path for path in paths if path.endswith(".rs")])
    measured = collect(root, sources, {path for path, _ in current})
    return Counter({key: len(lines) for key, lines in measured.items()})


def format_counts(counts):
    data = defaultdict(dict)
    for (path, kind), n in counts.items():
        data[path][kind] = n
    return json.dumps(data, indent=2, sort_keys=True) + "\n"


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--base-ref", default=os.environ.get("TEST_LANE_BASELINE_REF"))
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--measure", action="store_true")
    mode.add_argument("--prune", action="store_true")
    args = parser.parse_args()
    try:
        paths = sorted((ROOT / "src").rglob("*.rs"))
        if not paths:
            raise ValueError("missing Rust source")
        actual = collect(ROOT, {p.relative_to(ROOT).as_posix(): p.read_text(encoding="utf-8") for p in paths})
        counts = Counter({key: len(lines) for key, lines in actual.items()})
        if args.measure:
            print(format_counts(counts), end="")
            return 0
        baseline_path = ROOT / BASELINE
        baseline = parse_baseline(baseline_path.read_text(encoding="utf-8"))
        failures = []
        for key in sorted(actual.keys() | baseline.keys()):
            path, kind = key
            lines = actual.get(key, [])
            if len(lines) > baseline[key]:
                failures.append(f"{path}:{','.join(map(str, lines))} {kind} exceeds baseline {baseline[key]}")
            elif len(lines) < baseline[key]:
                print(f"NOTE: {path} {kind} stale baseline {baseline[key]}, measured {len(lines)}")
        if args.base_ref is not None:
            previous = renamed_counts(ROOT, args.base_ref, admitted(ROOT, args.base_ref, baseline))
            for key in sorted(baseline - previous):
                failures.append(f"{key[0]} {key[1]} baseline increase over {args.base_ref}: {previous[key]} -> {baseline[key]}")
        if args.prune and baseline - counts:
            with TemporaryDirectory(dir=baseline_path.parent) as directory:
                temporary = Path(directory) / baseline_path.name
                temporary.write_text(format_counts(baseline & counts), encoding="utf-8")
                temporary.chmod(baseline_path.stat().st_mode)
                temporary.replace(baseline_path)
    except (OSError, ValueError, RuntimeError, subprocess.CalledProcessError) as error:
        print(f"error string ratchet ERROR: {error}")
        return 1
    print(f"error string ratchet {'FAIL' if failures else 'PASS'}: {counts.total()}/{baseline.total()}")
    if failures:
        print(*failures, sep="\n")
    if baseline - counts and not args.prune:
        print("After removing calls, lower counts with python3 scripts/check_error_string_ratchet.py --prune")
    return int(bool(failures))


if __name__ == "__main__":
    raise SystemExit(main())
