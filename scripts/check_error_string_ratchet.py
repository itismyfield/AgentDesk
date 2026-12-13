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

from generate_inventory_docs import is_test_file, scan_balanced, test_only_module_files
from ci.rust_include_reads import read_blobs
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
CONSTANT = re.compile(r"\b(pub(?:\s*\([^)]*\))?\s+)?(?:const|static)\s+(\w+)\s*:\s*")
IMPORT = re.compile(r"\buse\s+([^;]+);")
SYNTAX = re.compile(r"\w+|==|=>|::|->|!=|&&|\|\||\S")
CAPTURE = re.compile(r"(?<!\{)\{(\w+)(?=[:}])")
BINDING = re.compile(
    r"(?:\blet\s+(?:mut\s+)?(\w+)\s*(?::[^=;{}!]+)?|(?:^|(?<=[;{}]))\s*(\w+))\s*=(?!=|>)"
)
PARAM = re.compile(r"\b(\w+)\s*:\s*(?:&\s*(?:'\w+\s*)?(?:mut\s+)?)?(?:\w+\s*::\s*)*(\w*Error|String|str)\b")
PATTERN = re.compile(r"(?:Err|Some)\s*\(\s*(?:ref\s+)?(?:mut\s+)?(\w+)\s*\)")
ERROR_CLOSURE = re.compile(r"\(\s*(?:async\s+)?(?:move\s+)?\|\s*(?:mut\s+)?(\w+)\s*(?::\s*([^|]+))?\|")


def production_views(path: Path, text: str):
    views = blank_segments(text, {COMMENT, LITERAL}, {COMMENT})
    code = _production_text(path, parsed=RustSource(text, views, views[0].splitlines()))
    for attr in TEST.finditer(code):
        end = cfg_item_end(code, attr.start(), scan_balanced)
        code = code[:attr.start()] + re.sub(r"[^\n]", " ", code[attr.start():end]) + code[end:]
    return code, views[1]


def exported_constants(item):
    path, text = item
    if not any(m[1] for m in CONSTANT.finditer(text)):
        return []
    code, _ = production_views(path, text)
    return [(m[2], bool(STRING_TYPE.match(code, m.end()))) for m in CONSTANT.finditer(code) if m[1]]


def sites(path: Path, text: str, exported):
    if not ("==" in text or any(method in text for method in METHODS)):
        return
    if "err" not in text and "Err" not in text:
        return
    code, literals = production_views(path, text)
    if not ("==" in code or any(method in code for method in METHODS)):
        return
    yield from classifications(code, literals, exported)


