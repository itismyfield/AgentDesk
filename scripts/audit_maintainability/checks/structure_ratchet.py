from collections import Counter, defaultdict
from pathlib import PurePosixPath
import re
from statistics import median
import subprocess

from ci.rust_test_sources import Inventory
from generate_inventory_docs import GIANT_FILE_THRESHOLD, split_prod_test_lines
from rust_sql_inventory import collect_sql, written_tables


HUB_PATHS = (
    ("config",),
    ("services", "chat"),
    ("services", "discord"),
    ("services", "provider"),
    ("services", "session_host"),
)
HUBS = frozenset("::".join(path) for path in HUB_PATHS)
LOCKS = frozenset({"Mutex", "RwLock", "ReentrantMutex", "DashMap", "DashSet"})
PROVIDER_NAME_EXEMPTIONS = {
    "src/domain/provider": "Defines the supported providers and their capabilities.",
    "src/services/agy_acp/dialect.rs": "Translates provider wire dialects at the adapter boundary.",
}
PROVIDER_VARIANTS = {"Claude", "Codex", "Antigravity"}
PROVIDER_LITERALS = {variant.lower() for variant in PROVIDER_VARIANTS}
NAME_EQUALITY = r"\.\s*(?:eq|ne|eq_ignore_ascii_case)\s*\("
NAME_CALL = re.compile(NAME_EQUALITY + r"$")
NAME_CONDITION = re.compile(NAME_EQUALITY + r"|[=!]=|=>|\|(?![|=])|if\b")
NAME_WRAPPER = re.compile(r"(?:^|[^\w!>)\]]|\b[A-Z]\w*)\($")
TOTALS = {
    "provider-names": "provider names outside the provider table and dialect adapter",
    "multi-area-tables": "tables written by two or more areas",
    "shared-data-functions": "functions taking SharedData",
    "locked-statics": "global statics holding a lock",
    "largest-cycle-files": "files in the largest dependency cycle",
}


def new_state():
    return {"files": {}, "modules": defaultdict(set), "sources": Inventory(), "functions": set(),
            "statics": set(), "provider-names": set()}


def observe_sources(state, inventory):
    sources = state["sources"]
    sources.source_tokens.update(inventory.source_tokens)
    sources.source_texts.update(inventory.source_texts)
    for path, modules in inventory.modules.items():
        sources.modules.setdefault(path, set()).update(modules)


def area(path):
    parts = PurePosixPath(path).with_suffix("").parts
    parts = parts[1:] if parts[0] == "src" else parts
    return "/".join(parts[:2] if parts[0] == "services" else parts[:1])


def _parameters(values, tokens, source, index):
    angle = 0
    while index < len(values):
        value, start = values[index], tokens[index].start
        if value == "<":
            angle += 1
        elif value == ">" and source[start - 1:start] != "-":
            angle -= 1
        elif value == "(" and angle == 0:
            break
        index += 1
    depth = 0
    for end in range(index, len(values)):
        depth += (values[end] == "(") - (values[end] == ")")
        if depth == 0:
            return values[index:end]
    return values[index:]


def bare_provider_names(tokens, metadata, imports, used):
    found = set()
    for index, token in enumerate(tokens if imports else ()):
        if token.kind != "ident" or token.value not in PROVIDER_VARIANTS or index in used:
            continue
        if [before.value for before in tokens[max(0, index - 2):index]] == [":", ":"]:
            continue
        owner, scope = metadata[index]
        if any(owner == module and scope[:len(block)] == block and name in (token.value, "*")
               for module, block, name in imports):
            found.add(token.start)
    return found


