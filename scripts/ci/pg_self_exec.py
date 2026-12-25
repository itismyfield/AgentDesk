from __future__ import annotations

import re


def argument_spans(clean: str, opening: int) -> list[tuple[int, int]]:
    """Split delimited arguments without splitting nested expressions."""
    closers = {"(": ")", "[": "]", "{": "}"}
    stack, spans, start = [closers[clean[opening]]], [], opening + 1
    for offset in range(start, len(clean)):
        char = clean[offset]
        if char in closers:
            stack.append(closers[char])
        elif char == stack[-1]:
            stack.pop()
            if not stack:
                return [*spans, (start, offset)]
        elif char == "," and len(stack) == 1:
            spans.append((start, offset))
            start = offset + 1
    return []


def parameters(clean: str, start: int, body: int) -> tuple[str | None, ...]:
    depth = 0
    for offset in range(start, body):
        char = clean[offset]
        if char == "<":
            depth += 1
        elif char == ">" and depth:
            depth -= 1
        elif char == "(" and not depth:
            params = []
            for left, right in argument_spans(clean, offset):
                if clean[left:right].strip():
                    name = re.match(r"\s*(?:mut\s+)?([A-Za-z_][A-Za-z0-9_]*)\s*:", clean[left:right])
                    params.append(name[1] if name else None)
            return tuple(params)
    return ()


def exact_targets(clean: str, raw: str) -> list[tuple[str, int]]:
    targets = []
    for call in re.finditer(r"\.\s*args\s*\(\s*\[", clean):
        args = argument_spans(clean, call.end() - 1)
        for index, (left, right) in enumerate(args):
            if raw[left:right].strip() != '"--exact"':
                continue
            candidates = [i for i in (index + 1, index - 1) if 0 <= i < len(args)]
            target = next((args[i] for i in candidates if not raw[slice(*args[i])].strip().startswith('"--')), None)
            targets.append((raw[slice(*target)], left) if target else ("", left))
    return targets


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
