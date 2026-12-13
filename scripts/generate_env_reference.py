#!/usr/bin/env python3
"""Generate ``docs/generated/env-reference.md`` from the Rust sources.

The README used to carry a hand-written environment-variable table that
drifted from the code (a dozen rows against 100+ variables actually read, plus
rows for variables nothing reads). This generator derives the table from
``src/`` so the reference cannot drift silently:

* ``env::var("NAME")`` / ``env::var_os("NAME")`` / ``std::env::var(...)`` read
  sites with a literal name.
* ``const FOO_ENV: &str = "AGENTDESK_..."`` style name constants (``AGENTDESK_``
  and ``ADK_`` prefixes), including the indirect reads that pass such a
  constant to ``env::var``.
* Helper functions whose name contains ``env``, with literal or constant names.
* ``tracing_subscriber::EnvFilter::from_default_env()`` (reads ``RUST_LOG``)
  and ``EnvFilter::from_env("NAME")``.

One-line descriptions are keyed by variable name in ``env_descriptions.py``.

Test-only code is excluded: ``tests.rs`` / ``integration_tests.rs`` modules,
``src/**/tests/`` directories, and ``#[cfg(test)]`` items
(blanked in place so line numbers stay stable). ``target/`` is never scanned.

Output is deterministic: files are visited in sorted order, rows are sorted by
variable name. Locations are file paths without line numbers, so edits that
only shift lines leave the document unchanged. CI regenerates the document and
fails on ``git diff`` drift (see ``scripts/ci-script-checks.sh``).
"""

from __future__ import annotations

import argparse
import re
import sys
from dataclasses import dataclass, field
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

from env_descriptions import DESCRIPTIONS
from generate_inventory_docs import (  # noqa: E402
    cfg_requires_test,
    is_test_file,
    scan_balanced,
    test_only_module_files,
)
from rust_lex import COMMENT, StripState, blank_segments, cfg_item_end, strip_line  # noqa: E402

REPO_ROOT = Path(__file__).resolve().parent.parent
SRC_ROOT = REPO_ROOT / "src"
OUTPUT_DOC = REPO_ROOT / "docs" / "generated" / "env-reference.md"
GENERATOR_COMMAND = "python3 scripts/generate_env_reference.py"

PROJECT_PREFIXES = ("AGENTDESK_", "ADK_")
ENV_NAME = r"[A-Z][A-Z0-9_]*"

# `env::var("NAME")`, `env::var_os("NAME")`, `std::env::var("NAME")`.
_LITERAL_READ_RE = re.compile(
    r"(?<![A-Za-z0-9_])(?:std::)?env::var(?:_os)?\(\s*\"(?P<name>" + ENV_NAME + r")\""
)
# `env::var(SOME_CONST)` — resolved through the constant table below.
_CONST_READ_RE = re.compile(
    r"(?<![A-Za-z0-9_])(?:std::)?env::var(?:_os)?\(\s*(?:(?:crate|super|self)::(?:\w+::)*)?(?P<ident>[A-Z][A-Z0-9_]*)\s*\)"
)
# `const FOO: &str = "AGENTDESK_..."` (also `pub`, `pub(crate)`, `static`,
# `&'static str`; the literal may sit on the next line after a rustfmt wrap).
_CONST_DEF_RE = re.compile(
    r"(?:pub(?:\([^)]*\))?\s+)?(?:const|static)\s+(?P<ident>[A-Z][A-Z0-9_]*)\s*:\s*&(?:'static\s+)?str\s*=\s*\"(?P<name>(?:AGENTDESK|ADK)_[A-Z0-9_]*)\""
)
# `explicit_env_path("AGENTDESK_X")`, `migrated_env_path("AGENTDESK_X")`, ...
_HELPER_READ_RE = re.compile(
    r"(?<![A-Za-z0-9_])(?P<helper>[a-z_]*env[a-z_]*)\(\s*[^()\"]*?\"(?P<name>" + ENV_NAME + r")\""
)
_HELPER_CONST_READ_RE = re.compile(
    r"(?<![A-Za-z0-9_])(?P<helper>[a-z_]*env[a-z_]*)\(\s*(?:(?:crate|super|self)::(?:\w+::)*)?(?P<ident>[A-Z][A-Z0-9_]*)\s*[,)]"
)
_CFG_ITEM_RE = re.compile(r"#\[\s*cfg\s*\((?P<predicate>[^]]*?)\)\s*\]")
_HELPER_EXCLUDE = {"set_var", "remove_var", "env_remove", "env"}
# `tracing_subscriber::EnvFilter::from_default_env()` reads `RUST_LOG` without
# naming it; `EnvFilter::from_env("NAME")` names its variable explicitly.
_ENV_FILTER_DEFAULT_RE = re.compile(r"EnvFilter::(?:try_)?from_default_env\(")
_ENV_FILTER_NAMED_RE = re.compile(
    r"EnvFilter::(?:try_)?from_env\(\s*\"(?P<name>" + ENV_NAME + r")\""
)
ENV_FILTER_DEFAULT_VARIABLE = "RUST_LOG"


