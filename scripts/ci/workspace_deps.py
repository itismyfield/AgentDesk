"""Path dependencies between workspace libraries; one table read serves every binary of a classification."""

from __future__ import annotations

from pathlib import Path

import rust_test_sources


def dependency_table(repo_root: Path) -> dict[str, set[tuple[str, str]]]:
    """Package name -> (Cargo dependency key, package) of each path dependency, target tables included."""
    names = {}
    for _, cargo in rust_test_sources.workspace_packages(repo_root.resolve()):
        tables = [cargo, *cargo.get("target", {}).values()]
        names[cargo.get("package", {}).get("name", "agentdesk")] = {
            (key, dep.get("package", key)) for table in tables
            for kind in ("dependencies", "dev-dependencies")
            for key, dep in table.get(kind, {}).items() if isinstance(dep, dict) and "path" in dep}
    return names


def library_dependencies(
    table: dict[str, set[tuple[str, str]]], binary: str, libraries: dict[str, tuple[Path, rust_test_sources.Inventory]]
) -> dict[str, rust_test_sources.Inventory]:
    """Crate name -> inventory of every workspace library ``binary`` can name, re-exports followed transitively.

    The name is the Cargo dependency key, as Rust code names it; the package name only links the inventory."""
    seen, pending = {}, [*table.get(binary, ())]
    while pending:
        key, name = pending.pop()
        if key in seen and seen[key] != name:
            raise ValueError(f"dependency key {key} names both {seen[key]} and {name}; crate-local aliases are not modelled")
        if name in libraries and name != binary and key not in seen:
            seen[key] = name
            pending.extend(table.get(name, ()))
    return {key.replace("-", "_"): libraries[name][1] for key, name in sorted(seen.items())}
