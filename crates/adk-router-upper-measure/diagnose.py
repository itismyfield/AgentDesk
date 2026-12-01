"""Count rustc diagnostics and turn source-resolved diagnostics into a projection plan."""
from __future__ import annotations

from collections import Counter
import json
from pathlib import Path
import re
import sys

from expose import load_plan, save_plan
from index import Decl, External, Index, clean_path, crate_name, parent_module
import prepare as p


FOCUS = ("E0603", "E0616", "E0624", "E0425")
MISSING_CODES = {"E0405", "E0412", "E0422", "E0425", "E0433"}
SCOPED = {"scoped_identifier", "scoped_type_identifier"}
MISSING_NAME = re.compile(r"(?:cannot find|could not find|failed to resolve: use of undeclared) [^\x60]*`([^`]+)`")
QUOTED = re.compile(r"`([^`]+)`")
LEGAL_PATH = re.compile(r"(?:[A-Za-z_]\w*::)*[A-Za-z_]\w*")
QUALIFIED = re.compile(r"(?:[A-Za-z_]\w*\s*::\s*)+[A-Za-z_]\w*")


def error_messages(file):
    with file.open() as f:
        for line in f:
            packet = json.loads(line)
            if packet.get("reason") == "compiler-message":
                msg = packet["message"]
                if msg["level"] == "error":
                    yield packet["target"]["name"], msg


def relative(path):
    file = (p.ROOT / path).resolve()
    return file.relative_to(p.ROOT).as_posix() if file.is_relative_to(p.ROOT) else path


def spans(message):
    for span in message["spans"]:
        yield span
    for child in message["children"]:
        yield from spans(child)


def symbol_paths(node, name):
    candidates = set()
    while node:
        if node.type == "use_declaration":
            for path, alias in p.use_leaves(node.child_by_field_name("argument")):
                if name in path or alias == name:
                    candidates.add(path)
                    if name in path:
                        candidates.add(path[:path.index(name) + 1])
            break
        if node.type in SCOPED:
            text = node.text.decode()
            if LEGAL_PATH.fullmatch(text):
                path = clean_path(text)
                if name in path:
                    candidates.add(path)
                    candidates.add(path[:path.index(name) + 1])
        if node.type in {"source_file", "declaration_list", "function_item", "impl_item"}:
            break
        node = node.parent
    yield from sorted(candidates, key=lambda path: (-len(path), path))


def norm_paths(path):
    stem = ("agentdesk", "router_upper_measure")
    if path[:len(stem)] == stem:
        rest = path[len(stem):]
        if rest and rest[0] in {"discord", "observability", "tui_o"}:
            return ("crate", "services") + rest
        return ("crate",) + rest
    return path


