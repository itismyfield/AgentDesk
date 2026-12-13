from __future__ import annotations


def propagate_pg_parents(children: dict[str, set[str]], tests: dict[str, str],
                         paths: dict[str, str]) -> tuple[int, int]:
    parents: dict[str, list[str]] = {}
    for parent, named in children.items():
        for child in named:
            parents.setdefault(child, []).append(parent)
    pending = [name for name in tests if name in parents]
    visits = edges = 0
    while pending:
        visits += 1
        for parent in parents.pop(pending.pop(), ()):
            edges += 1
            if parent not in tests:
                tests[parent] = paths[parent]
                pending.append(parent)
    return visits, edges