def provider_name_condition(values, tokens, source, index):
    start, end, first = tokens[index].start, tokens[index].start + len(tokens[index].value) + 2, index
    while True:
        left = source[max(0, start - 200):start].rstrip("& \n\t")
        right = source[end:end + 200].lstrip()
        if (left[-2:] in ("==", "!=") or NAME_CONDITION.match(right) or NAME_CALL.search(left)
                or right.startswith("=") and re.search(r"\blet$", left)):
            return True
        depth, opening = 0, first - 1
        while opening >= 0 and (depth or values[opening] not in ("(", "[", "{", ";")):
            depth += (values[opening] in (")", "]", "}")) - (values[opening] in ("(", "[", "{"))
            opening -= 1
        if opening < 0 or values[opening] != "(":
            return False
        if values[max(0, opening - 2):opening] == ["matches", "!"]:
            return left[-1:] in (",", "|")
        start = tokens[opening].start
        call = source[max(0, start - 200):start + 1]
        if not NAME_WRAPPER.search(call):
            return False
        start -= len(re.search(r"[\w:]*\($", call)[0]) - 1
        depth, closing = 1, opening + 1
        while closing < len(values) and depth:
            depth += (values[closing] in ("(", "[", "{")) - (values[closing] in (")", "]", "}"))
            closing += 1
        first, end = opening, tokens[closing - 1].start + 1


def observe_state(state, path, modules, tokens, source, bare_names):
    for module in modules:
        state["modules"][module].add(path)
    values = [token.value for token in tokens]
    code = ["" if token.kind == "string" else token.value for token in tokens]
    count_names = not any(path == area or path.startswith(area + "/") for area in PROVIDER_NAME_EXEMPTIONS)
    if count_names:
        state["provider-names"].update((path, start) for start in bare_names)
    for index, token in enumerate(tokens):
        if count_names and token.value == "ProviderKind" and token.kind == "ident":
            if (values[index + 1:index + 3] == [":", ":"] and index + 3 < len(tokens)
                    and tokens[index + 3].kind == "ident" and values[index + 3] in PROVIDER_VARIANTS):
                state["provider-names"].add((path, token.start))
        elif count_names and token.kind == "string" and token.value in PROVIDER_LITERALS and source[token.start] == '"':
            left = source[:token.start].rstrip()[-2:]
            right = source[token.start + len(token.value) + 2:].lstrip()[:2]
            if (left in ("==", "!=", "=>") or right in ("==", "!=", "=>")
                    or left.endswith("|") and left != "||" or right.startswith("|") and right not in ("||", "|=")
                    or provider_name_condition(code, tokens, source, index)):
                state["provider-names"].add((path, token.start))
        if token.kind != "ident" or index + 1 >= len(tokens) or tokens[index + 1].kind != "ident":
            continue
        if token.value == "fn" and "SharedData" in _parameters(values, tokens, source, index + 2):
            state["functions"].add((path, token.start))
        elif token.value == "static" and source[token.start - 1:token.start] != "'":
            end = next((at for at in range(index, len(values)) if values[at] in ("=", ";")), len(values))
            if LOCKS.intersection(values[index:end]):
                state["statics"].add((path, token.start))


def measure_state(graph, state, repo, *, cache_parent=None):
    modules, sizes, tables = state["modules"], state["files"], defaultdict(set)
    for row in collect_sql(repo, state["sources"], cache_parent=cache_parent)["rows"]:
        for table in written_tables(row):
            tables[table].add(area(row["path"]))
    files = lambda nodes: set().union(*(modules.get(node, ()) for node in nodes))
    around = defaultdict(set)
    for edge in graph["edges"]:
        around[edge["source"]].add(edge["target"])
        around[edge["target"]].add(edge["source"])
    counts, lines = [], []
    for node in graph["nodes"]:
        if any(area(path) in {"services/chat", "services/discord"} for path in modules.get(node, ())):
            near = {node}.union(around[node], *(around[adjacent] for adjacent in around[node]))
            counts.append(len(near) - 1)
            lines.append(sum(sizes[path] for path in files(near)))
    cycles = [component for component in graph["sccs"] if len(component) > 1]
    return {
        "totals": {
            "provider-names": len(state["provider-names"]),
            "multi-area-tables": sum(len(areas) > 1 for areas in tables.values()),
            "shared-data-functions": len(state["functions"]),
            "locked-statics": len(state["statics"]),
            "largest-cycle-files": max((len(files(component)) for component in cycles), default=0),
        },
        "tables": {table: sorted(areas) for table, areas in sorted(tables.items()) if len(areas) > 1},
        "largest_cycle_modules": max(map(len, cycles), default=0),
        "module_files": {node: sorted(paths) for node, paths in modules.items()},
        "discord_two_hop": {"modules": median(counts or [0]), "lines": median(lines or [0])},
    }


