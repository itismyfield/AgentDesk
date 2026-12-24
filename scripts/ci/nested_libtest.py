#!/usr/bin/env python3
"""Audit ignored libtest subprocesses and bind inherited output to its parent."""
from __future__ import annotations

import argparse
from functools import cached_property
import hashlib
import json
from pathlib import Path
import re
import sys

ROOT = Path(__file__).resolve().parents[2]
REL = Path("scripts/ci/nested_libtest_declarations.json")
sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from rust_lex import CODE, COMMENT, LITERAL, StripState, lex_segments
sys.path.insert(0, str(Path(__file__).resolve().parent))
import rust_test_sources as sources

MODES = {"inherited", "null", "captured", "file", "piped"}
ID = re.compile(r"\w+(?:::\w+)+\Z")
MODULE_EDGE = re.compile(r"(?<![A-Za-z_])(?:mod(?=\s|/[/*])(?!\s+[A-Za-z_][A-Za-z0-9_]*\s*\{)"
                         r"(?:\s+[A-Za-z_][A-Za-z0-9_]*\s*;)?|include\s*[!/])")


def _object(pairs):
    result = {}
    for key, value in pairs:
        if key in result:
            raise ValueError(f"duplicate declaration key: {key}")
        result[key] = value
    return result


def _source(value):
    if not isinstance(value, str) or not value.startswith("src/") or not value.endswith(".rs") \
            or ".." in Path(value).parts:
        raise ValueError(f"invalid declaration source: {value!r}")


def declarations(root: Path, path: Path | None = None) -> list[dict]:
    payload = json.loads((path or root / REL).read_text(), object_pairs_hook=_object)
    if not isinstance(payload, dict) or set(payload) != {"schema", "children"} \
            or type(payload["schema"]) is not int or payload["schema"] != 1 \
            or not isinstance(payload["children"], list):
        raise ValueError("nested libtest declarations require schema 1 and children list")
    seen = set()
    for child in payload["children"]:
        if not isinstance(child, dict) or set(child) != {"id", "source", "platform", "parents", "calls"}:
            raise ValueError("invalid nested libtest child fields")
        name = child["id"]
        if not isinstance(name, str) or not ID.fullmatch(name) or name in seen:
            raise ValueError(f"invalid or duplicate nested child: {name!r}")
        seen.add(name)
        _source(child["source"])
        parents, calls = child["parents"], child["calls"]
        if child["platform"] not in {"linux", "windows"} or not isinstance(parents, list) \
                or any(not isinstance(p, str) or not ID.fullmatch(p) or p == name for p in parents) \
                or len(set(parents)) != len(parents) or not isinstance(calls, list) or not calls:
            raise ValueError(f"invalid child platform, parents or calls: {name}")
        keys = set()
        for call in calls:
            if not isinstance(call, dict) or set(call) != {"source", "function", "stdout", "sha256", "ignored_args"}:
                raise ValueError(f"invalid call fields: {name}")
            _source(call["source"])
            if not isinstance(call["function"], str) or not re.fullmatch(r"\w+", call["function"]) \
                    or call["stdout"] not in MODES or not isinstance(call["sha256"], str) \
                    or not re.fullmatch(r"[0-9a-f]{64}", call["sha256"]) \
                    or type(call["ignored_args"]) is not int or call["ignored_args"] < 1:
                raise ValueError(f"invalid call declaration: {name}")
            key = call["source"], call["function"]
            if key in keys:
                raise ValueError(f"duplicate child call: {name} {key}")
            keys.add(key)
        inherited = any(call["stdout"] == "inherited" for call in calls)
        if bool(parents) != inherited:
            raise ValueError(f"only inherited children require exact parents: {name}")
    return payload["children"]


def inherited_pairs(root: Path, path: Path | None = None) -> tuple[tuple[str, str], ...]:
    return tuple(sorted((parent, child["id"]) for child in declarations(root, path)
                        for parent in child["parents"]))


def validate_execution(root: Path, expected: set[str], executed: set[str],
                       path: Path | None = None) -> list[str]:
    parents: dict[str, set[str]] = {}
    for parent, child in inherited_pairs(root, path):
        parents.setdefault(child, set()).add(parent)
    return [f"nested child {child} executed without a declared parent both expected and executed"
            for child, owners in sorted(parents.items())
            if child in executed and not (owners & expected & executed)]


