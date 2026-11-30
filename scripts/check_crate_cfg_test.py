#!/usr/bin/env python3
"""Reject new test-only cfg sites in dependency-owned Rust sources."""

from __future__ import annotations

import argparse
from collections import Counter, defaultdict
from dataclasses import dataclass
from hashlib import sha256
import json
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tarfile
import tempfile

if __package__:
    from .ci.rust_test_sources import walk, workspace_lib_roots, workspace_packages
    from .generate_inventory_docs import scan_balanced
    from .rust_cfg import attribute_conditions, cfg_requires_test
    from .rust_lex import CODE, COMMENT, LITERAL, ParseError, StripState, blank_segments, cfg_item_end, lex_segments
else:
    from ci.rust_test_sources import walk, workspace_lib_roots, workspace_packages
    from generate_inventory_docs import scan_balanced
    from rust_cfg import attribute_conditions, cfg_requires_test
    from rust_lex import CODE, COMMENT, LITERAL, ParseError, StripState, blank_segments, cfg_item_end, lex_segments


BASELINE = "scripts/crate_cfg_test_baseline.txt"
INITIAL_BASELINE_SHA256 = "5dab568d5e1a05bd95f936d5d92bb00b500487daae2f2bb4cb031fde701bff0e"
ALLOW = "// cfg-test-in-crate: allow "
CLOSER = {"(": ")", "[": "]", "{": "}"}
CANDIDATE = re.compile(
    r"#\s*(?P<inner>!)?\s*\[\s*cfg\s*\("
    r"|\b(?P<macro>cfg|stringify)\s*!\s*[([{]"
)
NEXT_ATTR = re.compile(r"\s*#\s*\[")
VISIBILITY = r"(?:pub\s*(?:\([^)]*\)\s*)?)?"
IDENT = r"(?:r#)?[^\W\d]\w*"
MODULE = re.compile(r"\s*" + VISIBILITY + rf"mod\s+{IDENT}\s*([;{{])")
ITEM = re.compile(
    r"\s*" + VISIBILITY + r"(?:(?:async|const|unsafe|default)\s+)*"
    r"(?P<head>fn|mod|struct|enum|union|trait|impl|type|static|const|use|extern|macro_rules|macro)\b"
    r"(?!\s*\{)"
)
NEGATED_TEST = re.compile(r"not\s*\(\s*test\s*,?\s*\)")
TEST_WORD = re.compile(r"\btest\b")
HAS_CFG = re.compile(r"\bcfg\b")
HEADER_DELIMITER = re.compile(r"[{;([]")
KEY_TOKEN = re.compile(rf"{IDENT}|\d+|\S")
CFG_ATTRIBUTE = re.compile(r"#\s*\[\s*cfg(?:_attr)?\s*\(")
DELIMITER = re.compile(r"[][(){}]")
MODULE_HEAD = re.compile(rf"\bmod\s+({IDENT})\s*$")
NAMING_GROUP = re.compile(rf"\s*(?:{{|(?:unsafe\s+)?extern\s*{{|(?:::\s*)?(?:{IDENT}\s*::\s*)*{IDENT}\s*!\s*(?:{IDENT}\s*)?[({{\[])")
BODY = re.compile(r"[{;]")
NAME = re.compile(rf"\s*(?:mut\s+)?({IDENT})")
USE_LEAF = re.compile(rf"({IDENT}|\*)\s*(?=[,}};])")
EFFECT = re.compile(
    r"\b(?:ctor|dtor|global_allocator|no_mangle|export_name|link_section|link|used|panic_handler"
    r"|alloc_error_handler|distributed_slice|macro_export)\b"
)
USE_TREE = re.compile(r"\buse\b(?!\s*<)([^;]*);")
TREE_ROOT = re.compile(rf"\s*(?:r#)?(::|{IDENT})")
TRAIT = re.compile(rb"trait\s+(?:r#)?(\w+)")
EXTERN_CRATE = re.compile(rb"extern\s+crate\s+(\w+)(?:\s+as\s+(\w+))?")
EXTERN_PRELUDE = {"::", "std", "core", "alloc", "proc_macro", "test"}
INCLUDE = re.compile(r"\binclude\b")
ODD_INCLUDE = re.compile(r"\binclude\b(?!\s*!\s*\()")
ANY_ATTRIBUTE = re.compile(r"\s*#\s*!?\s*\[")
SPACE = re.compile(r"[\s;]*")
FOREIGN = re.compile(r"\s*(?:unsafe\s+)?extern\s*\{")
GROUPED_USE = re.compile(r"\s*" + VISIBILITY + r"use\b(?=\s*\{)")
EXTERN_FN = re.compile(rf"\s*fn\s+({IDENT})")
CFG_IF_GLOB = re.compile(r"[:{,]\s*\*\s*[;,}]")
FOREIGN_NAME = re.compile(rf"\b(?:fn|static|type)\s+(?:mut\s+)?({IDENT})")
CALL = re.compile(rf"\s*(?:::\s*)?((?:{IDENT}\s*::\s*)*{IDENT})\s*!\s*(?:{IDENT}\s*)?[({{\[]")
SLOT_MACROS = {"thread_local", "std::thread_local", "tokio::task_local"}
CFG_IF_MACROS = {"cfg_if", "cfg_if::cfg_if"}
INCLUDE_MACROS = {"include", "std::include", "core::include"}
MACRO_ROOTS = {"thread_local", "cfg_if", "include", "std", "core", "tokio"}
KNOWN = rb"(?:thread_local|task_local|cfg_if|include|std|core|tokio)"
SHADOWS = re.compile(rb"macro(?:_rules\s*!)?\s*" + KNOWN + rb"\b"), re.compile(rb"as\s+" + KNOWN + rb"\s*[;,}]")
ATTACHABLE = {"fn", "const", "static", "struct", "enum", "type", "mod", "use"}


