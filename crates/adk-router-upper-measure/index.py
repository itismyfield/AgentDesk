"""Resolve diagnostic names to original Rust declarations and imports."""
from __future__ import annotations

from collections import defaultdict
from dataclasses import dataclass
from difflib import SequenceMatcher
from functools import cache
import re
import subprocess
import tomllib

import prepare as p


BASE = p.BASE
ITEMS = {
    "const_item", "enum_item", "function_item", "macro_definition", "mod_item",
    "static_item", "struct_item", "trait_item", "type_item", "union_item",
}


@dataclass
class Decl:
    module: p.Module
    node: object
    attrs: list
    name: str
    kind: str
    owner: str = ""

    @property
    def file(self):
        return self.module.file.relative_to(p.ROOT).as_posix()

    @property
    def line(self):
        return self.node.start_point.row + 1

    @property
    def visibility(self):
        return p.visibility(self.node)

    @property
    def test_only(self):
        return not p.active(self.attrs, False, True) or getattr(self.module, "test_only", False)

    @property
    def key(self):
        return f"{self.file}:{self.line}:{self.owner + '::' if self.owner else ''}{self.name}"

    @property
    def category(self):
        if self.test_only:
            return "cfg(test) 훅·픽스처"
        if self.visibility:
            return "pub(super)/pub(crate)/pub(in)"
        if self.kind == "field":
            return "비공개 필드"
        if self.kind == "method":
            return "비공개 메서드"
        if self.kind == "mod_item":
            return "비공개 모듈"
        return "비공개 함수·타입·상수 등"


@dataclass(frozen=True)
class External:
    path: tuple


def crate_name(module):
    return getattr(module, "crate", "agentdesk")


def cfg_attributes(node):
    current = node.prev_named_sibling
    attrs = []
    while current and current.type in {"attribute_item", "line_comment", "block_comment"}:
        if current.type == "attribute_item":
            attrs.append(current.text.decode())
        current = current.prev_named_sibling
    return list(reversed(attrs))