def functions(text: str) -> tuple[dict, list[int]]:
    """Lexical function bounds and exact --ignored literals, excluding comments/prose."""
    state, masked, clean, markers, offset = StripState(), [], [], [], 0
    for line in text.splitlines(keepends=True):
        for kind, value in lex_segments(line, state):
            masked.append(value if kind == CODE else " " * len(value))
            clean.append(value if kind != COMMENT else " " * len(value))
            if kind == LITERAL and value == '"--ignored"':
                markers.append(offset)
            offset += len(value)
    masked, clean = "".join(masked), "".join(clean)
    found = {}
    for match in re.finditer(r"\bfn\s+(\w+)\s*(?:<[^;{}]*>)?\s*\(", masked):
        start = masked.find("{", match.end())
        if start < 0 or ";" in masked[match.end():start]:
            continue
        depth, end = 1, start + 1
        while depth and end < len(masked):
            depth += (masked[end] == "{") - (masked[end] == "}")
            end += 1
        if depth:
            raise ValueError(f"unbalanced Rust function: {match.group(1)}")
        body = clean[match.start():end]
        compact_state, tokens = StripState(), []
        for line in body.splitlines(keepends=True):
            for kind, value in lex_segments(line, compact_state):
                if kind == CODE:
                    tokens.append(re.sub(r"\s+", "", value))
                elif kind == LITERAL:
                    tokens.append(value)
        compact = "".join(tokens)
        found[match.start(), end] = {
            "function": match.group(1), "sha256": hashlib.sha256(compact.encode()).hexdigest(),
            "compact": compact, "start": match.start(), "end": end,
        }
    return found, markers


class SourceCache:
    def __init__(self, root: Path):
        self.root, self.texts, self.bounds, self.tokens = root, {}, {}, {}

    def text(self, rel: str) -> str:
        if rel not in self.texts:
            self.texts[rel] = (self.root / rel).read_text()
        return self.texts[rel]

    def has_ignored(self, rel: str, *, retain: bool) -> bool:
        cached = rel in self.texts
        if '"--ignored"' in self.text(rel):
            return True
        if not cached and not retain:
            del self.texts[rel]
        return False

    def functions(self, rel: str) -> tuple[dict, list[int]]:
        if rel not in self.bounds:
            self.bounds[rel] = functions(self.text(rel))
        return self.bounds[rel]

    def rust_tokens(self, rel: str) -> list:
        if rel not in self.tokens:
            self.tokens[rel] = sources.rust_tokens(self.text(rel))
        return self.tokens[rel]


def own_attributes(tokens: list, function_start: int) -> list[list[str]]:
    cursor = next(index for index, token in enumerate(tokens) if token.start == function_start) - 1
    while cursor >= 0 and tokens[cursor].value in {"async", "unsafe", "const", "pub"}:
        cursor -= 1
    attributes = []
    while cursor >= 0 and tokens[cursor].value == "]":
        end, depth = cursor, 1
        cursor -= 1
        while cursor >= 0 and depth:
            depth += (tokens[cursor].value == "]") - (tokens[cursor].value == "[")
            cursor -= 1
        if depth or cursor < 0 or tokens[cursor].value != "#":
            break
        attributes.append([token.value for token in tokens[cursor + 2:end]])
        cursor -= 1
    return attributes


def _transport(compact: str) -> str:
    if re.search(r"\.stdout\((?:std::process::)?Stdio::null\(\)\)", compact):
        return "null"
    if re.search(r"\.stdout\((?:std::process::)?Stdio::piped\(\)\)", compact):
        return "piped"
    if ".stdout(out.try_clone().unwrap())" in compact and "File::create(" in compact:
        return "file"
    if ".stdout(" in compact and ".stdout(Stdio::inherit())" not in compact \
            and ".stdout(std::process::Stdio::inherit())" not in compact:
        raise ValueError("unclassified child stdout expression")
    return "captured" if ".output()" in compact else "inherited"


def source_calls(root: Path, cache: SourceCache | None = None, *,
                 retain: frozenset[str] = frozenset()) -> dict[tuple[str, str], dict]:
    cache, found = cache or SourceCache(root), {}
    for path in sorted((root / "src").rglob("*.rs")):
        rel = path.relative_to(root).as_posix()
        if not cache.has_ignored(rel, retain=rel in retain):
            continue
        bounds, markers = cache.functions(rel)
        for marker in markers:
            containers = [item for (start, end), item in bounds.items() if start < marker < end]
            if not containers:
                raise ValueError(f"--ignored literal outside an audited function: {path}")
            owner = min(containers, key=lambda item: item["end"] - item["start"])
            key = rel, owner["function"]
            record = found.setdefault(key, {"sha256": owner["sha256"], "ignored_args": 0,
                                            "stdout": _transport(owner["compact"])})
            record["ignored_args"] += 1
    return found


def names_child(compact: str, text: str, name: str) -> bool:
    literal = json.dumps(name)
    if literal in compact:
        return True
    for match in re.finditer(r"concat!\(([^()]*)\)", compact):
        values = re.findall(r'"(?:[^"\\]|\\.)*"', match.group(1))
        if values and "".join(json.loads(value) for value in values) == name:
            return True
    for match in re.finditer(r"\bconst\s+(\w+)\s*:[^;=]+=\s*" + re.escape(literal) + r"\s*;", text):
        if re.search(r"\b" + re.escape(match.group(1)) + r"\b", compact):
            return True
    leaf = name.rsplit("::", 1)[1]
    return (json.dumps("{parent}::" + leaf) in compact
            and 'CHILD.rsplit_once("::harness::")' in compact
            and bool(re.search(r'const\s+CHILD\s*:[^;=]+=\s*concat!\(module_path!\(\),\s*'
                               + re.escape(json.dumps("::" + leaf)) + r'\);', text)))