class ParseError(RuntimeError):
    pass


@dataclass(frozen=True, order=True)
class Site:
    path: str
    line: int
    kind: str  # "const" | "read" | "helper"


@dataclass
class Variable:
    name: str
    sites: list[Site] = field(default_factory=list)

    @property
    def is_project_variable(self) -> bool:
        return self.name.startswith(PROJECT_PREFIXES)

    def primary_site(self) -> Site:
        consts = sorted(site for site in self.sites if site.kind == "const")
        if consts:
            return consts[0]
        return sorted(self.sites)[0]

    def site_paths(self) -> list[str]:
        """Distinct source files, primary first; line numbers stay out of the doc."""

        primary = self.primary_site().path
        return [primary, *sorted({site.path for site in self.sites} - {primary})]

def rel_posix(path: Path) -> str:
    return path.relative_to(REPO_ROOT).as_posix()


def production_rust_files(sources: dict[Path, str] | None = None) -> list[Path]:
    all_files = sorted(SRC_ROOT.rglob("*.rs"))
    files: list[Path] = []
    for path in all_files:
        rel = path.relative_to(SRC_ROOT)
        if "target" in rel.parts:
            continue
        if "tests" in rel.parts[:-1]:
            continue
        if is_test_file(path):
            continue
        files.append(path)
    texts = {} if sources is None else sources

    def read_once(path: Path) -> str:
        if path not in texts:
            texts[path] = path.read_text(encoding="utf-8")
        return texts[path]

    test_only = test_only_module_files(files, all_files=all_files, read_text_fn=read_once)
    return [path for path in files if path not in test_only]


def blank_test_modules(text: str, *, keep_comments: bool = True) -> str:
    """Blank test-only items while preserving source offsets and line numbers."""
    if "#[" not in text or "cfg" not in text:
        return text if keep_comments else blank_segments(text, {COMMENT})[0]
    state = StripState()
    code = "\n".join(strip_line(line, state).ljust(len(line)) for line in text.split("\n"))
    (view,) = blank_segments(text, {COMMENT})  # cfg predicates with their literals, which `code` blanks
    result = list(text if keep_comments else view)
    cursor = 0
    for match in _CFG_ITEM_RE.finditer(code):
        if match.start() < cursor:
            continue
        if not cfg_requires_test(view[match.start("predicate") : match.end("predicate")]):
            continue
        try:
            index = cfg_item_end(code, match.end(), scan_balanced)
        except Exception as error:  # pragma: no cover - defensive
            raise ParseError(f"unbalanced test item at offset {match.end()}: {error}") from error
        result[match.start():index] = ["\n" if c == "\n" else " " for c in text[match.start():index]]
        cursor = index
    return "".join(result)


def offset_to_line(text: str, offset: int) -> int:
    return text.count("\n", 0, offset) + 1