def classifications(code, literals, exported):
    matches = list(match_lines(SYNTAX, code))
    words = [m[0] for m, _ in matches] + [""] * 4
    starts = [m.start() for m, _ in matches] + [len(code)]
    positions = {offset: i for i, offset in enumerate(starts)}
    pairs, parents, stack = {}, {}, []
    for i, word in enumerate(words):
        if word in ("(", "{", "["):
            if stack:
                parents[i] = stack[-1]
            stack.append(i)
        elif word in (")", "}", "]") and stack:
            opened = stack.pop()
            pairs[opened] = i
            pairs[i] = opened

    def boundary(i, stops):
        while i < len(matches) and words[i] not in stops:
            i = max(i, pairs.get(i, i)) + 1
        return i

    string_constants = {m[2] for m in CONSTANT.finditer(code) if STRING_TYPE.match(code, m.end())}
    for names in IMPORT.findall(code):
        string_constants.update(exported.intersection(re.findall(r"\w+", names)))
    bindings = defaultdict(list)
    ends = [len(matches)]

    def bind(name, end, error=True, string=False):
        bindings[name].append((end, error or bool(ERROR_NAME.fullmatch(name)), string))

    def binding(name):
        for end, error, string in reversed(bindings.get(name, ())):
            if i < end:
                return error, string
        return bool(ERROR_NAME.fullmatch(name)), name in string_constants

    def is_error(name):
        return binding(name)[0]

    def gap(j):
        return literals[starts[j] + len(words[j]):starts[j + 1]].strip()

    def string_value(j):
        if words[j - 1] == "::":
            return words[j] in exported or words[j] in string_constants
        if words[j] == ")" and j in pairs:
            opening = pairs[j]
            if words[opening - 2:opening] == ["format", "!"]:
                return True
            if words[opening - 2] == ".":
                method = words[opening - 1]
                return method in STRING_METHODS or method in CONVERSIONS and string_value(opening - 3)
        return binding(words[j])[1]

    def string_operand(j):
        return bool(STRING_LITERAL.match(gap(j))) or string_value(j)

    def derived(j):
        word = words[j]
        if word != ")":
            if words[j - 1] == ".":
                return bool(ERROR_NAME.fullmatch(word)) or word in {"message", "detail"} and derived(j - 2)
            return is_error(word)
        opening = pairs.get(j)
        if opening is None:
            return False
        method = words[opening - 1]
        if words[opening - 2] == ".":
            return method in {"err", "unwrap_err", "expect_err"} or method in CONVERSIONS and derived(opening - 3)
        if words[opening - 2:opening] == ["format", "!"]:
            if any(is_error(name) for name in CAPTURE.findall(gap(opening))):
                return True
            comma = opening + 1
            while comma < j:
                end = boundary(comma + 1, {",", ")"})
                if end > comma + 1 and derived(end - 1):
                    return True
                comma = end
            return False
        return (not method.isidentifier() or method in {"if", "return"}) and j > opening + 1 and derived(j - 1)

    assignments = {}
    for match in BINDING.finditer(code):
        start = positions[match.end() - 1] + 1
        end = boundary(start, {";", "}"})
        if words[end] == ";":
            assignments[end] = (match[1] or match[2], start)
    for i, (_, line) in enumerate(matches):
        word = words[i]
        if word == "{":
            ends.append(pairs.get(i, ends[-1]))
        elif word == "}" and len(ends) > 1:
            ends.pop()
        elif word == "fn":
            body = boundary(i + 1, {"{", ";"})
            if words[body] == "{":
                for name, typ in PARAM.findall(code[starts[i]:starts[body]]):
                    bind(name, pairs.get(body, ends[-1]), typ.endswith("Error"), typ in {"String", "str"})
        elif word in {"Err", "Some"} and (pattern := PATTERN.match(code, starts[i])):
            opening = i + 1
            while opening in parents and words[pairs[opening] + 1] not in {"if", "=>", "="}:
                parent = parents[opening]
                if words[parent] != "(" or parent not in pairs:
                    break
                opening = parent
            after = pairs[opening] + 1
            if word == "Err" and words[after] in ("if", "=>"):
                arrow = boundary(after, {"=>", "}", ")"})
                end = arrow
                if words[arrow] == "=>":
                    body = arrow + 1
                    end = pairs[body] if words[body] == "{" and body in pairs else boundary(body, {",", "}"})
                bind(pattern[1], end)
            elif words[after] == "=":
                stop = boundary(after + 1, {"{", ";", "else", "&&"})
                end = ends[-1]
                if words[i - 2] in {"if", "while"} or words[opening - 2] in {"if", "while"}:
                    body = boundary(stop, {"{", ";"})
                    end = pairs.get(body, end)
                bind(pattern[1], end, word == "Err" or derived(stop - 1), word == "Some" and string_value(stop - 1))
        elif word in {"map_err", "is_err_and", "inspect_err", "or_else", "unwrap_or_else"}:
            opening = i + 1
            if opening in pairs and (closure := ERROR_CLOSURE.match(code, starts[opening])):
                bind(closure[1], pairs[opening], string=bool(STRING_TYPE.fullmatch((closure[2] or "").strip())))
        elif i in assignments:
            name, start = assignments[i]
            bind(name, ends[-1], i > start and derived(i - 1), string_operand(i - 1))
        elif word in METHODS and words[i - 1] == "." and words[i + 1] == "(" and derived(i - 2):
            argument = boundary(i + 2, {",", ")"}) - 1
            if string_value(i - 2) or string_operand(argument):
                yield word, line
        elif word == "==":
            end = boundary(i + 1, {"||", "&&", ",", ";", ")", "}", "{", "=>"})
            left, right = i - 1, end - 1
            if (derived(left) or right > i and derived(right)) and (string_operand(left) or string_operand(right)):
                yield word, line


