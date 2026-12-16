from collections import defaultdict

from generate_inventory_docs import GIANT_FILE_THRESHOLD, line_count, split_prod_test_lines


HUB_PATHS = (
    ("config",),
    ("services", "discord"),
    ("services", "discord", "inflight"),
    ("services", "provider"),
    ("services", "session_host"),
)
HUBS = frozenset("::".join(path) for path in HUB_PATHS)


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
        files[path] = split_prod_test_lines(source)[0] if line_count(source) >= GIANT_FILE_THRESHOLD else 0


def giant_files(files):
    return {path: size for path, size in sorted(files.items()) if size >= GIANT_FILE_THRESHOLD}


def compare(base, head):
    errors, warnings = [], []
    new_cycles = sorted(set(map(tuple, head["cyclic_edges"])) - set(map(tuple, base["cyclic_edges"])))
    if new_cycles:
        sample = "; ".join(f"{source} -> {target}" for source, target in new_cycles[:8])
        errors.append({"code": "new-cyclic-dependency", "section": "structure",
                       "message": f"{len(new_cycles)} directed dependencies became cyclic: {sample}"})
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
