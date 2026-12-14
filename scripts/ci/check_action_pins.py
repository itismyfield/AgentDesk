from __future__ import annotations

import argparse
import re
from collections.abc import Iterator
from pathlib import Path

import yaml
from yaml.nodes import MappingNode, Node, ScalarNode, SequenceNode


EXTERNAL = re.compile(r"[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+(?:/[^@\s]+)*@[0-9a-fA-F]{40}")
SHARED_REVISIONS = frozenset({
    "actions/setup-node", "dorny/paths-filter", "actions/setup-java",
    "actions/upload-artifact", "actions/setup-python",
})
STRING = "tag:yaml.org,2002:str"
MERGE = "tag:yaml.org,2002:merge"


def pinned_action(ref: object, action: str) -> bool:
    return isinstance(ref, str) and ref.partition("@")[0] == action and EXTERNAL.fullmatch(ref) is not None


def entries(mapping: Node) -> Iterator[tuple[Node, Node]]:
    pending = [mapping]
    seen = set()
    while pending:
        node = pending.pop()
        if id(node) in seen:
            continue
        seen.add(id(node))
        if isinstance(node, MappingNode):
            for name, value in node.value:
                if name.tag == MERGE:
                    pending.append(value)
                else:
                    yield name, value
        elif isinstance(node, SequenceNode):
            pending.extend(node.value)


def fields(mapping: Node, key: str) -> Iterator[Node]:
    return (value for name, value in entries(mapping)
            if isinstance(name, ScalarNode) and name.value == key)


def uses_in(document: Node, workflow: bool) -> Iterator[Node]:
    containers = fields(document, "runs")
    if workflow:
        containers = (
            job for jobs in fields(document, "jobs") for _, job in entries(jobs)
        )
    for container in containers:
        if workflow:
            yield from fields(container, "uses")
        for steps in fields(container, "steps"):
            if isinstance(steps, SequenceNode):
                for step in steps.value:
                    yield from fields(step, "uses")


def failures(root: Path) -> list[str]:
    workflows = root / ".github/workflows"
    actions = root / ".github/actions"
    for directory in (root / ".github", workflows, actions):
        if directory.is_symlink():
            return [f"{directory.relative_to(root)}: action directories cannot be symlinks"]
    files = (
        *((path, True) for glob in ("*.yml", "*.yaml") for path in workflows.glob(glob)),
        *((path, False) for glob in ("action.yml", "action.yaml") for path in actions.rglob(glob)),
    )
    errors = []
    shared = {}
    for path, workflow in sorted(files):
        relative = path.relative_to(root)
        if path.is_symlink():
            errors.append(f"{relative}: action descriptors cannot be symlinks")
            continue
        try:
            document = yaml.compose(path.read_text(encoding="utf-8"), Loader=yaml.SafeLoader)
        except (OSError, UnicodeError, yaml.YAMLError) as error:
            errors.append(f"{relative}: cannot read action references: {error}")
            continue
        if not isinstance(document, MappingNode):
            errors.append(f"{relative}: expected a YAML mapping")
            continue
        for node in uses_in(document, workflow):
            if isinstance(node, ScalarNode) and node.tag == STRING:
                ref = node.value
                if (ref.startswith("./") and len(ref) > 2) or (ref.startswith("docker://") and len(ref) > 9):
                    continue
                if EXTERNAL.fullmatch(ref):
                    action, _, sha = ref.partition("@")
                    if action.lower() in SHARED_REVISIONS:
                        first = shared.setdefault(action.lower(), (sha.lower(), relative))
                        if first[0] != sha.lower():
                            errors.append(f"{relative}:{node.start_mark.line + 1}: {action} commit SHA differs from {first[1]}")
                    continue
            errors.append(f"{relative}:{node.start_mark.line + 1}: external uses must name a full 40-character commit SHA")
    return errors


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--root", type=Path, default=Path(__file__).resolve().parents[2])
    errors = failures(parser.parse_args().root)
    for error in errors:
        print(error)
    return int(bool(errors))


if __name__ == "__main__":
    raise SystemExit(main())