def scan_file(item, exported):
    path, text = item
    return path.as_posix(), list(sites(path, text, exported))


def collect(root, sources, wanted=None):
    candidates = [Path(name) for name in sources]
    if not candidates or wanted == set():
        return {}
    parents = [root / name for name, text in sources.items() if re.search(r"\bmod\s+\w+\s*;", text)]
    excluded = set()
    if parents:
        excluded = test_only_module_files(
            [root / path for path in candidates], all_files=parents,
            read_text_fn=lambda p: sources[p.relative_to(root).as_posix()],
        )
    files = [(p, sources[p.as_posix()]) for p in candidates
             if root / p not in excluded and not is_test_file(p)
             and "tests" not in p.parts and not p.name.endswith("_test.rs")]
    result = defaultdict(list)
    with ProcessPoolExecutor(max_workers=4) as pool:
        run = partial(pool.map, chunksize=16) if len(files) > 16 else map
        strings, other = set(), set()
        for declarations in run(exported_constants, files):
            for name, is_string in declarations:
                (strings if is_string else other).add(name)
        if wanted is not None:
            files = [item for item in files if item[0].as_posix() in wanted]
        for name, calls in run(partial(scan_file, exported=strings - other), files):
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


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--base-ref", default=os.environ.get("TEST_LANE_BASELINE_REF"))
    parser.add_argument("--measure", action="store_true")
    args = parser.parse_args()
    try:
        paths = sorted((ROOT / "src").rglob("*.rs"))
        if not paths:
            raise ValueError("missing Rust source")
        actual = collect(ROOT, {p.relative_to(ROOT).as_posix(): p.read_text(encoding="utf-8") for p in paths})
        if args.measure:
            data = defaultdict(dict)
            for (path, kind), lines in actual.items():
                data[path][kind] = len(lines)
            print(json.dumps(data, indent=2, sort_keys=True))
            return 0
        baseline = parse_baseline((ROOT / BASELINE).read_text(encoding="utf-8"))
        failures = []
        for key in sorted(actual.keys() | baseline.keys()):
            path, kind = key
            lines = actual.get(key, [])
            if len(lines) > baseline[key]:
                failures.append(f"{path}:{','.join(map(str, lines))} {kind} exceeds baseline {baseline[key]}")
            elif len(lines) < baseline[key]:
                failures.append(f"{path} {kind} stale baseline {baseline[key]}, measured {len(lines)}")
        if args.base_ref is not None:
            previous = admitted(ROOT, args.base_ref, baseline)
            for key in sorted(baseline - previous):
                failures.append(f"{key[0]} {key[1]} baseline increase over {args.base_ref}: {previous[key]} -> {baseline[key]}")
    except (OSError, ValueError, RuntimeError, subprocess.CalledProcessError) as error:
        print(f"error string ratchet ERROR: {error}")
        return 1
    print(f"error string ratchet {'FAIL' if failures else 'PASS'}: {sum(map(len, actual.values()))}/{baseline.total()}")
    if failures:
        print(*failures, sep="\n")
        print(f"After removing calls, lower counts with python3 scripts/check_error_string_ratchet.py --measure > {BASELINE}")
    return int(bool(failures))


if __name__ == "__main__":
    raise SystemExit(main())