@dataclass(frozen=True)
class Finding:
    path: str
    line: int
    kind: str
    signature: str
    allowed: bool
    offset: int
    target: int


def crate_inventories(root: Path) -> list:
    crates = root / "crates"
    libraries = [(manifest, lib) for manifest, lib in workspace_lib_roots(root).values()
                 if manifest.is_relative_to(crates)]
    if not libraries:
        raise ValueError("no library crates found under crates/")
    inventories = []
    for manifest, lib in libraries:
        inventory = walk(lib, root, manifest_dir=manifest.parent)
        if inventory.errors:
            raise ValueError("\n".join(inventory.errors))
        inventories.append(inventory)
    return inventories


def outside_test_only(chains) -> bool:
    return any(not any(requires_test(cfg, dependency_test=False) for cfg in chain) for chain in chains)


def crate_sources(root: Path, inventories: list | None = None) -> set[Path]:
    sources = set()
    for inventory in crate_inventories(root) if inventories is None else inventories:
        for path, chains in inventory.file_cfg_texts.items():
            if not path.is_relative_to(root):
                raise ValueError(f"crate source outside worktree: {path}")
            if not path.name.endswith("_tests.rs") and outside_test_only(chains):
                sources.add(path)
    return sources


def requires_test(predicate: str, *, dependency_test: bool = True) -> bool:
    return bool(TEST_WORD.search(predicate)) and cfg_requires_test(
        predicate.strip().removesuffix(","), strict=not dependency_test, dependency_test=dependency_test
    )


def end_group(code: str, opening: int) -> int:
    delimiter = code[opening]
    return scan_balanced(code, opening, delimiter, CLOSER[delimiter])[1]


def target_start(code: str, after: int) -> int:
    while attribute := NEXT_ATTR.match(code, after):
        after = end_group(code, attribute.end() - 1)
    return after


def target_end(code: str, start: int, item: re.Match | None) -> int:
    if item and item["head"] not in {"use", "const", "static", "type"}:
        cursor = start
        while match := HEADER_DELIMITER.search(code, cursor):
            if match[0] in "{;":
                return match.start()
            cursor = end_group(code, match.start())
    try:
        return cfg_item_end(code, start, scan_balanced)
    except ParseError:
        next_line = code.find("\n", start)
        return len(code) if next_line < 0 else next_line