class Index:
    def __init__(self):
        self.changed = set(
            subprocess.check_output(["git", "diff", "--name-only", BASE, "--", "src", "crates"],
                                    cwd=p.ROOT, text=True).splitlines()
        )
        self.modules = {}
        self.members = {}
        self.decls = {}
        self.attached_by_file = defaultdict(list)
        self.macros = defaultdict(list)
        cargo = tomllib.loads((p.ROOT / "Cargo.toml").read_text())
        self.external = {
            x.replace("-", "_") for key in ("dependencies", "dev-dependencies") for x in cargo[key]
        } | {
            x.replace("-", "_") for dep in cargo["target"].values()
            for x in dep.get("dependencies", {})
        } | {"core", "std", "alloc", "serde_json", "libc", "anyhow"}
        self.roots = {"agentdesk": p.ROOT / "src/lib.rs"}
        for directory in (p.ROOT / "crates").glob("adk-*"):
            if directory.name == "adk-router-upper-measure":
                continue
            manifest = tomllib.loads((directory / "Cargo.toml").read_text())
            self.roots[directory.name.replace("-", "_")] = (directory / manifest["lib"]["path"]).resolve()

    @cache
    def source(self, rel):
        if rel in self.changed:
            return subprocess.check_output(["git", "show", f"{BASE}:{rel}"], cwd=p.ROOT)
        return (p.ROOT / rel).read_bytes()

    @cache
    def ast(self, f):
        return p.PARSER.parse(self.source(f.relative_to(p.ROOT).as_posix())).root_node

    def root(self, crate):
        if (crate, ()) not in self.modules:
            file = self.roots[crate]
            self.modules[crate, ()] = p.Module((), file, self.ast(file), file.parent, [])
            self.modules[crate, ()].crate = crate
        return self.modules[crate, ()]

    def child(self, parent, node, attrs):
        file = p.direct_module(parent, node, attrs)
        if not p.is_inline(file):
            file.body = self.ast(file.file)
        file.crate = crate_name(parent)
        file.test_only = getattr(parent, "test_only", False) or not p.active(attrs, False, True)
        return file

    def scan(self, module):
        key = (crate_name(module), module.path)
        if key in self.members:
            return self.members[key]
        children = {}
        items = defaultdict(list)
        imports = defaultdict(list)
        self.members[key] = children, items, imports
        for node, attrs in module.items():
            if not p.active(attrs, True, True):
                continue
            if node.type in ITEMS:
                name = p.name_of(node)
                if not name:
                    continue
                d = Decl(module, node, attrs, name, node.type)
                items[name].append(d)
                self.decls[d.key] = d
                if node.type == "macro_definition":
                    self.macros[name].append(d)
                if node.type == "mod_item":
                    children[name] = d
            elif node.type == "use_declaration":
                for path, name in p.use_leaves(node.child_by_field_name("argument")):
                    imports[name].append(path)
            elif node.type == "impl_item":
                if node.child_by_field_name("trait") is not None:
                    continue
                ty = node.child_by_field_name("type")
                body = node.child_by_field_name("body")
                if ty is None or body is None:
                    continue
                owner = ty.text.decode().split("<", 1)[0].split("::")[-1]
                for member, mattrs in p.grouped(body):
                    name = p.name_of(member)
                    if not name or not p.active(mattrs, True, True):
                        continue
                    kind = "method" if member.type == "function_item" else "associated"
                    d = Decl(module, member, attrs + mattrs, name, kind, owner)
                    items[f"{owner}::{name}"].append(d)
                    self.decls[d.key] = d
        for variants in list(items.values()):
            for d in variants:
                if d.kind not in {"struct_item", "union_item"}:
                    continue
                body = d.node.child_by_field_name("body")
                if body is None or body.type != "field_declaration_list":
                    continue
                for member, mattrs in p.grouped(body):
                    if member.type != "field_declaration" or not p.active(mattrs, True, True):
                        continue
                    name = p.name_of(member)
                    field = Decl(module, member, d.attrs + mattrs, name, "field", d.name)
                    items[f"{d.name}::{name}"].append(field)
                    self.decls[field.key] = field
        return self.members[key]

    def module(self, crate, path):
        key = (crate, path)
        if key in self.modules:
            return self.modules[key]
        if not path:
            return self.root(crate)
        parent = self.module(crate, path[:-1])
        if parent is None:
            return None
        children, _, _ = self.scan(parent)
        d = children.get(path[-1])
        if d is None:
            return None
        try:
            mod = self.child(parent, d.node, d.attrs)
        except FileNotFoundError:
            return None
        self.modules[key] = mod
        return mod

    def router_sources(self):
        def walk(module):
            self.attached_by_file[str(module.file.relative_to(p.ROOT))].append(module)
            children, _, _ = self.scan(module)
            for name in children:
                child = self.module("agentdesk", module.path + (name,))
                if child:
                    walk(child)

        router = self.module("agentdesk", p.ROUTER)
        walk(router)
        self.attached_by_file["target/mem-upper-router/upper.rs"] = []
        upper = p.OUT / "upper.rs"
        if upper.exists():
            # Associate diagnostics in generated source with their original logical modules.
            emitted = p.root_module(upper)
            def scan_generated(host):
                for node, attrs in host.items():
                    if node.type != "mod_item" or node.child_by_field_name("body") is None:
                        continue
                    child = p.direct_module(host, node, attrs)
                    self.attached_by_file["target/mem-upper-router/upper.rs"].append(child)
                    scan_generated(child)
            scan_generated(emitted)

    def scope(self, file, line):
        modules = self.attached_by_file.get(file, [])
        containing = [
            m for m in modules
            if m.body.start_point.row + 1 <= line <= m.body.end_point.row + 1
        ]
        if not containing:
            return None
        result = max(containing, key=lambda m: len(m.path))
        if file.endswith("target/mem-upper-router/upper.rs"):
            return self.module("agentdesk", result.path)
        return result

    def old_path(self, module, path, seen=frozenset()):
        if not path:
            return module
        name, *tail_list = path
        tail = tuple(tail_list)
        crate = crate_name(module)
        if name == "crate":
            return self.old_path(self.root(crate), tail, seen)
        if name == "self":
            return self.old_path(module, tail, seen)
        if name == "super":
            return self.old_path(self.module(crate, module.path[:-1]), tail, seen)
        visit = (crate, module.path, path)
        if visit in seen:
            return None
        seen = seen | {visit}
        children, items, imports = self.scan(module)
        if name in children:
            child = self.module(crate, module.path + (name,))
            if child is not None:
                return self.old_path(child, tail, seen)
        if name in items:
            if not tail:
                return items[name][0]
            member = items.get(f"{name}::{tail[0]}")
            if member and len(tail) == 1:
                return member[0]
        for target in imports[name]:
            resolved = self.old_path(module, target + tail, seen)
            if resolved is not None:
                return resolved
        if name in self.roots:
            return self.old_path(self.root(name), tail, seen) or External(path)
        if name in self.external:
            return External(path)
        for target in imports["*"]:
            stem = target[:-1]
            if stem and stem[0] in self.external and stem[0] not in self.roots:
                continue
            resolved = self.old_path(module, stem + path, seen)
            if resolved is not None:
                return resolved
        return None

    def search(self, name, owner=None, kind=None):
        return [
            d for d in self.decls.values() if d.name == name
            and (owner is None or d.owner == owner)
            and (kind is None or d.kind == kind)
        ]

    @cache
    def line_map(self, file):
        old = self.source(file).splitlines()
        current = (p.ROOT / file).read_bytes().splitlines()
        blocks = SequenceMatcher(None, old, current, autojunk=False).get_matching_blocks()
        return {right + i + 1: left + i + 1 for left, right, size in blocks for i in range(size)}

    def current_decl(self, file, line, name):
        candidates = [d for d in self.decls.values() if d.file == file and d.name == name]
        if len(candidates) == 1:
            return candidates[0]
        if not candidates:
            return None
        if file in self.changed:
            line = self.line_map(file).get(line, line)
        matching = [d for d in candidates if d.line == line]
        return matching[0] if len(matching) == 1 else None


def parent_module(index, module):
    if not module.path:
        return module
    return index.module(crate_name(module), module.path[:-1])


def clean_path(path):
    return tuple(re.split(r"\s*::\s*", path.strip().removeprefix("::")))