def collect_variables(files: list[Path], sources: dict[Path, str] | None = None) -> dict[str, Variable]:
    variables: dict[str, Variable] = {}
    # Constant identifiers are resolved per file first (a const is almost
    # always used in the module that defines it), then crate-wide.
    per_file_consts: dict[Path, dict[str, str]] = {}
    global_consts: dict[str, str] = {}
    texts: dict[Path, str] = {}

    def add(name: str, site: Site) -> None:
        variables.setdefault(name, Variable(name)).sites.append(site)

    for path in files:
        source = sources.get(path.resolve()) if sources is not None else None
        text = blank_test_modules(path.read_text(encoding="utf-8") if source is None else source, keep_comments=False)
        texts[path] = text
        consts: dict[str, str] = {}
        rel = rel_posix(path)
        for match in _CONST_DEF_RE.finditer(text):
            line = offset_to_line(text, match.start())
            consts[match.group("ident")] = match.group("name")
            add(match.group("name"), Site(rel, line, "const"))
        per_file_consts[path] = consts
        for ident, name in consts.items():
            global_consts.setdefault(ident, name)

    for path in files:
        text = texts[path]
        if "env" not in text:
            continue
        rel = rel_posix(path)
        for match in _LITERAL_READ_RE.finditer(text):
            line = offset_to_line(text, match.start())
            add(match.group("name"), Site(rel, line, "read"))
        for match in _CONST_READ_RE.finditer(text):
            ident = match.group("ident")
            name = per_file_consts[path].get(ident) or global_consts.get(ident)
            if name is None:
                continue
            line = offset_to_line(text, match.start())
            add(name, Site(rel, line, "read"))
        for match in _HELPER_READ_RE.finditer(text):
            if match.group("helper") in _HELPER_EXCLUDE:
                continue
            line = offset_to_line(text, match.start())
            add(match.group("name"), Site(rel, line, "helper"))
        for match in _HELPER_CONST_READ_RE.finditer(text):
            if match.group("helper") in _HELPER_EXCLUDE:
                continue
            ident = match.group("ident")
            name = per_file_consts[path].get(ident) or global_consts.get(ident)
            if name is not None:
                line = offset_to_line(text, match.start())
                add(name, Site(rel, line, "helper"))
        for match in _ENV_FILTER_DEFAULT_RE.finditer(text):
            line = offset_to_line(text, match.start())
            add(
                ENV_FILTER_DEFAULT_VARIABLE,
                Site(rel, line, "helper"),
            )
        for match in _ENV_FILTER_NAMED_RE.finditer(text):
            line = offset_to_line(text, match.start())
            add(match.group("name"), Site(rel, line, "helper"))

    for variable in variables.values():
        variable.sites = sorted(set(variable.sites))
    return variables


def markdown_cell(text: str) -> str:
    return text.replace("|", "\\|").replace("\n", " ")


def render_table(variables: list[Variable]) -> list[str]:
    lines = ["| Variable | Defined at | Description |", "|---|---|---|"]
    for variable in variables:
        location = ", ".join(f"`{path}`" for path in variable.site_paths())
        lines.append(
            f"| `{variable.name}` | {location} | {markdown_cell(DESCRIPTIONS.get(variable.name, ''))} |"
        )
    return lines


def render(variables: dict[str, Variable]) -> str:
    ordered = sorted(variables.values(), key=lambda variable: variable.name)
    project = [variable for variable in ordered if variable.is_project_variable]
    external = [variable for variable in ordered if not variable.is_project_variable]
    lines = [
        "# Environment Variable Reference",
        "",
        f"<!-- Generated by `{GENERATOR_COMMAND}`. Do not edit by hand. -->",
        "",
        "Environment variables read by the AgentDesk binary, derived from `src/`.",
        "Test-only modules and `#[cfg(test)]` items are excluded. `Defined at`",
        "lists each source file once: the file defining the name constant first when",
        "one exists, then the other files that read the variable, in path order.",
        "Line numbers are left out so edits that only shift lines do not change this",
        "file. `Description` comes from the variable-name table in",
        "`scripts/env_descriptions.py` and is blank when the table has no entry.",
        "",
        f"Regenerate with `{GENERATOR_COMMAND}`; CI fails when this file drifts.",
        "",
        f"- AgentDesk variables (`AGENTDESK_*`, `ADK_*`): {len(project)}",
        f"- Platform and third-party variables: {len(external)}",
        "",
        "## AgentDesk variables",
        "",
        *render_table(project),
        "",
        "## Platform and third-party variables",
        "",
        *render_table(external),
        "",
    ]
    return "\n".join(lines)


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument(
        "--output",
        type=Path,
        default=OUTPUT_DOC,
        help="destination markdown path (default: docs/generated/env-reference.md)",
    )
    parser.add_argument(
        "--stdout",
        action="store_true",
        help="print the rendered document instead of writing it",
    )
    args = parser.parse_args(argv)

    sources: dict[Path, str] = {}
    variables = collect_variables(production_rust_files(sources), sources)
    rendered = render(variables)
    if args.stdout:
        sys.stdout.write(rendered)
        return 0
    args.output.parent.mkdir(parents=True, exist_ok=True)
    args.output.write_text(rendered, encoding="utf-8")
    project = sum(1 for variable in variables.values() if variable.is_project_variable)
    print(
        f"wrote {args.output.relative_to(REPO_ROOT).as_posix()}: "
        f"{project} AgentDesk variables, {len(variables) - project} other"
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