def allowed_lines(source: str) -> set[int]:
    if ALLOW not in source:
        return set()
    state = StripState()
    lines = set()
    for line, text in enumerate(source.splitlines(), 1):
        continued_block = bool(state.block_depth)
        segments = lex_segments(text, state)
        for kind, segment in segments[continued_block:]:
            if kind == COMMENT and segment.startswith(ALLOW) and segment[len(ALLOW):].strip():
                lines.add(line)
    return lines


def normalized(text: str) -> str:
    state = StripState()
    parts = []
    for line in text.splitlines(keepends=True):
        continuing = state.in_string or state.raw_hashes is not None
        for kind, segment in lex_segments(line, state):
            if kind == CODE:
                parts.extend(KEY_TOKEN.findall(segment))
            elif kind == LITERAL:
                if continuing:
                    parts[-1] += segment
                else:
                    parts.append(segment)
            continuing = False
    return " ".join(parts)


def file_findings(path: str, source: str):
    if not HAS_CFG.search(source) or not TEST_WORD.search(source):
        return
    code, comments_removed = blank_segments(source, {COMMENT, LITERAL}, {COMMENT})
    allowances = allowed_lines(source)
    skip_until = 0
    for match in CANDIDATE.finditer(code):
        if match.start() < skip_until:
            continue
        opening = match.end() - 1
        end = end_group(code, opening)
        if match["macro"] == "stringify":
            skip_until = end
            continue
        predicate = comments_removed[opening + 1:end - 1].strip().removesuffix(",").rstrip()
        negated = NEGATED_TEST.fullmatch(predicate)
        test_only = requires_test(predicate)
        if not (negated or test_only):
            continue
        if match["macro"]:
            start, kind, target = len(code), "cfg-bang-test", ""
        else:
            after = re.match(r"\s*\]", code[end:])
            if not after:
                continue
            end += after.end()
            start = target_start(code, end)
            if match["inner"]:
                start, kind, target = len(code), "cfg-not-test" if negated else "cfg-test-item", ""
            elif test_only and (module := MODULE.match(code, start)):
                if module[1] == "{" and requires_test(predicate, dependency_test=False):
                    skip_until = end_group(code, module.end() - 1)
                continue
            else:
                item = ITEM.match(code, start)
                kind = "cfg-not-test" if negated else "cfg-test-item" if item else "cfg-test-statement"
                target = normalized(comments_removed[start:target_end(code, start, item)])
        line = source.count("\n", 0, match.start()) + 1
        signature = normalized(comments_removed[match.start():end])
        if target:
            signature += " " + target
        yield Finding(path, line, kind, signature, line in allowances, match.start(), start)


def keyed(sites) -> dict[str, Finding]:
    counts = Counter()
    found = {}
    for site in sites:
        identity = (site.path, site.kind, site.signature, "allow" if site.allowed else "site")
        counts[identity] += 1
        found[json.dumps((*identity, counts[identity]), ensure_ascii=False)] = site
    return found


def scan(root: Path, inventories: list | None = None) -> dict[str, Finding]:
    return keyed(site for path in sorted(crate_sources(root, inventories))
                 for site in file_findings(path.relative_to(root).as_posix(), path.read_text("utf-8")))


def git(root: Path, *args: str) -> str:
    return subprocess.run(
        ["git", "-C", str(root), *args], capture_output=True, text=True, check=True
    ).stdout


def baseline_rows(text: str) -> set[str]:
    rows = text.splitlines()
    if rows != sorted(set(rows)) or "" in rows:
        raise ValueError("baseline rows must be sorted, nonempty, and unique")
    return set(rows)