def through_last_module_edge(text: str) -> str:
    end = 0
    for edge in MODULE_EDGE.finditer(text):
        if not edge.group().endswith(";"):
            return text
        end = edge.end()
    return text[:end]


class _Library:
    def __init__(self, root: Path, manifest: Path, lib_root: Path, declared: frozenset[Path]):
        def read(path):
            text = path.read_text("utf-8")
            return text if path in declared else through_last_module_edge(text)

        inventory = sources.walk(lib_root, root, manifest_dir=manifest.parent, read=read)
        self.linux = sources.platform_split(inventory, "linux", sources.default_features(manifest.parent))[0]
        self.tests = inventory.tests

    @cached_property
    def tests_by_site(self) -> dict[str, set[str]]:
        index = {}
        for test, locations in self.tests.items():
            for site, _ in locations:
                index.setdefault(site, set()).add(test)
        return index


def check(root: Path, path: Path | None = None) -> list[str]:
    children = declarations(root, path)
    retain = frozenset(item["source"] for child in children for item in (child, *child["calls"]))
    declared_files = frozenset((root / rel).resolve() for rel in retain)
    libraries = [_Library(root, manifest, lib_root, declared_files)
                 for manifest, lib_root in sources.workspace_lib_roots(root).values()]
    errors = []
    cache = SourceCache(root)
    calls, declared = source_calls(root, cache, retain=retain), {}
    for child in children:
        name = child["id"]
        bounds, _ = cache.functions(child["source"])
        owners = [lib for lib in libraries
                  if child["source"] in {site.rsplit(":", 1)[0] for site, _ in lib.tests.get(name, ())}]
        library = owners[0] if len(owners) == 1 else libraries[0]
        if len(owners) != 1:
            errors.append(f"child inventory source differs from declaration: {name}")
        definitions = [item for item in bounds.values() if item["function"] == name.rsplit("::", 1)[1]]
        if len(definitions) != 1:
            errors.append(f"missing or ambiguous child definition: {name}")
        else:
            attributes = own_attributes(cache.rust_tokens(child["source"]), definitions[0]["start"])
            if not any(attr and attr[0] == "ignore" for attr in attributes):
                errors.append(f"child definition is not ignored: {name}")
            if child["platform"] == "windows" and ["cfg", "(", "windows", ")"] not in attributes:
                errors.append(f"excluded child lacks cfg(windows): {name}")
        if child["platform"] == "linux" and name not in library.linux:
            errors.append(f"child absent from inventory: {name}")
        actual_parents = set()
        for call in child["calls"]:
            if call["stdout"] != "inherited":
                continue
            call_text = cache.text(call["source"])
            owners, _ = cache.functions(call["source"])
            for owner in owners.values():
                if owner["function"] == call["function"]:
                    site = f"{call['source']}:{call_text[:owner['start']].count(chr(10)) + 1}"
                    actual_parents.update(library.tests_by_site.get(site, ()))
        if set(child["parents"]) != actual_parents:
            errors.append(f"declared parents do not match inherited test call owners: {name}")
        for parent in child["parents"]:
            if parent not in library.tests:
                errors.append(f"parent absent from inventory: {parent}")
        for call in child["calls"]:
            key = call["source"], call["function"]
            call_text = cache.text(call["source"])
            owners, _ = cache.functions(call["source"])
            if not any(owner["function"] == call["function"] and names_child(owner["compact"], call_text, name)
                       for owner in owners.values()):
                errors.append(f"declared child is not named by its spawn function: {name} {key}")
            value = {field: call[field] for field in ("sha256", "stdout", "ignored_args")}
            if key in declared:
                if any(declared[key][field] != value[field] for field in ("sha256", "stdout")):
                    errors.append(f"conflicting call declarations: {key}")
                declared[key]["ignored_args"] += value["ignored_args"]
            else:
                declared[key] = value
    for key in sorted(calls.keys() | declared.keys()):
        if calls.get(key) != declared.get(key):
            errors.append(f"nested subprocess source audit differs: {key}: actual={calls.get(key)} declared={declared.get(key)}")
    return errors


def main(argv=None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("command", choices=("check",))
    parser.add_argument("--root", type=Path, default=ROOT)
    args = parser.parse_args(argv)
    try:
        errors = check(args.root.resolve())
    except (OSError, ValueError, KeyError, TypeError) as error:
        errors = [str(error)]
    for error in errors:
        print(f"ERROR nested-libtest: {error}", file=sys.stderr)
    if not errors:
        print("NESTED_LIBTEST_OK")
    return int(bool(errors))


if __name__ == "__main__":
    raise SystemExit(main())
