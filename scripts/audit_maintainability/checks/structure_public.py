import re

from .service_server_backflow import USE_TREE, _use_paths

CORE = {
    ("services", name)
    for name in ("discord", "provider", "session_host", "turn_orchestrator", "tui_o", "routines")
} | {("server", "routes"), ("services", "discord", "inflight")}
ITEMS = {"fn", "struct", "enum", "union", "trait", "type", "const", "static", "mod", "macro"}
ALIAS = re.compile(r"\s+as\s+((?:r#)?[A-Za-z_]\w*)")
CLOSING = {"<": ">", "(": ")", "[": "]", "{": "}"}


def track_nesting(nested, token, raw):
    value = token.value
    if token.kind != "punct" or (value == ">" and token.start > 0 and raw[token.start - 1] == "-"):
        return
    if nested and value == nested[-1]:
        nested.pop()
    elif value in CLOSING:
        nested.append(CLOSING[value])


def body_start(tokens, start, kind, raw):
    nested = []
    in_where = False
    for cursor in range(start, len(tokens)):
        token = tokens[cursor]
        if not nested:
            if token.kind == "ident" and token.value == "where" and not raw.startswith("r#", token.start):
                in_where = True
            if token.kind == "punct" and (token.value in {"{", ";"}
                    or (token.value == "(" and kind == "struct" and not in_where)):
                return cursor
        track_nesting(nested, token, raw)
    return None


def impl_type(tokens, raw):
    nested, segments = [], []
    for token in tokens:
        if not nested:
            if token.kind == "ident":
                if not raw.startswith("r#", token.start):
                    if token.value == "for":
                        return None
                    if token.value == "where":
                        break
                segments.append(token.value)
            elif token.kind == "punct" and token.value == ":":
                segments.append(":")
        track_nesting(nested, token, raw)
    if segments[:2] == [":", ":"]:
        segments = segments[2:]
    if len(segments) % 3 != 1 or any(
            segments[index:index + 2] != [":", ":"] for index in range(1, len(segments), 3)):
        return None
    return tuple(segments[::3])


def collect(tokens, metadata, node, public, raw, code, resolve_export):
    offsets = {token.start: index for index, token in enumerate(tokens)}
    module_scopes = {}
    for owner, scope in metadata.values() if isinstance(metadata, dict) else metadata:
        module_scopes.setdefault(owner, scope)
    values = [token.value for token in tokens]

    def entry(owner):
        return public.setdefault(node(owner), {"names": set(), "globs": set()})

    bodies = {}
    for index, token in enumerate(tokens):
        owner, scope = metadata[index]
        if scope != module_scopes[owner] or token.kind != "ident":
            continue
        if token.value not in {"impl", "struct", "union"}:
            continue
        if token.value == "impl" and index and values[index - 1] not in {"}", ";", "]", "{", "unsafe"}:
            continue
        if token.value != "impl" and values[max(0, index - 1):index] != ["pub"]:
            continue
        opening = body_start(tokens, index + (1 if token.value == "impl" else 2), token.value, raw)
        if opening is None or values[opening] not in {"{", "("}:
            continue
        name = impl_type(tokens[index + 1:opening], raw) if token.value == "impl" else values[index + 1]
        if name and values[opening] == "(" and token.value == "struct":
            nested, position = [], 0
            for cursor in range(opening + 1, len(tokens)):
                item = tokens[cursor]
                if not nested:
                    if item.kind == "punct":
                        if item.value == ")":
                            break
                        if item.value == ",":
                            position += 1
                    elif item.kind == "ident" and item.value == "pub" and values[cursor + 1:cursor + 2] != ["("]:
                        entry(owner).setdefault("members", set()).add((name, "field", str(position)))
                track_nesting(nested, item, raw)
            continue
        if name and values[opening] == "{":
            bodies[(owner, (*scope, tokens[opening].start))] = (name, token.value)

    for index, token in enumerate(tokens):
        if token.kind != "ident" or token.value != "pub":
            continue
        owner, scope = metadata[index]
        member = bodies.get((owner, scope))
        if (scope != module_scopes[owner] and member is None) or values[index + 1:index + 2] in (["("], ["use"]):
            continue
        if member and member[1] in {"struct", "union"}:
            field = values[index + 1:index + 3]
            if len(field) == 2 and field[1] == ":":
                entry(owner).setdefault("members", set()).add((member[0], "field", field[0]))
            continue
        for cursor in range(index + 1, len(tokens) - 1):
            kind, name = values[cursor:cursor + 2]
            if kind == "static" and name == "mut":
                if cursor + 2 < len(tokens) and tokens[cursor + 2].kind == "ident":
                    entry(owner).setdefault("declarations", set()).add(("value", values[cursor + 2]))
                break
            if kind == "extern" and name == "crate" and cursor + 2 < len(tokens):
                alias = values[cursor + 3:cursor + 5]
                name = alias[1] if len(alias) == 2 and alias[0] == "as" else values[cursor + 2]
                entry(owner).setdefault("declarations", set()).add(("type", name))
                break
            if kind in ITEMS and tokens[cursor + 1].kind == "ident" and name not in {"fn", "unsafe", "extern", "async"}:
                if member:
                    target = resolve_export(member[0], owner, module_scopes[owner], "type")
                    entry(owner).setdefault("impl_members", set()).add((target, kind, name))
                else:
                    namespace = "type" if kind in {"struct", "enum", "trait", "type", "union", "mod"} else "value"
                    if kind == "macro":
                        namespace = "macro"
                    row = entry(owner)
                    row.setdefault("declarations", set()).add((namespace, name))
                    if kind == "mod":
                        row.setdefault("children", set()).add((name, node((*owner, name))))
                break
            if kind not in {"const", "async", "unsafe", "extern", "default"} and tokens[cursor].kind != "string":
                break

    for match in USE_TREE.finditer(code):
        if (match.group("public") or "").strip() != "pub":
            continue
        index = offsets.get(match.start())
        if index is None:
            continue
        owner, scope = metadata[index]
        if scope != module_scopes[owner]:
            continue
        for path in _use_paths(code, match.start("tree"), match.end("tree")):
            if not path:
                continue
            names = tuple(name for name, offset in path)
            name, offset = path[-1]
            if name == "*":
                target = resolve_export(names[:-1], owner, scope, "module")
                entry(owner)["globs"].add((target, "::".join(names)))
                continue
            length = len(name) + (2 if code.startswith("r#", offset) else 0)
            alias = ALIAS.match(code, offset + length)
            if alias:
                name = alias[1].removeprefix("r#")
            elif name == "self" and len(names) > 1:
                name = names[-2]
            if name != "_":
                row = entry(owner)
                row["names"].add(name)
                row.setdefault("links", set()).add((name, resolve_export(names, owner, scope, "unknown")))