def defined_names(code: str, start: int) -> set[str]:
    """Names the target at start can define; `*` and `_` mark a glob and an unnamed definition."""
    item = GROUPED_USE.match(code, start) or ITEM.match(code, start)
    head = item and ("use" if item.re is GROUPED_USE else item["head"])
    group = item or NAMING_GROUP.match(code, start)
    names = []
    if head == "use":
        text = code[item.end():code.find(";", start) + 1]
        names = USE_LEAF.findall(text)
        names += re.findall(IDENT, text) * ("self" in names)
    elif head in ATTACHABLE | {"trait", "union"} or head == "extern" and EXTERN_FN.match(code, item.end()):
        name = (EXTERN_FN if head == "extern" else NAME).match(code, item.end())
        names = [name[1]] if name else []
    elif FOREIGN.match(code, start) and not item:
        opening = code.index("{", start)
        names = FOREIGN_NAME.findall(code[opening:end_group(code, opening)])
    elif group and head != "impl":
        # A macro call or cfg_if branch can define any name it spells.
        opening = (BODY if head else HEADER_DELIMITER).search(code, group.end() if head else group.end() - 1)
        end = opening.start() if opening else len(code)
        names = re.findall(IDENT, code[start:end_group(code, end) if opening and opening[0] != ";" else end])
    return {name.removeprefix("r#") for name in names}