def observe_hub_routes(routes, source, crate_root, written):
    for path in HUB_PATHS:
        if written[:len(path)] == path:
            target = "::".join((crate_root, "crate", *path))
            if source != target:
                routes.add((source, target))


def neighbors(graph, node):
    direct = graph.get(node, set()) - {node}
    within_two = direct.union(*(graph.get(adjacent, ()) for adjacent in direct))
    return len(direct), len(within_two - {node})


def measure(graph, routes):
    pairs = {(edge["source"], edge["target"]) for edge in graph["edges"]}
    cyclic_owner = {node: index for index, component in enumerate(graph["sccs"])
                    if len(component) > 1 for node in component}
    cyclic_edges = sorted((source, target) for source, target in pairs
                          if source in cyclic_owner and cyclic_owner[source] == cyclic_owner.get(target))
    outgoing, incoming = defaultdict(set), defaultdict(set)
    for source, target in pairs | routes:
        outgoing[source].add(target)
        incoming[target].add(source)
    hubs = {}
    for node in sorted(set(graph["nodes"]) | outgoing.keys() | incoming.keys()):
        if node.partition("::crate::")[2] in HUBS:
            fan_in, two_in = neighbors(incoming, node)
            fan_out, two_out = neighbors(outgoing, node)
            hubs[node] = {"fan-in": fan_in, "two-hop-in": two_in,
                          "fan-out": fan_out, "two-hop-out": two_out}
    return {"cyclic_edges": cyclic_edges, "hubs": hubs}


def observe_file_size(files, path, source, source_path):
    if path not in files:
        files[path] = split_prod_test_lines(source, source_path)[0]


def giant_files(files):
    return {path: size for path, size in sorted(files.items()) if size >= GIANT_FILE_THRESHOLD}


def renamed_modules(repo, base_sha, head_sha, base, head):
    fields = subprocess.check_output(["git", "-C", str(repo), "diff", "-M", "--diff-filter=R", "--name-status",
                                     "-z", base_sha, head_sha, "--", "*.rs"]).decode().split("\0")[:-1]
    moves = dict(zip(fields[1::3], fields[2::3], strict=True))
    origins = {target: path for path, target in moves.items()}
    old, new = base["module_files"], head["module_files"]

    def by_file(modules):
        result = defaultdict(set)
        for node, paths in modules.items():
            for path in paths:
                result[path].add(node)
        return result

    before, after = by_file(old), by_file(new)
    within = lambda node, prefix: node == prefix or node.startswith(prefix + "::")

    def match(left, right, a, b):
        return len(left) == len(right) and {b + n[len(a):] for n in left if within(n, a)} == right

    def inline_move(left, right, a, b):
        if not all(within(n, a) for n in left) or not all(within(n, b) for n in right):
            return None
        normalized = {b + n[len(a):] for n in left}
        removed, added = normalized - right, right - normalized
        if not removed or not added:
            return None
        source, target = min(removed, key=len), min(added, key=len)
        if source.rpartition("::")[0] != target.rpartition("::")[0] or not match(removed, added, source, target):
            return None
        origin = a + source[len(b):]
        for path, destination in moves.items():
            if path not in before or destination not in after:
                continue
            old_membership = {within(n, origin) for n in before[path]}
            new_membership = {within(n, target) for n in after[destination]}
            if old_membership != new_membership:
                return None
        return origin, target

    prefixes = set()
    candidates = defaultdict(set)
    for path, target in moves.items():
        left, right = before.get(path), after.get(target)
        if not left or not right:
            continue
        a, b = min(left, key=len), min(right, key=len)
        if (a in new or b in old or any(old[n] != [path] for n in left)
                or any(new[n] != [target] for n in right)):
            continue
        if not match(left, right, a, b):
            if a != path + "::crate" or b != target + "::crate":
                continue
            pair = inline_move(left, right, a, b)
            if not pair:
                continue
            source, destination = pair
            prefixes.add(pair)
            for node in left:
                renamed = destination + node[len(source):] if within(node, source) else b + node[len(a):]
                candidates[node].add(renamed)
        prefixes.add((a, b))
    for a, b in prefixes:
        for node, files in old.items():
            target = b + node[len(a):]
            if not within(node, a) or node in new or target in old or len(files) != 1 or len(new.get(target, ())) != 1:
                continue
            path, destination, root = files[0], new[target][0], node.partition("::crate")[0]
            if (moves.get(path, destination) != destination or origins.get(destination, path) != path
                    or path != destination and (path in after or destination in before)
                    or moves.get(root, root) != target.partition("::crate")[0]
                    or not match(before[path], after[destination], a, b)):
                continue
            candidates[node].add(target)
    inverse = Counter(target for choices in candidates.values() for target in choices)
    return {node: next(iter(choices)) for node, choices in candidates.items()
            if len(choices) == 1 and inverse[next(iter(choices))] == 1}


