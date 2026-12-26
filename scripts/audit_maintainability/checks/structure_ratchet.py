from collections import defaultdict
from pathlib import PurePosixPath
from statistics import median

from ci.rust_test_sources import Inventory
from generate_inventory_docs import GIANT_FILE_THRESHOLD, split_prod_test_lines
from rust_sql_inventory import collect_sql, written_tables


HUB_PATHS = (
    ("config",),
    ("services", "discord"),
    ("services", "provider"),
    ("services", "session_host"),
)
HUBS = frozenset("::".join(path) for path in HUB_PATHS)
LOCKS = frozenset({"Mutex", "RwLock", "ReentrantMutex", "DashMap", "DashSet"})
TOTALS = {
    "multi-area-tables": "tables written by two or more areas",
    "shared-data-functions": "functions taking SharedData",
    "locked-statics": "global statics holding a lock",
    "largest-cycle-files": "files in the largest dependency cycle",
}


def new_state():
    return {"files": {}, "modules": defaultdict(set), "sources": Inventory(), "functions": set(), "statics": set()}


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


def observe_state(state, path, modules, tokens, source):
    for module in modules:
        state["modules"][module].add(path)
    values = [token.value for token in tokens]
    for index, token in enumerate(tokens):
        if token.kind != "ident" or index + 1 >= len(tokens) or tokens[index + 1].kind != "ident":
            continue
        if token.value == "fn" and "SharedData" in _parameters(values, tokens, source, index + 2):
            state["functions"].add((path, token.start))
        elif token.value == "static" and source[token.start - 1:token.start] != "'":
            end = next((at for at in range(index, len(values)) if values[at] in ("=", ";")), len(values))
            if LOCKS.intersection(values[index:end]):
                state["statics"].add((path, token.start))


def measure_state(graph, state, repo):
    modules, sizes, tables = state["modules"], state["files"], defaultdict(set)
    for row in collect_sql(repo, state["sources"])["rows"]:
        for table in written_tables(row):
            tables[table].add(area(row["path"]))
    files = lambda nodes: set().union(*(modules.get(node, ()) for node in nodes))
    around = defaultdict(set)
    for edge in graph["edges"]:
        around[edge["source"]].add(edge["target"])
        around[edge["target"]].add(edge["source"])
    counts, lines = [], []
    for node in graph["nodes"]:
        if any(area(path) == "services/discord" for path in modules.get(node, ())):
            near = {node}.union(around[node], *(around[adjacent] for adjacent in around[node]))
            counts.append(len(near) - 1)
            lines.append(sum(sizes[path] for path in files(near)))
    cycles = [component for component in graph["sccs"] if len(component) > 1]
    return {
        "totals": {
            "multi-area-tables": sum(len(areas) > 1 for areas in tables.values()),
            "shared-data-functions": len(state["functions"]),
            "locked-statics": len(state["statics"]),
            "largest-cycle-files": max((len(files(component)) for component in cycles), default=0),
        },
        "tables": {table: sorted(areas) for table, areas in sorted(tables.items()) if len(areas) > 1},
        "largest_cycle_modules": max(map(len, cycles), default=0),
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


def observe_file_size(files, path, source):
    if path not in files:
        files[path] = split_prod_test_lines(source)[0]


def giant_files(files):
    return {path: size for path, size in sorted(files.items()) if size >= GIANT_FILE_THRESHOLD}


def compare(base, head):
    errors, warnings = [], []
    new_cycles = sorted(set(map(tuple, head["cyclic_edges"])) - set(map(tuple, base["cyclic_edges"])))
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