class AttachSource:
    """Where a head file's sites sit, and which names its other test-dependent cfgs define per module."""

    def __init__(self, source: str):
        self.code, comments_removed = blank_segments(source, {COMMENT, LITERAL}, {COMMENT})
        self.blocks = []
        opened = []
        for match in DELIMITER.finditer(self.code):
            if match[0] in CLOSER:
                opened.append(match)
            elif opened:
                start = opened.pop()
                head = self.code[max(self.code.rfind(end, 0, start.start()) for end in ";{}") + 1:start.start()]
                module = MODULE_HEAD.search(head) if start[0] == "{" else None
                self.blocks.append((start.start(), match.start(), module and module[1].removeprefix("r#")))
        self.blocks.sort()
        conditions = defaultdict(list)
        for match in CFG_ATTRIBUTE.finditer(self.code):
            end = end_group(self.code, self.code.index("[", match.start()))
            conditions[target_start(self.code, end)] += attribute_conditions(comments_removed[match.start():end])
        self.effects = set()
        for match in re.finditer(r"#\s*\[", self.code) if EFFECT.search(self.code) else ():
            end = end_group(self.code, match.end() - 1)
            if EFFECT.search(self.code, match.end(), end):
                self.effects.add(target_start(self.code, end))
        gated = {item.end(): cfgs for start, cfgs in conditions.items() if (item := ITEM.match(self.code, start))}
        self.globs = set()
        for match in USE_TREE.finditer(self.code):
            cfgs = gated.get(match.start(1), ())
            if "*" in match[1] and None not in self.enclosing(match.start()) and not (
                    any(map(TEST_WORD.search, cfgs)) and requires_test(f"all({', '.join(cfgs)})")):
                self.globs.add(self.module(match.start()))
        self.conditions, self.definitions = conditions, defaultdict(list)
        self.unknown, self.included, self.shadowed = set(), set(), False
        self.read_items(0, len(self.code), ())
        self.unplaced = {self.module(match.start()) for match in INCLUDE.finditer(self.code)
                         if match.start() not in self.included}
        for match in CFG_ATTRIBUTE.finditer(self.code):
            end = end_group(self.code, self.code.index("[", match.start()))
            if "cfg_attr" in match[0] and re.search(r"\bpath\b", self.code[match.end():end]):
                self.unplaced.add(self.module(match.start()))
        self.production = defaultdict(list)
        for start, cfgs in conditions.items():
            if any(map(TEST_WORD.search, cfgs)) and not requires_test(f"all({', '.join(cfgs)})"):
                module = MODULE.match(self.code, start)
                opening = module.start(1) if module else None
                self.production[self.module(start)].append((defined_names(self.code, start), opening))

    def read_items(self, start: int, end: int, path: tuple[str, ...]):
        """Record what each item of one module body can define outside a test build; an unread item leaves it unknown."""
        while True:
            while attribute := ANY_ATTRIBUTE.match(self.code, start, end):
                start = end_group(self.code, attribute.end() - 1)
            cfgs = self.conditions.get(start, [])
            if SPACE.match(self.code, start, end).end() >= end:
                return
            test_only = bool(cfgs) and requires_test(f"all({', '.join(cfgs)})", dependency_test=False)
            item, call = ITEM.match(self.code, start), CALL.match(self.code, start)
            head = item["head"] if item else "extern" if FOREIGN.match(self.code, start) else None
            head = "use" if GROUPED_USE.match(self.code, start) else head
            macro = "".join(call[1].split()).replace("r#", "") if call and not item else None
            stop = self.item_end(start, end, head, call)
            if stop is None:
                self.unknown.add(path)
                return
            if macro in INCLUDE_MACROS and self.code[call.end() - 1] == "(":
                self.included.add(call.end(1) - len("include"))
            elif not test_only:
                self.record(start, stop, head, macro, cfgs, path)
            start = SPACE.match(self.code, stop, end).end()

    def item_end(self, start: int, end: int, head: str | None, call: re.Match | None) -> int | None:
        if head is None:
            return end_group(self.code, call.end() - 1) if call else None
        while match := HEADER_DELIMITER.search(self.code, start, end):
            if match[0] == ";":
                return match.end()
            start = end_group(self.code, match.start())
            if match[0] == "{" and head not in {"use", "const", "static", "type"}:
                return start
        return None

    def record(self, start: int, stop: int, head: str | None, macro: str | None, cfgs: list, path: tuple[str, ...]):
        text = self.code[start:stop]
        names = set() if head in {"impl", "macro_rules", "macro"} else defined_names(self.code, start)
        foreign = head == "extern" and FOREIGN.match(self.code, start)
        if macro in SLOT_MACROS:
            names = set(re.findall(rf"\bstatic\s+(?:r#)?({IDENT})", text))
        elif macro not in CFG_IF_MACROS | INCLUDE_MACROS | {None}:
            self.unknown.add(path)
        elif foreign and CALL.search(text) or macro and CALL.search(text, CALL.match(text).end()):
            self.unknown.add(path)
        module = MODULE.match(self.code, start) if head == "mod" else None
        if module and module[1] == "{":
            name = NAME.match(self.code, ITEM.match(self.code, start).end())[1].removeprefix("r#")
            self.read_items(module.end(), stop - 1, (*path, name))
        leaves = set(USE_LEAF.findall(text)) if head == "use" else names
        self.shadowed |= bool(leaves & MACRO_ROOTS) and head is not None and text.split() != ["use", "cfg_if::cfg_if;"]
        if macro and CFG_IF_GLOB.search(text):
            names = names | {"*"}
        elif not cfgs:
            names = names - {"*"}
        self.definitions[path].append((names, module is not None or bool(cfgs)))

    def enclosing(self, offset: int) -> list[str | None]:
        return [name for start, end, name in self.blocks if start < offset < end]

    def module(self, offset: int) -> tuple[str, ...]:
        return tuple(filter(None, self.enclosing(offset)))

    def rejection(self, site: Finding, traits: set[str], crates: set[str]) -> str | None:
        item = ITEM.match(self.code, site.target)
        if site.kind != "cfg-test-item" or item and item["head"] == "impl" or None in self.enclosing(site.offset):
            return "e"
        names = defined_names(self.code, site.target)
        if not item or item["head"] not in ATTACHABLE or not names or names & {"*", "_"}:
            return "c"
        path = self.module(site.offset)
        scopes = [(path, names | {"*"}), *((path[:depth], {name}) for depth, name in enumerate(path))]
        around = {start for start, end, _ in self.blocks if start < site.offset < end}
        if any(names & wanted and opening not in around
               for scope, wanted in scopes for names, opening in self.production[scope]):
            return "d"
        if site.target in self.effects:
            return "effect"
        if item["head"] == "use":
            tree = self.code[item.end():self.code.find(";", item.end())]
            if path in self.globs:
                return "glob"
            if traits & {name.removeprefix("r#") for name in re.findall(IDENT, tree)}:
                return "trait"
            if TREE_ROOT.match(tree)[1] in crates:
                return "extern"
        return None