def surface(public):
    boundaries = set()
    for boundary in public:
        root, marker, logical = boundary.partition("::crate")
        parts = tuple(logical.removeprefix("::").split("::")) if logical else ()
        if not marker or not root.startswith("src/"):
            continue
        if parts and parts not in CORE:
            if len(parts) != 1:
                continue
            facade = public.get(f"{root}::crate", {})
            if (("type", parts[0]) not in facade.get("declarations", ())
                    and parts[0] not in facade.get("names", ())):
                continue
        boundaries.add(boundary)
    result = {}
    for boundary in sorted(boundaries):
        names, opaque, visited, declarations, members = set(), set(), set(), set(), set()
        pending = [(boundary, (), frozenset())]
        while pending:
            module, exposed_path, trail = pending.pop()
            if module in trail or (module, exposed_path) in visited:
                continue
            visited.add((module, exposed_path))
            next_trail = trail | {module}
            row = public.get(module)
            if row is None:
                continue
            names.update((exposed_path, name) for name in row["names"])
            direct = row.get("declarations", set())
            declarations.update((exposed_path, namespace, name) for namespace, name in direct)
            public_types = {name for namespace, name in direct if namespace == "type"}
            members.update((exposed_path, *member) for member in row.get("members", ()) if member[0] in public_types)
            children = {(alias, target) for alias, target in row.get("children", ()) if target not in boundaries}
            links = row.get("links", set()) | children
            for alias, target in links:
                if target in public:
                    pending.append((target, (*exposed_path, alias), next_trail))
                elif target:
                    owner, _, item = target.rpartition("::")
                    target_row = public.get(owner, {})
                    if ("type", item) in target_row.get("declarations", ()):
                        members.update((exposed_path, alias, kind, name)
                                       for typename, kind, name in target_row.get("members", ())
                                       if typename == item)
            for target, written in row["globs"]:
                if target:
                    pending.append((target, exposed_path, next_trail))
                else:
                    opaque.add(" -> ".join((*exposed_path, module, written)))
        count = len(declarations) + len(members) + len(names - {(path, name) for path, namespace, name in declarations})
        result[boundary] = {"count": count, "opaque": sorted(opaque)}
    return result