class Plan:
    def __init__(self, index, state, stage):
        self.index = index
        self.state = state
        self.stage = stage
        self.new = Counter()
        self.evidence = ""
        self.blocked = Counter()

    def open(self, d, reason):
        if d.key in self.state["open"] or (d.visibility == "pub" and not d.test_only):
            return
        crate = crate_name(d.module)
        if crate != "agentdesk":
            cargo = p.ROOT / "crates" / crate.replace("_", "-") / "Cargo.toml"
            if 'test-support =' not in cargo.read_text():
                self.blocked[(d.key, "crate without test-support")] += 1
                return
        if d.kind == "macro_definition":
            self.blocked[(d.key, "private macro requires separate export")] += 1
            return
        self.state["open"][d.key] = dict(
            key=d.key, crate=crate, module=list(d.module.path),
            source=d.file, line=d.line, name=d.name, owner=d.owner,
            kind=d.kind, visibility=d.visibility, category=d.category, stage=self.stage,
            reason=reason, evidence=self.evidence, test_only=d.test_only,
        )
        self.new[d.category] += 1

    def ensure_route(self, module, wrapper=False):
        if module is None:
            return False
        crate = crate_name(module)
        if crate == "agentdesk" and module.path[:2] == ("services", "platform"):
            self.blocked[("::".join(module.path), "sealed platform")] += 1
            return False
        if crate == "agentdesk" and module.path == ("services",):
            return False
        for length in range(1, len(module.path) + 1):
            subpath = module.path[:length]
            if crate == "agentdesk" and subpath == ("services",):
                continue
            parent = self.index.module(crate, subpath[:-1])
            modules, _, _ = self.index.scan(parent)
            d = modules[subpath[-1]]
            self.open(d, "product module needed to address a diagnosed symbol")
            if crate == "agentdesk":
                if length == 1 or subpath[:1] == ("services",) and length == 2:
                    val = "::".join(subpath)
                    if val not in self.state["facade"]:
                        self.state["facade"].append(val)
                if wrapper:
                    val = "::".join(subpath)
                    if val not in self.state["product_routes"]:
                        self.state["product_routes"].append(val)
        return True

    def ensure_shell(self, module):
        if module.path[:3] == p.ROUTER:
            return
        shells = self.state.setdefault("shells", [])
        for length in range(1, len(module.path) + 1):
            key = "::".join(module.path[:length])
            if key not in shells:
                shells.append(key)

    def product_path(self, resolved):
        if isinstance(resolved, External):
            return resolved.path
        if isinstance(resolved, p.Module):
            d = None
            module = resolved
        else:
            d = resolved
            module = d.module
        crate = crate_name(module)
        if crate == "agentdesk" and self.is_attached(module):
            return ("crate",) + module.path + ((d.name,) if d else ())
        if not module.path and crate == "agentdesk":
            if d is None:
                return ("agentdesk",)
            if d.visibility == "pub" and not d.test_only:
                return ("agentdesk", d.name)
            self.open(d, "directly referenced by an upper test")
            if d.name not in self.state["facade"]:
                self.state["facade"].append(d.name)
            return (p.FACADE, d.name)
        if not self.ensure_route(module):
            return None
        if crate == "agentdesk":
            parts = (p.FACADE,) + (module.path[1:] if module.path[0] == "services" else module.path)
        else:
            parts = (crate,) + module.path
        if d is not None:
            self.open(d, "directly referenced by an upper test")
            return parts + (d.name,)
        return parts

    def is_attached(self, module):
        return (
            crate_name(module) == "agentdesk"
            and module.path[:3] == p.ROUTER
            and getattr(module, "test_only", False)
            and (module.file.as_posix() in self.attached_files or "::".join(module.path) in self.inline_modules)
        )

    @property
    def attached_files(self):
        return {
            (p.ROOT / item["file"]).as_posix() for item in self.inventory if not item["inline"]
        }

    @property
    def inline_modules(self):
        return {item["module"] for item in self.inventory if item["inline"]}

    def bind(self, scope, name, target):
        if not name or name == "*" or self.is_attached(scope):
            return False
        target_path = self.product_path(target)
        if not target_path:
            return False
        if isinstance(target, p.Module) and target.path == scope.path + (name,) and (
            crate_name(target) == crate_name(scope)
        ):
            if self.is_attached(target):
                return False
            self.ensure_route(target, wrapper=True)
            return True
        if isinstance(target, Decl) and target.owner:
            # The receiver/type is already present. Only its member is missing.
            return True
        if isinstance(target, Decl) and target.kind == "macro_definition":
            return False
        if crate_name(scope) != "agentdesk":
            return True
        self.ensure_shell(scope)
        name_path = "::".join(scope.path)
        choices = self.state["bindings"].setdefault(name_path, [])
        entry = {"name": name, "path": "::".join(target_path)}
        if isinstance(target, Decl) and self.is_attached(target.module):
            entry["vis"] = target.visibility or "pub(super)"
        if isinstance(target, p.Module) and self.is_attached(target):
            entry["vis"] = p.visibility(target.declaration) or "pub(super)"
        if not any(x["name"] == name for x in choices):
            choices.append(entry)
        return True

    def bind_path(self, scope, path):
        path = norm_paths(path)
        found = self.index.old_path(scope, path)
        if found is None:
            return False
        name = path[-1]
        first = path[0]
        root = self.index.root(crate_name(scope))
        if len(path) > 1:
            boundary = self.index.old_path(scope, path[:-1])
            if isinstance(boundary, p.Module):
                if self.is_attached(boundary):
                    return False
                return self.bind(boundary, name, found)
            if isinstance(boundary, Decl) and isinstance(found, Decl) and found.owner:
                self.open(found, "private method/associated item used by an upper test")
                return True
            if isinstance(boundary, External):
                base = self.index.old_path(scope, (first,))
                if isinstance(base, External) and base.path != (first,):
                    host = scope
                    while self.is_attached(host):
                        host = parent_module(self.index, host)
                    return self.bind(host, first, base)
                return False
        if first in {"crate", "self", "super"} or len(path) > 1:
            return False
        if isinstance(found, Decl) and found.module.path == scope.path and self.is_attached(scope):
            return False
        # Resolve the original implicit import from the upper test's nearest product parent.
        original = scope
        while self.is_attached(scope):
            scope = parent_module(self.index, scope)
        if scope is not original:
            return self.bind(scope, name, found)
        return self.bind(scope, name, found)


def diagnostic_paths(index, message, name, span):
    msg = message["message"]
    file = relative(span["file_name"])
    if (p.ROOT / file).is_file():
        ast = index.ast(p.ROOT / file)
        point = (span["line_start"] - 1, span["column_start"] - 1)
        node = ast.named_descendant_for_point_range(point, point)
        yield from symbol_paths(node, name)
    # In a macro invocation the Rust grammar gives us flat tokens, not scoped nodes.
    for line in span.get("text", []):
        lo, hi = line["highlight_start"] - 1, line["highlight_end"] - 1
        for match in QUALIFIED.finditer(line["text"]):
            if match.start() >= hi or match.end() <= lo:
                continue
            parts = clean_path(match[0])
            if name in parts:
                yield parts
                if parts[-1] != name:
                    yield parts[:parts.index(name) + 1]
    module = re.search(r"in module `([^`]+)`", msg)
    if module and LEGAL_PATH.fullmatch(module[1]) and LEGAL_PATH.fullmatch(name):
        yield clean_path(module[1]) + (name,)
    for value in QUOTED.findall(msg):
        if LEGAL_PATH.fullmatch(value):
            path = clean_path(value)
            if path[-1] == name and len(path) > 1:
                yield path
    yield (name,)