class AttachTree:
    """The head crates' files by effective module, so a site meets every definition an include! can bring beside it."""

    def __init__(self, root: Path, inventories: list):
        self.root, self.sources, self.crates = root, {}, []
        for inventory in inventories:
            files = defaultdict(set)
            for path, chains in inventory.file_cfg_texts.items():
                for outer in inventory.modules[path] if outside_test_only(chains) else ():
                    files[outer].add(path)
            self.crates.append((inventory, files))
        self.traits, self.external, self.shadowed = workspace_names(root)

    def source(self, path: Path) -> AttachSource:
        if path not in self.sources:
            self.sources[path] = AttachSource(path.read_text("utf-8"))
        return self.sources[path]

    def rejection(self, site: Finding) -> str | None:
        path = self.root / site.path
        source = self.source(path)
        reason = source.rejection(site, self.traits, self.external)
        if reason:
            return reason
        names, inner = defined_names(source.code, site.target), source.module(site.offset)
        contexts = [self.context(inventory, files, (*outer, *inner), names)
                    for inventory, files in self.crates for outer in inventory.modules.get(path, ())]
        return min(filter(None, contexts), default=None if contexts else "include")

    def context(self, inventory, files: dict, module: tuple[str, ...], names: set[str]) -> str | None:
        reasons, twins = set(), Counter()
        for depth in range(len(module) + 1):
            for path in files.get(module[:depth], ()):
                source, rest = self.source(path), module[depth:]
                if any(defined & (names | {"*"}) for defined, _ in source.definitions[rest]):
                    reasons.add("d")
                for level, name in enumerate(rest):
                    twins[depth + level] += sum(
                        gated and name in defined for defined, gated in source.definitions[rest[:level]])
                if rest in source.unknown or source.shadowed or self.shadowed:
                    reasons.add("macro")
                if any(rest[:len(place)] == place for place in source.unplaced):
                    reasons.add("include")
        if any(count > 1 for count in twins.values()):
            reasons.add("d")
        if any("include!" in entry for entry in inventory.unreadable):
            reasons.add("include")
        return next((reason for reason in ("d", "macro", "include") if reason in reasons), None)


def workspace_names(root: Path) -> tuple[set[str], set[str], bool]:
    """Trait names any workspace source spells, the path roots that name another crate, and any redefined known macro."""
    def dependencies(table: dict):
        for key, value in table.items():
            if isinstance(value, dict):
                yield from value if key.endswith("dependencies") else dependencies(value)

    traits, crates = set(), EXTERN_PRELUDE | {
        name.replace("-", "_") for _, cargo in workspace_packages(root) for name in dependencies(cargo)}
    shadowed = False
    for path in filter(None, git(root, "ls-files", "-coz", "--exclude-standard", "--", "*.rs").split("\0")):
        text = (root / path).read_bytes() if (root / path).is_file() else b""
        shadowed = shadowed or any(pattern.search(text) for pattern in SHADOWS)
        traits.update(map(bytes.decode, TRAIT.findall(text)))
        crates.update((alias or crate).decode() for crate, alias in EXTERN_CRATE.findall(text))
    return traits, crates - {"self"}, shadowed


def fully_read(inventory) -> bool:
    """Whether the walk followed every file of a crate; only literal `include!(...)` and plain `#[path]` are followed."""
    def odd(text: str) -> bool:
        return ODD_INCLUDE.search(text) is not None and ODD_INCLUDE.search(
            blank_segments(text, {COMMENT, LITERAL})[0]) is not None

    return not inventory.unreadable and not any(odd(path.read_text("utf-8")) for path in inventory.reached)


def base_sites(root: Path, base: str, paths: set[str]) -> tuple[set[str] | None, set[str]]:
    """Files the base tree's crates own (None when that is unproven), and the keys of the given files there."""
    with tempfile.TemporaryDirectory() as scratch:
        archive, tree = Path(scratch, "base.tar"), Path(scratch, "base").resolve()
        git(root, "archive", f"--output={archive}", base, "--", "*.rs", "*.toml")
        shutil.unpack_archive(archive, tree, filter="data")
        # A symlink is not the same file.
        same = [path for path in paths if (tree / path).is_file() and (tree / path).resolve() == tree / path]
        keys = keyed(site for path in same for site in file_findings(path, (tree / path).read_text("utf-8")))
        inventories = crate_inventories(tree)
        if not all(map(fully_read, inventories)):
            return None, set(keys)
        return {path.relative_to(tree).as_posix() for path in crate_sources(tree, inventories)}, set(keys)


