"""Project the router test module tree into the upper crate."""
from __future__ import annotations

import collections
import dataclasses
import json
from pathlib import Path
import re
import subprocess

from tree_sitter import Language, Parser
import tree_sitter_rust


ROOT = Path(__file__).resolve().parents[2]
OUT = ROOT / "target/mem-upper-router"
ROUTER = ("services", "discord", "router")
FACADE = "agentdesk::router_upper_measure"
PARSER = Parser(Language(tree_sitter_rust.language()))
BASE = "8267227b0d561b34f6022aa2898156a0a74dc03d"
CHANGED = set()


def grouped(body):
    attrs = []
    for item in body.named_children:
        if item.type == "attribute_item":
            attrs.append(item.text.decode())
        elif item.type not in {"line_comment", "block_comment"}:
            yield item, attrs
            attrs = []


def split_cfg(value):
    depth = 0
    start = 0
    for i, char in enumerate(value):
        depth += (char == "(") - (char == ")")
        if char == "," and depth == 0:
            yield value[start:i].strip()
            start = i + 1
    if value[start:].strip():
        yield value[start:].strip()


def eval_cfg(expr, test, feature):
    if expr.startswith(("any(", "all(", "not(")):
        kind, body = expr.split("(", 1)
        values = [eval_cfg(arg, test, feature) for arg in split_cfg(body[:-1])]
        if kind == "not":
            return not values[0]
        return {"any": any, "all": all}[kind](values)
    if expr in {"unix", "test", "windows"}:
        return {"unix": True, "test": test, "windows": False}[expr]
    match = re.fullmatch(r'(\w+)\s*=\s*"([^"]+)"', expr)
    if match:
        key, value = match.groups()
        return {
            "feature": feature and value == "test-support",
            "target_os": value == "linux",
            "target_family": value == "unix",
            "target_arch": value == "x86_64",
            "target_pointer_width": value == "64",
        }.get(key, False)
    return False


def active(attrs, test, feature):
    return all(
        eval_cfg(attr[6:-2], test, feature) for attr in attrs if attr.startswith("#[cfg(")
    )


@dataclasses.dataclass
class Module:
    path: tuple
    file: Path
    body: object
    directory: Path
    attrs: list
    declaration: object = None
    original_path: str | None = None
    children: dict = dataclasses.field(default_factory=dict)
    test_children: dict = dataclasses.field(default_factory=dict)

    def items(self):
        return grouped(self.body)


def parse_file(path):
    relative = path.relative_to(ROOT).as_posix()
    source = (
        subprocess.check_output(["git", "show", f"{BASE}:{relative}"], cwd=ROOT)
        if relative in CHANGED else path.read_bytes()
    )
    return PARSER.parse(source).root_node


def direct_module(parent, declaration, attrs):
    name = declaration.child_by_field_name("name").text.decode()
    body = declaration.child_by_field_name("body")
    path = parent.path + (name,)
    explicit = next(
        (re.search(r'"([^"]+)"', a).group(1) for a in attrs if a.startswith("#[path")),
        None,
    )
    if body is not None:
        directory = parent.directory / (explicit or name)
        return Module(path, parent.file, body, directory, attrs, declaration, explicit)
    if explicit:
        home = parent.directory if parent.declaration is not None and is_inline(parent) else parent.file.parent
        file = (home / explicit).resolve()
        directory = file.parent
    else:
        flat = parent.directory / f"{name}.rs"
        index = parent.directory / name / "mod.rs"
        file = flat if flat.is_file() else index
        directory = parent.directory / name
    if not file.is_file():
        raise FileNotFoundError(f"{parent.file}:{declaration.start_point.row+1} -> {file}")
    return Module(path, file, parse_file(file), directory, attrs, declaration, explicit)