def compare(base, head, moves=None):
    errors, warnings = [], []
    moves = moves or {}
    old_cycles = {(moves.get(source, source), moves.get(target, target)) for source, target in base["cyclic_edges"]}
    new_cycles = sorted(set(map(tuple, head["cyclic_edges"])) - old_cycles)
    if new_cycles:
        sample = "; ".join(f"{source} -> {target}" for source, target in new_cycles[:8])
        errors.append({"code": "new-cyclic-dependency", "section": "structure",
                       "message": f"{len(new_cycles)} directed dependencies became cyclic: {sample}"})
    for metric, current in head.get("totals", {}).items():
        limit = base["totals"][metric]
        if current > limit:
            errors.append({"code": f"{metric}-growth", "section": "structure",
                           "message": f"{TOTALS[metric]} grew from {limit} to {current}"})
    for hub, current in head["hubs"].items():
        accepted = base["hubs"].get(hub, {})
        growth = defaultdict(list)
        for metric, size in current.items():
            limit = accepted.get(metric, 0)
            if size > limit:
                growth[metric.rsplit("-", 1)[-1]].append(f"{metric} grew from {limit} to {size}")
        for deltas in growth.values():
            warnings.append({"code": "hub-neighborhood-growth", "section": "structure",
                             "message": f"{hub}: {'; '.join(deltas)}"})
    for boundary, current in head["public"].items():
        accepted = base["public"].get(boundary, {"count": 0, "opaque": []})
        if current["count"] > accepted["count"]:
            warnings.append({"code": "public-surface-growth", "section": "structure",
                             "message": f"{boundary} public symbols grew "
                                        f"from {accepted['count']} to {current['count']}"})
        for wildcard in sorted(set(current["opaque"]) - set(accepted["opaque"])):
            errors.append({"code": "unknown-public-glob", "section": "structure",
                           "message": f"{boundary} exposes a new unresolved public glob: {wildcard}"})
    for path, size in head["giants"].items():
        limit = base["giants"].get(path, 0)
        if size >= GIANT_FILE_THRESHOLD and limit < GIANT_FILE_THRESHOLD:
            warnings.append({"code": "new-giant-file", "section": "structure", "file": path,
                             "message": f"{path} is a new production giant: {size} lines (threshold {GIANT_FILE_THRESHOLD})"})
    return {"errors": errors, "warnings": warnings}