def maybe_open_member(plan, name, owner, code, message):
    i = plan.index
    kind = {"E0616": "field", "E0451": "field", "E0624": "method"}.get(code)
    for span in spans(message):
        file = relative(span["file_name"])
        result = i.current_decl(file, span["line_start"], name)
        if result and result.kind == kind:
            plan.open(result, f"{code} compiler diagnostic")
            return True
    if owner:
        owner = owner.split("<", 1)[0].split("::")[-1]
    matches = i.search(name, owner=owner, kind=kind)
    if len(matches) == 1:
        plan.open(matches[0], f"{code} compiler diagnostic")
        return True
    return False


def diagnose(plan, code, message):
    msg = message["message"]
    quote = QUOTED.findall(msg)
    if code == "E0451" and len(quote) >= 2:
        hits = [maybe_open_member(plan, name, quote[-1], code, message) for name in quote[:-1]]
        if all(hits):
            return True
    if code in {"E0616", "E0624", "E0451"}:
        owner = quote[1] if len(quote) > 1 else None
        if quote and maybe_open_member(plan, quote[0], owner, code, message):
            return True
    macro_imports = {"json": ("serde_json", "json"), "async_trait": ("async_trait", "async_trait")}
    attempted = False
    primary = [s for s in message["spans"] if s["is_primary"]]
    if not primary:
        return False
    for span in primary:
        path = relative(span["file_name"])
        scope = plan.index.scope(path, span["line_start"])
        if scope is None and path.endswith("target/mem-upper-router/upper.rs"):
            scope = plan.index.root("agentdesk")
        if scope is None:
            continue
        if code == "NO_CODE" and quote[:1] and quote[0] in macro_imports:
            host = scope
            while plan.is_attached(host):
                host = parent_module(plan.index, host)
            if plan.bind(host, quote[0], External(macro_imports[quote[0]])):
                attempted = True
                continue
        label = span.get("label") or ""
        names = QUOTED.findall(label)
        if code in MISSING_CODES:
            m = MISSING_NAME.search(msg)
            if m:
                names = [m.group(1)]
        if not names:
            names = quote[:1]
        if code == "E0432":
            names = [clean_path(n)[-1] for n in names[:1]]
        elif code == "E0603":
            names = quote[:1]
        elif code not in MISSING_CODES:
            continue
        for name in names[:1]:
            for path_candidate in diagnostic_paths(plan.index, message, name, span):
                if plan.bind_path(scope, path_candidate):
                    attempted = True
                    break
    return attempted


def main():
    stage = sys.argv[1]
    prepare_state = "--plan" in sys.argv[2:]
    counts = Counter()
    sample = {}
    for target, msg in error_messages(p.OUT / f"{stage}.jsonl"):
        code = (msg.get("code") or {}).get("code", "NO_CODE")
        counts[target, code] += 1
        sample.setdefault((target, code), msg["message"])
    target_totals = Counter()
    for (target, code), n in sorted(counts.items()):
        target_totals[target] += n
        print(f"{target:26} {code:9} {n:5}  {sample[target,code][:120]}")
    print(f"Totals: {dict(target_totals)}")
    if not prepare_state:
        return

    i = Index()
    i.router_sources()
    plan = Plan(i, load_plan(), stage)
    plan.inventory = json.loads((p.OUT / "inventory.json").read_text())
    if not plan.state["open"]:
        router = i.module("agentdesk", p.ROUTER)
        plan.stage = "r0-bootstrap"
        plan.evidence = "feature-gated entrance required by upper module projection"
        plan.ensure_route(router, wrapper=True)
        plan.stage = stage
    unresolved = Counter()
    mapped = Counter()
    for target, msg in error_messages(p.OUT / f"{stage}.jsonl"):
        code = (msg.get("code") or {}).get("code", "NO_CODE")
        primary = next((s for s in msg["spans"] if s["is_primary"]), None)
        if primary is not None:
            plan.evidence = f"{code} {relative(primary['file_name'])}:{primary['line_start']}"
        else:
            plan.evidence = code
        if target == "adk_router_upper_measure" and diagnose(plan, code, msg):
            mapped[code] += 1
        else:
            unresolved[(target, code, msg["message"])] += 1
    print("New proposed source declarations:", dict(plan.new))
    print("Mapped diagnostics:", dict(mapped))
    for (target, code, msg), n in unresolved.most_common(24):
        print(f"Unresolved {n:4} {target:25} {code:9} {msg[:115]}")
    for (symbol, reason), n in plan.blocked.most_common(12):
        print(f"Blocked {n:4} {reason:35} {symbol}")
    save_plan(plan.state)
    (p.OUT / f"{stage}.unresolved.json").write_text(json.dumps(
        [{"target": target, "code": code, "message": msg, "count": n}
         for (target, code, msg), n in unresolved.most_common()], indent=2
    ) + "\n")


if __name__ == "__main__":
    main()