def walk_modules(parent, recurse, tests=False):
    for item, attrs in parent.items():
        if item.type != "mod_item" or not active(attrs, True, True):
            continue
        path = parent.path + (name_of(item),)
        if not tests and not recurse(path):
            continue
        child = direct_module(parent, item, attrs)
        is_test = not active(attrs, False, True)
        if tests or is_test:
            parent.test_children[child.path[-1]] = child
            walk_modules(child, lambda _: False, tests=True)
        else:
            parent.children[child.path[-1]] = child
            if recurse(child.path):
                walk_modules(child, recurse)


def root_module(file):
    return Module((), file, parse_file(file), file.parent, [])


def use_leaves(node, prefix=()):
    kind = node.type
    if kind == "use_list":
        for child in node.named_children:
            yield from use_leaves(child, prefix)
    elif kind == "scoped_use_list":
        path = node.child_by_field_name("path")
        listing = node.child_by_field_name("list")
        stem = tuple(path.text.decode().split("::")) if path else ()
        yield from use_leaves(listing, prefix + stem)
    elif kind == "use_wildcard":
        stem = node.text.decode().removesuffix("::*")
        yield prefix + tuple(stem.split("::")) + ("*",) if stem != "*" else prefix + ("*",), "*"
    elif kind == "use_as_clause":
        stem = tuple(node.child_by_field_name("path").text.decode().split("::"))
        yield prefix + stem, node.child_by_field_name("alias").text.decode()
    else:
        stem = tuple(node.text.decode().split("::"))
        if stem == ("self",) and prefix:
            yield prefix, prefix[-1]
        else:
            yield prefix + stem, stem[-1]


def visibility(n):
    return next((a.text.decode() for a in n.named_children if a.type == "visibility_modifier"), "")


def name_of(n):
    name = n.child_by_field_name("name")
    return name.text.decode() if name is not None else ""


def aliases(module):
    for node, attrs in module.items():
        if node.type == "use_declaration" and active(attrs, True, True):
            for path, name in use_leaves(node.child_by_field_name("argument")):
                yield name, path, node, attrs


def add_alias(output, path, name, vis="pub"):
    if name == "*":
        output.append(f"{vis} use " + "::".join(path) + ";")
    else:
        val = "::".join(path)
        rename = f" as {name}" if path[-1] != name else ""
        output.append(f"{vis} use {val}{rename};")


def is_inline(module):
    return module.declaration.child_by_field_name("body") is not None


def walk_tree(module, key):
    for child in getattr(module, key).values():
        yield child
        yield from walk_tree(child, key)


def router_test_inventory(router):
    out = []
    seen = set()
    for host in [router, *walk_tree(router, "children")]:
        for attach in host.test_children.values():
            for t in [attach, *walk_tree(attach, "test_children")]:
                span = t.body if is_inline(t) else None
                count = sum(
                    item.type == "function_item"
                    and active(attrs, True, True)
                    and any(re.match(r"#\[\s*(?:\w+::)*test(?:\s*\(|\])", a) for a in attrs)
                    for item, attrs in t.items()
                )
                identity = (t.file, span.start_byte if span else 0)
                if identity in seen:
                    raise ValueError(f"duplicate test module source {identity}")
                seen.add(identity)
                out.append({
                    "module": "::".join(t.path), "file": str(t.file.relative_to(ROOT)),
                    "line": (t.declaration.start_point.row + 1) if span else 1,
                    "inline": bool(span), "tests": count, "attached": t is attach,
                })
    return out


def shell(module, statements):
    title = module.path[-1]
    body = "\n".join("    " + line if line else "" for line in statements)
    return f'#[path = {json.dumps(str(module.directory))}]\npub mod {title} {{\n{body}\n}}'


def emit_test(module):
    if is_inline(module):
        attrs = "\n".join(a for a in module.attrs if not a.startswith("#[path"))
        code = module.declaration.text.decode()
        return f'{attrs}\n{code}'
    if module.original_path or not any(
        not is_inline(c) and c.original_path is None for c in module.test_children.values()
    ):
        vis = visibility(module.declaration)
        return f'#[path = {json.dumps(str(module.file))}]\n{vis} mod {module.path[-1]};'
    vis = visibility(module.declaration)
    return f'{vis} mod {module.path[-1]};'