def attach_rejections(root: Path, growth: set[str], found: dict[str, Finding], base: str, inventories: list) -> dict[str, str]:
    """Why each added row may not join the baseline; a row left out names a site the cut only brought along."""
    try:
        if git(root, "rev-parse", "--is-shallow-repository").strip() != "false":
            return dict.fromkeys(growth, "base")
        owned, base_keys = base_sites(root, base, {found[row].path for row in growth & found.keys()})
        tree = AttachTree(root, inventories)
    except (OSError, ValueError, tarfile.TarError, subprocess.CalledProcessError) as exc:
        print(f"CFG_TEST_SCAN_FAIL base {getattr(exc, 'stderr', None) or exc}", file=sys.stderr)
        return dict.fromkeys(growth, "base")
    rejected = {}
    for row in growth:
        site = found.get(row)
        if site is None or owned is None or site.path in owned:
            reason = "a"
        elif site.allowed or row not in base_keys:
            reason = "b"
        else:
            reason = tree.rejection(site)
        if reason:
            rejected[row] = reason
    return rejected


def check(root: Path, found: dict[str, Finding], base_ref: str | None, inventories: list | None = None) -> int:
    baseline = baseline_rows((root / BASELINE).read_text("utf-8"))
    base = git(root, "rev-parse", "--verify", f"{'HEAD^1' if base_ref is None else base_ref}^{{commit}}").strip()
    base_has_baseline = git(root, "ls-tree", base, "--", BASELINE)
    growth = set()
    if base_has_baseline:
        growth = baseline - baseline_rows(git(root, "show", f"{base}:{BASELINE}"))
    else:
        digest = sha256("".join(row + "\n" for row in sorted(baseline)).encode("utf-8")).hexdigest()
        if digest != INITIAL_BASELINE_SHA256:
            print(f"CFG_TEST_BASELINE_FAIL initial baseline differs from approved snapshot ({digest})")
            return 1

    rejected = dict.fromkeys(growth, "base")
    if growth and base_ref is not None:
        rejected = attach_rejections(root, growth, found, base, inventories or crate_inventories(root))
    if attached := len(growth) - len(rejected):
        print(f"CFG_TEST_BASELINE_ATTACHED rows={attached}")
    growth &= rejected.keys()
    for row in sorted(growth):
        print(f"CFG_TEST_BASELINE_FAIL added row {row}")
        path = re.match(r'\["([^"]*)"', row)
        site = f"{found[row].path}:{found[row].line}" if row in found else f"{path[1] if path else BASELINE}:0"
        if base_ref is not None:
            print(f"attach_rejected={rejected[row]} {site}")
    stale = baseline - found.keys()
    for row in sorted(stale):
        print(f"CFG_TEST_BASELINE_FAIL stale row {row}")
    fresh = [site for key, site in found.items() if key not in baseline - growth]
    for site in fresh:
        print(f"CFG_TEST_IN_CRATE {site.path}:{site.line} {site.kind}")
    print(f"CFG_TEST_IN_CRATE_SUMMARY baseline={len(baseline)} sites={len(found)} "
          f"new={len(fresh)} baseline_growth={len(growth)} baseline_stale={len(stale)}")
    return int(bool(fresh or growth or stale))


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--root", type=Path, default=Path.cwd(), help="worktree or source archive to scan")
    parser.add_argument("--base-ref", help="Git base for the no-growth check (HEAD^1 when omitted, with no row attached)")
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--list", action="store_true", help="list all findings without a baseline")
    mode.add_argument("--snapshot", action="store_true", help="print baseline keys without editing the baseline")
    args = parser.parse_args()
    try:
        root = args.root.resolve()
        inventories = crate_inventories(root)
        found = scan(root, inventories)
        if args.snapshot:
            for row in sorted(found):
                print(row)
        elif args.list:
            for site in found.values():
                print(f"CFG_TEST_IN_CRATE {site.path}:{site.line} {site.kind} {site.signature}")
        else:
            return check(root, found, args.base_ref, inventories)
    except (OSError, ValueError, subprocess.CalledProcessError) as exc:
        print(f"CFG_TEST_SCAN_FAIL {getattr(exc, 'stderr', None) or exc}", file=sys.stderr)
        return 2
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