def package_aliases(module):
    return {
        name: path for name, path, _, attrs in aliases(module)
        if path[0].startswith("adk_") and active(attrs, True, True)
    }


def main():
    CHANGED.update(
        subprocess.check_output(["git", "diff", "--name-only", BASE, "--", "src"],
                                cwd=ROOT, text=True).splitlines()
    )
    OUT.mkdir(parents=True, exist_ok=True)
    plan_file = Path(__file__).with_name("projection.json")
    plan = json.loads(plan_file.read_text()) if plan_file.exists() else {}
    bindings = plan.get("bindings", {})
    product_routes = set(plan.get("product_routes", []))
    shells = set(plan.get("shells", []))
    covered = {"services::discord", "::".join(ROUTER), "services::observability", "services::tui_o"}
    product_routes.update(covered)
    root = root_module(ROOT / "src/lib.rs")
    walk_modules(root, lambda path: (
        path in {ROUTER[:1], ROUTER[:2]} or path[:3] == ROUTER
        or "::".join(path) in product_routes or "::".join(path) in shells
    ))
    services = root.children["services"]
    discord = services.children["discord"]
    router = discord.children["router"]
    inventory = router_test_inventory(router)
    (OUT / "inventory.json").write_text(json.dumps(inventory, indent=2, ensure_ascii=False) + "\n")

    def emit_product(module):
        key = "::".join(module.path)
        projected = module.path[1:] if module.path[0] == "services" else module.path
        lines = []
        if key in product_routes:
            lines.append(f"pub use {FACADE}::{'::'.join(projected)}::*;")
        mapped_names = {binding["name"] for binding in bindings.get(key, [])}
        for name, path, _, attrs in aliases(module):
            if (name == "serenity" and path == ("poise", "serenity_prelude")
                    and name not in mapped_names and active(attrs, True, True)):
                add_alias(lines, path, name)
        for binding in bindings.get(key, []):
            add_alias(lines, tuple(binding["path"].split("::")), binding["name"], binding.get("vis", "pub"))
        for child in (*module.children.values(), *(module.test_children.values() if module.path[:3] != ROUTER else ())):
            child_key = "::".join(child.path)
            if (
                child.path == ROUTER
                or child.path[:3] == ROUTER
                or child_key in product_routes
                or child_key in shells
            ):
                lines.extend(emit_product(child).splitlines())
        if module.path[:3] == ROUTER:
            for attach in module.test_children.values():
                lines.extend(emit_test(attach).splitlines())
        return shell(module, lines)

    root_lines = []
    for name, path in package_aliases(root).items():
        add_alias(root_lines, path, name)
    root_lines.append("pub use agentdesk::*;")
    service_lines = []
    for name, path in package_aliases(services).items():
        add_alias(service_lines, path, name)
    service_lines.extend(emit_product(discord).splitlines())
    for child in (*services.children.values(), *services.test_children.values()):
        key = "::".join(child.path)
        if child.path != ROUTER[:2] and (key in product_routes or key in shells):
            service_lines.extend(emit_product(child).splitlines())
    for binding in bindings.get("services", []):
        add_alias(service_lines, tuple(binding["path"].split("::")), binding["name"])
    root_lines.extend(shell(services, service_lines).splitlines())
    for child in (*root.children.values(), *root.test_children.values()):
        key = "::".join(child.path)
        if key != "services" and (key in product_routes or key in shells):
            root_lines.extend(emit_product(child).splitlines())
    for binding in bindings.get("", []):
        add_alias(root_lines, tuple(binding["path"].split("::")), binding["name"])
    (OUT / "upper.rs").write_text("\n".join(root_lines) + "\n")
    print(f'Attached units: {sum(x["attached"] for x in inventory)}; '
          f'test source modules: {len(inventory)}; '
          f'external tests: {sum(x["tests"] for x in inventory if not x["inline"])}; '
          f'inline tests: {sum(x["tests"] for x in inventory if x["inline"])}')


if __name__ == "__main__":
    main()
