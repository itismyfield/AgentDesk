#!/usr/bin/env python3

from __future__ import annotations

import argparse
import difflib
import json
import os
import re
import sys
from collections import Counter
from dataclasses import dataclass
from datetime import date, datetime, timedelta, timezone
from typing import Callable, Iterable, Iterator
from pathlib import Path

try:
    from rust_cfg import attribute_conditions, cfg_conditions_gate, demote_uncomposed_feature_mounts
    from rust_cfg import feature_gates_under_negated_mounts as rust_cfg_feature_gates_under_negated_mounts
    from rust_cfg import cfg_requires_test as _shared_cfg_requires_test
    from rust_lex import COMMENT, LITERAL, RustSource, blank_segments
except ModuleNotFoundError:  # loaded by path from another cwd
    sys.path.append(str(Path(__file__).resolve().parent))
    from rust_cfg import attribute_conditions, cfg_conditions_gate, demote_uncomposed_feature_mounts
    from rust_cfg import feature_gates_under_negated_mounts as rust_cfg_feature_gates_under_negated_mounts
    from rust_cfg import cfg_requires_test as _shared_cfg_requires_test
    from rust_lex import COMMENT, LITERAL, RustSource, blank_segments

REPO_ROOT = Path(__file__).resolve().parent.parent
SRC_ROOT = REPO_ROOT / "src"
GENERATED_DOCS_DIR = REPO_ROOT / "docs" / "generated"
ARCHITECTURE_DOC = REPO_ROOT / "ARCHITECTURE.md"
ARCHITECTURE_SRC_TREE_START = "<!-- BEGIN GENERATED: SRC TREE -->"
ARCHITECTURE_SRC_TREE_END = "<!-- END GENERATED: SRC TREE -->"
ARCHITECTURE_TOP_LEVEL_MAP_START = "<!-- BEGIN GENERATED: TOP LEVEL MODULE MAP -->"
ARCHITECTURE_TOP_LEVEL_MAP_END = "<!-- END GENERATED: TOP LEVEL MODULE MAP -->"
GIANT_FILE_THRESHOLD = 1000
HTTP_METHODS = ("delete", "get", "head", "options", "patch", "post", "put")
TEST_FILE_NAMES = {"integration_tests.rs", "tests.rs"}
GIANT_FILE_REGISTRY = REPO_ROOT / "scripts" / "giant_file_registry.toml"
GIANT_FILE_REGISTRY_DOC = GENERATED_DOCS_DIR / "giant-file-registry.md"
GIANT_FILE_ISSUE_SNAPSHOT_MAX_AGE = timedelta(days=30)
GIANT_FILE_CLOSED_ISSUE_TRANSITION_LIST = (
    REPO_ROOT / "scripts" / "giant_file_closed_issue_transition_list.txt"
)
GIANT_FILE_ISSUE_RATCHET_KEYS = (
    "closed_deadline_entries",
    "transition_list_entries",
)
GIANT_FILE_ISSUE_RATCHET_WRITER = (
    "python3 scripts/refresh_giant_file_issue_metadata.py && "
    "git add scripts/giant_file_issue_metadata.json"
)

# Only whole test *modules* count as test LoC — inline `#[cfg(test)]` guards on
# production struct fields, conditional logic, or test-only helper fns left in
# the module body remain production code because they shape the compiled-out
# test seams of the production surface.
#
# A module's `#[cfg(...)]` attribute gates it to test-only builds when the
# predicate *requires* the `test` flag. `cfg_requires_test` evaluates this
# with the shared `rust_cfg` evaluator, which also reads
# `any(test, feature = "test-support")` as `test`. Predicates that do not
# remove the module from production builds — `not(test)` (production-only) and
# `any(test, …)` (compiles when the other option is set) — are rejected.

# `#[cfg(...)]` attribute immediately before a (optionally attributed, optionally
# `pub`) `mod <name> {` declaration. The cfg body is captured for structural
# evaluation; the `mod` open brace anchors the test-module body.
# The predicate stays inside a single attribute (`[^]]`), and only further
# attributes or whitespace may sit between the cfg and the `mod` keyword — so an
# inline `#[cfg(test)]` guarding a function does not spuriously bind to a later
# `mod`. Callers match on comment- and literal-blanked code (`_active_views`),
# so a comment there counts as whitespace and a commented-out cfg as nothing.
_CFG_MOD_RE = re.compile(
    r"#\[cfg\((?P<predicate>[^]]*?)\)\]"
    r"\s*(?:#\[[^\]]*\]\s*)*(?:pub(?:\([^)]*\))?\s+)?"
    r"mod\s+[A-Za-z_][A-Za-z0-9_]*\s*\{",
)


def cfg_requires_test(predicate: str) -> bool:
    """Return True when a `#[cfg(<predicate>)]` compiles only under `test` (see `rust_cfg`)."""

    return _shared_cfg_requires_test(predicate)

TOP_LEVEL_MODULE_PURPOSES = {
    "adk_base_lib.rs": "Library root of the `adk-base` workspace crate; builds the seed `domain` value contracts and `utils` pure helpers in place, which the parent re-exports under their old paths.",
    "adk_discord_lib.rs": "Library root of the `adk-discord` workspace crate; builds the Discord delivery, recovery, queue and session relay modules in place, which the parent re-exports under their old paths.",
    "adk_engine_lib.rs": "Library root of the `adk-engine` workspace crate; builds the engine modules (policy engine, dispatch, kanban, auto-queue, turn orchestration, services) in place, which the parent re-exports under their old paths.",
    "adk_runtime_lib.rs": "Library root of the `adk-runtime` workspace crate; builds the runtime modules (config, db, logging, the provider/TUI/session services) in place, which the parent re-exports under their old paths.",
    "adk_test_support_lib.rs": "Library root of the `adk-test-support` workspace crate; builds the `test_support` capped waits, serialized runtimes, lock holder records and source lexer in place for dev-dependencies only, which the parent re-exports under `#[cfg(test)]`.",
    "upper_relay_lib.rs": "Library root of the `adk-upper-relay` workspace crate; builds the relay lib tests that left the root lib-test binary in place under their root module paths, so a moved test keeps its name and only its binary ID changes.",
    "api_caller_observability.rs": "Request-principal classification and uniform log-only API caller attribution records for identity-consuming mutation paths.",
    "bootstrap.rs": "Builds config, database, policy engine, and shared app state before launch.",
    "cli/": "Operator-facing CLI commands, direct API shims, migrations, and Discord send helpers.",
    "compat/": "Centralised home for compatibility/legacy/fallback shims (#1076). Each public item carries a `REMOVE_WHEN` comment so retirement is grep-driven.",
    "app_state.rs": "Shared HTTP route-handler state (`AppState`); lives at crate root below server+services so service-layer handlers reference it without a service→server backflow.",
    "config/": "Config newtypes extracted from the `config.rs` facade, including the provider-keyed `AgentChannels` map.",
    "config.rs": "`agentdesk.yaml` parsing, configuration defaults, and shared test env helpers.",
    "config_live_reload.rs": "Hot-reloads `agentdesk.yaml` without a restart: a debounced `notify` watcher pre-validates edits and atomically swaps a process-global config snapshot, keeping the running config on failure and reporting restart-required infra changes.",
    "credential.rs": "Reads runtime credential files such as Discord bot tokens from the AgentDesk root.",
    "db/": "PostgreSQL access layer, migration helpers, and schema authority.",
    "dispatch/": "Dispatch context construction, review metadata, and worktree targeting.",
    "domain/": "Shared pure values and static contracts.",
    "engine/": "QuickJS policy runtime, hook wiring, transition logic, and Rust-JS bridge ops.",
    "enum_label_macros.rs": "Shared macro that defines enum variants alongside their string labels and generates an exhaustive `as_str` method.",
    "error.rs": "Shared HTTP and policy error type with typed codes and JSON response helpers.",
    "eventbus.rs": "In-process broadcast event bus (history/replay/batching) shared by the WS server layer and background services without a service→server backflow.",
    "github/": "GitHub sync, issue triage, and Definition-of-Done mirroring.",
    "high_risk_recovery.rs": "PG-only high-risk recovery tests for boot reconciliation and review refire paths.",
    "ke_assembly_test_host.rs": "Mounts KE assembly tests that use the root Discord registry and runtime fixtures.",
    "ke_auto_queue_test_host.rs": "Test-only host for KE auto-queue, dispatch, and database tests that use root-crate items.",
    "ke_auto_queue_unix_test_host.rs": "Unix test host for KE auto-queue and database tests that use root-crate items.",
    "ke_engine_test_host.rs": "Test-only host for KE policy engine tests that use root-crate items.",
    "ke_engine_test_support.rs": "Supplies the root test policy engine constructor with the Discord slot-row guard.",
    "ke_engine_unix_test_host.rs": "Unix test host for KE policy engine tests gated on `cfg(all(test, unix))`.",
    "ke_services_test_host.rs": "Mounts KE service tests that use root and Discord fixtures.",
    "ke_services_unix_test_host.rs": "Mounts KE service tests under `cfg(all(test, unix))`.",
    "ke_routines_tests.rs": "Test-only host that declares KE routine and scheduled-message tests calling root-crate items.",
    "krx_claude_tests.rs": "Shares the Claude Herdr first-input fixtures with KE, ROOT, and Discord tests.",
    "krx_claude_tests/": "Test files moved out of KRX claude modules because they call root-crate items.",
    "krx_config_tests.rs": "Test-only host that declares KRX config/services tests calling root-crate items, so they leave the KRX crate.",
    "krx_config_tests/": "Test functions moved out of KRX config/services inline test modules because they call root-crate items.",
    "krx_config_unix_tests.rs": "Test-only host for KRX config tests (config_live_reload, test_instance) declared under cfg(all(test, unix)) that call root-crate items.",
    "krx_db_b_tests.rs": "Test-only host that declares the second slice of KRX db tests calling root-crate items.",
    "krx_db_tests.rs": "Test-only host that declares KRX db tests calling root-crate items, so they leave the KRX crate.",
    "krx_services_tests.rs": "Test-only host that declares KRX services tests (cluster) calling root-crate items, so they leave the KRX crate.",
    "krx_services_tests/": "Test functions moved out of KRX services test files because they call root-crate items.",
    "krx_session_host_tests.rs": "Test-only host that declares KRX session_host tests calling root-crate items, so they leave the KRX crate.",
    "krx_tui_o_tests.rs": "Test-only host that declares KRX tui_o tests calling root-crate items, so they leave the KRX crate.",
    "krx_tui_o_unix_tests.rs": "Test-only host for KRX tui_o tests originally gated on `cfg(all(test, unix))` that call root-crate items.",
    "test_env_panic_probe.rs": "Isolated test-fixture panic and environment restoration probes.",
    "test_support.rs": "Test-only Rust source lexer that strips comments and masks literals for `include_str!` guards.",
    "test_support/": "Test runtime that holds fixture serialization for the whole async body.",
    "intake_consent_authority.rs": "Owns the opaque before-effects consent proof and mounts the service issuer gated by worker-private scope keys.",
    "kanban/": "High-level kanban orchestration, state machine facade, and shared test support.",
    "launch.rs": "Starts the Tokio runtime and hands off to server boot.",
    "launch/": "Test-only hosts that declare KE tests calling root-crate items, so they leave the KE crate.",
    "lib.rs": "Library crate boundary that exposes the server/CLI modules for the slim binary entry point and tests.",
    "logging/": "Shared tracing adapters and tests for structured correlation fields.",
    "logging.rs": "Tracing span helpers that stamp dispatch, card, agent, and hook context onto logs.",
    "main.rs": "Binary entry point. Dispatches CLI commands or boots the server runtime.",
    "phase_gate.rs": "Immutable typed phase-gate declarations and snapshot compatibility checks shared by HTTP, policy dispatch, and durable reducers.",
    "pipeline.rs": "Pipeline stage loading, resolution, and transition helpers.",
    "queue_contract.rs": "Queue field compatibility contracts shared by planner prompts, API documentation, and runtime-facing consumers.",
    "receipt.rs": "Receipt parsing and workspace attribution helpers.",
    "reconcile.rs": "Boot-time reconciliation for persisted state and dispatch-runtime drift.",
    "reconcile/": "Reconcile tests moved out of the inline module because they call root-crate items.",
    "manual_intervention.rs": "Manual intervention parsing and helpers shared by Discord reply/requeue flows.",
    "runtime_layout/": "Managed runtime layout, memory-path migration, shared prompt sync, and skill deployment.",
    "server/": "Axum server boot, routes, workers, background loops, and WebSocket broadcast.",
    "services/": "Core runtime services: provider runners, Discord bot, queueing, memory, and platform helpers.",
    "supervisor/": "Runtime supervisor signals and recovery decisions for orphaned or stalled work.",
    "ui/": "Compatibility shims for persisted UI/session types used by the Discord runtime.",
    "utils/": "Shared formatting and Unicode-safe string utilities.",
}

FN_RE = re.compile(
    r"^\s*(?:pub(?:\([^)]*\))?\s+)?(?:async\s+)?fn\s+([A-Za-z_][A-Za-z0-9_]*)\s*\(",
    re.MULTILINE,
)


@dataclass(frozen=True)
class ModuleEntry:
    module_path: str
    file_path: str
    line_count: int
    prod_line_count: int
    test_line_count: int
    flags: tuple[str, ...]


@dataclass(frozen=True)
class GiantFileRegistration:
    file_path: str
    decision: str
    owner: str
    deadline: str
    decompose_issue: str
    keep_reason: str
    prod_line_count: int


# Kept as a module seam so registry validation has deterministic date coverage.
def today_utc() -> date:
    if value := os.environ.get("GIANT_FILE_EVALUATION_DATE"):
        return date.fromisoformat(value)
    return datetime.now(timezone.utc).date()


# Kept as a separate seam so issue-snapshot freshness tests do not control the
# deadline clock used by ``build_giant_registrations``.
def now_utc() -> datetime:
    return datetime.now(timezone.utc)


@dataclass(frozen=True)
class RouteEntry:
    method: str
    path: str
    handler: str
    handler_source: str
    route_decl: str


@dataclass(frozen=True)
class WorkerEntry:
    worker: str
    kind: str
    target: str
    source: str
    notes: str


@dataclass(frozen=True)
class ModuleFileDeclaration:
    parent: Path
    name: str
    child_paths: tuple[Path, ...]
    requires_test: bool
    # Raw cfg bodies on the declaration and its enclosing inline modules.
    conditions: tuple[str, ...] = ()
    feature_dependent: bool = False


class ParseError(RuntimeError):
    pass


def read_text(path: Path) -> str:
    return path.read_text(encoding="utf-8")


def line_count(text: str) -> int:
    return len(text.splitlines())


def test_line_count(text: str) -> int:
    """Count lines that live inside ``#[cfg(test)] mod`` blocks.

    Whole ``*_tests.rs`` files are already excluded from the production set by
    :func:`is_test_file`; this splits the remaining files so the giant-file
    signal tracks the *production* review surface rather than inline test
    fixtures (#3036).
    """

    return len(test_line_numbers(text))


def test_line_numbers(text: str) -> set[int]:
    """Line numbers covered by ``#[cfg(test)] mod`` blocks (1-based)."""

    total = line_count(text)
    test_lines: set[int] = set()
    if "#[cfg(" not in text or "mod" not in text:
        return test_lines  # `_CFG_MOD_RE` cannot match the blanked view either
    code, view = _active_views(text)
    for match in _CFG_MOD_RE.finditer(code):
        if not cfg_requires_test(view[match.start("predicate") : match.end("predicate")]):
            continue
        brace = code.rindex("{", match.start(), match.end())
        try:
            _body, end = scan_balanced(text, brace, "{", "}")
        except ParseError:
            continue
        start_line = offset_to_line(text, match.start())
        end_line = offset_to_line(text, end)
        for line in range(start_line, end_line + 1):
            if 1 <= line <= total:
                test_lines.add(line)
    return test_lines


def split_prod_test_lines(text: str) -> tuple[int, int]:
    total = line_count(text)
    test = test_line_count(text)
    return total - test, test


def rel_posix(path: Path) -> str:
    try:
        return path.relative_to(REPO_ROOT).as_posix()
    except ValueError:
        return path.resolve().relative_to(REPO_ROOT.resolve()).as_posix()


def offset_to_line(text: str, offset: int) -> int:
    return text.count("\n", 0, offset) + 1


def is_test_file(path: Path) -> bool:
    return path.name.endswith("_tests.rs") or path.name in TEST_FILE_NAMES


def all_rust_files() -> list[Path]:
    if not SRC_ROOT.is_dir():
        return []
    return sorted(path for path in SRC_ROOT.rglob("*.rs") if path.is_file())


def production_rust_files() -> list[Path]:
    return sorted(
        path
        for path in SRC_ROOT.rglob("*.rs")
        if path.is_file() and not is_test_file(path)
    )


def is_inventory_ignored(path: Path) -> bool:
    return path.name == "__pycache__" or path.name.startswith(".")


def top_level_src_entries() -> list[Path]:
    return sorted(
        (path for path in SRC_ROOT.iterdir() if not is_inventory_ignored(path)),
        key=lambda child: (child.is_file(), child.name),
    )


def top_level_src_key(path: Path) -> str:
    return f"{path.name}/" if path.is_dir() else path.name


def module_path_for_file(path: Path) -> str:
    rel = path.relative_to(SRC_ROOT)
    if rel.name == "main.rs":
        return "crate"
    if rel.name == "mod.rs":
        parts = rel.parts[:-1]
    else:
        parts = rel.with_suffix("").parts
    if not parts:
        return "crate"
    return "::".join(parts)


def format_path_with_line(path: Path, line: int) -> str:
    return f"`{rel_posix(path)}:{line}`"


def strip_wrapping_whitespace(text: str) -> str:
    return " ".join(text.strip().split())


def split_raw_string_start(text: str, index: int) -> tuple[int, int] | None:
    if text[index] != "r":
        return None
    cursor = index + 1
    hashes = 0
    while cursor < len(text) and text[cursor] == "#":
        hashes += 1
        cursor += 1
    if cursor < len(text) and text[cursor] == '"':
        return cursor + 1, hashes
    return None


def char_literal_length(text: str, index: int) -> int | None:
    """Return the length of a Rust char literal starting at ``index``.

    ``text[index]`` is assumed to be ``'``. Returns the number of characters
    that make up a genuine char literal (e.g. ``'a'`` -> 3, ``'\\n'`` -> 4,
    ``'\\u{1F600}'`` -> the full escape) or ``None`` when the ``'`` actually
    begins a lifetime (``'a``, ``'static``, ``'_``) rather than a char literal.

    Distinguishing the two matters because a lifetime is *not* terminated by a
    closing quote; treating it as a char literal makes the scanner swallow
    everything up to the next stray ``'`` and corrupts brace balancing (#3028).
    """

    end = len(text)
    if index >= end or text[index] != "'":
        return None
    body = index + 1
    if body >= end:
        return None
    if text[body] == "\\":
        # Escaped char literal (``'\n'``, ``'\\'``, ``'\''``, ``'\x41'``,
        # ``'\u{1F600}'`` ...). First fully consume the escape sequence that
        # follows the backslash, *then* require the closing quote. Consuming
        # the escape is what makes ``'\''`` (escaped quote) and ``'\\'``
        # (escaped backslash) parse correctly: the first char after ``\`` is
        # part of the escape and must never be mistaken for the terminator.
        cursor = body + 1  # first char of the escape sequence
        if cursor >= end:
            return None
        esc = text[cursor]
        if esc == "\n":
            return None
        if esc == "x":
            # ``\xNN`` -- two hex digits.
            cursor += 1 + 2
        elif esc == "u":
            # ``\u{...}`` -- braced hex escape.
            cursor += 1
            if cursor >= end or text[cursor] != "{":
                return None
            close = text.find("}", cursor)
            if close == -1:
                return None
            cursor = close + 1
        else:
            # Simple single-char escape: ``\n \t \r \\ \' \" \0`` etc.
            cursor += 1
        # The closing quote must immediately follow the escape sequence.
        if cursor < end and text[cursor] == "'":
            return cursor - index + 1
        return None
    # Non-escaped: a char literal holds exactly one char then a closing quote.
    if body + 1 < end and text[body + 1] == "'":
        return 3
    # Otherwise this is a lifetime (``'a``, ``'static`` ...), not a char.
    return None


def scan_balanced(text: str, open_index: int, open_char: str = "(", close_char: str = ")") -> tuple[str, int]:
    if text[open_index] != open_char:
        raise ParseError(f"expected {open_char!r} at offset {open_index}")
    depth = 0
    index = open_index
    in_string = False
    escape = False
    raw_hashes: int | None = None
    line_comment = False
    block_comment_depth = 0
    while index < len(text):
        ch = text[index]

        if line_comment:
            if ch == "\n":
                line_comment = False
            index += 1
            continue

        if block_comment_depth:
            if text.startswith("/*", index):
                block_comment_depth += 1
                index += 2
                continue
            if text.startswith("*/", index):
                block_comment_depth -= 1
                index += 2
                continue
            index += 1
            continue

        if in_string:
            if raw_hashes is not None:
                if ch == '"' and text[index + 1 : index + 1 + raw_hashes] == "#" * raw_hashes:
                    closing_hashes = raw_hashes
                    in_string = False
                    raw_hashes = None
                    index += 1 + closing_hashes
                    continue
                index += 1
                continue
            if escape:
                escape = False
                index += 1
                continue
            if ch == "\\":
                escape = True
                index += 1
                continue
            if ch == '"':
                in_string = False
            index += 1
            continue

        raw_start = split_raw_string_start(text, index)
        if raw_start is not None:
            index, raw_hashes = raw_start
            in_string = True
            continue
        # Byte-string / raw-byte-string / byte-char literals: b"..", br#".."#, b'x'.
        if ch == "b" and index + 1 < len(text):
            byte_raw = split_raw_string_start(text, index + 1)
            if byte_raw is not None:
                index, raw_hashes = byte_raw
                in_string = True
                continue
            if text[index + 1] == '"':
                in_string = True
                index += 2
                continue
            if text[index + 1] == "'":
                byte_len = char_literal_length(text, index + 1)
                if byte_len is not None:
                    index += 1 + byte_len
                    continue
        if text.startswith("//", index):
            line_comment = True
            index += 2
            continue
        if text.startswith("/*", index):
            block_comment_depth = 1
            index += 2
            continue
        if ch == '"':
            in_string = True
            index += 1
            continue
        if ch == "'":
            char_len = char_literal_length(text, index)
            if char_len is not None:
                index += char_len
                continue
            # Lifetime (``'a``, ``'static`` ...): skip only the quote.
            index += 1
            continue
        if ch == open_char:
            depth += 1
        elif ch == close_char:
            depth -= 1
            if depth == 0:
                return text[open_index + 1 : index], index + 1
        index += 1
    raise ParseError(f"unterminated balanced segment starting at offset {open_index}")


def split_top_level(text: str, delimiter: str = ",", maxsplit: int = 1) -> list[str]:
    parts: list[str] = []
    last = 0
    depth_paren = 0
    depth_brace = 0
    depth_bracket = 0
    index = 0
    in_string = False
    escape = False
    raw_hashes: int | None = None
    line_comment = False
    block_comment_depth = 0

    while index < len(text):
        ch = text[index]

        if line_comment:
            if ch == "\n":
                line_comment = False
            index += 1
            continue

        if block_comment_depth:
            if text.startswith("/*", index):
                block_comment_depth += 1
                index += 2
                continue
            if text.startswith("*/", index):
                block_comment_depth -= 1
                index += 2
                continue
            index += 1
            continue

        if in_string:
            if raw_hashes is not None:
                if ch == '"' and text[index + 1 : index + 1 + raw_hashes] == "#" * raw_hashes:
                    closing_hashes = raw_hashes
                    in_string = False
                    raw_hashes = None
                    index += 1 + closing_hashes
                    continue
                index += 1
                continue
            if escape:
                escape = False
                index += 1
                continue
            if ch == "\\":
                escape = True
                index += 1
                continue
            if ch == '"':
                in_string = False
            index += 1
            continue

        raw_start = split_raw_string_start(text, index)
        if raw_start is not None:
            index, raw_hashes = raw_start
            in_string = True
            continue
        # Byte-string / raw-byte-string / byte-char literals: b"..", br#".."#, b'x'.
        if ch == "b" and index + 1 < len(text):
            byte_raw = split_raw_string_start(text, index + 1)
            if byte_raw is not None:
                index, raw_hashes = byte_raw
                in_string = True
                continue
            if text[index + 1] == '"':
                in_string = True
                index += 2
                continue
            if text[index + 1] == "'":
                byte_len = char_literal_length(text, index + 1)
                if byte_len is not None:
                    index += 1 + byte_len
                    continue
        if text.startswith("//", index):
            line_comment = True
            index += 2
            continue
        if text.startswith("/*", index):
            block_comment_depth = 1
            index += 2
            continue
        if ch == '"':
            in_string = True
            index += 1
            continue
        if ch == "'":
            char_len = char_literal_length(text, index)
            if char_len is not None:
                index += char_len
                continue
            # Lifetime (``'a``, ``'static`` ...): skip only the quote.
            index += 1
            continue
        if ch == "(":
            depth_paren += 1
        elif ch == ")":
            depth_paren -= 1
        elif ch == "{":
            depth_brace += 1
        elif ch == "}":
            depth_brace -= 1
        elif ch == "[":
            depth_bracket += 1
        elif ch == "]":
            depth_bracket -= 1
        elif (
            ch == delimiter
            and depth_paren == 0
            and depth_brace == 0
            and depth_bracket == 0
        ):
            parts.append(text[last:index])
            last = index + 1
            if len(parts) == maxsplit:
                parts.append(text[last:])
                return parts
        index += 1

    parts.append(text[last:])
    return parts


def build_function_index(paths: list[Path]) -> tuple[dict[Path, dict[str, int]], dict[str, list[tuple[Path, int]]]]:
    by_file: dict[Path, dict[str, int]] = {}
    by_name: dict[str, list[tuple[Path, int]]] = {}
    for path in paths:
        text = read_text(path)
        functions: dict[str, int] = {}
        for match in FN_RE.finditer(text):
            fn_name = match.group(1)
            fn_line = offset_to_line(text, match.start())
            functions[fn_name] = fn_line
            by_name.setdefault(fn_name, []).append((path, fn_line))
        by_file[path] = functions
    return by_file, by_name


def resolve_function_source(
    handler_expr: str,
    by_file: dict[Path, dict[str, int]],
    by_name: dict[str, list[tuple[Path, int]]],
) -> tuple[Path, int] | None:
    handler_expr = handler_expr.strip()
    if "|" in handler_expr:
        return None

    parts = [part for part in handler_expr.split("::") if part not in {"crate", "self", "super"}]
    if not parts:
        return None

    fn_name = parts[-1]
    module_parts = parts[:-1]
    candidates: list[Path] = []
    candidate_dirs: list[Path] = []

    if module_parts:
        if module_parts[0] == "ws":
            rel = Path(*module_parts)
            candidates.extend(
                [
                    REPO_ROOT / "src" / "server" / f"{rel}.rs",
                    REPO_ROOT / "src" / "server" / rel / "mod.rs",
                ]
            )
            candidate_dirs.append(REPO_ROOT / "src" / "server" / rel)
        else:
            rel = Path(*module_parts)
            candidates.extend(
                [
                    REPO_ROOT / "src" / "server" / "routes" / f"{rel}.rs",
                    REPO_ROOT / "src" / "server" / "routes" / rel / "mod.rs",
                ]
            )
            candidate_dirs.append(REPO_ROOT / "src" / "server" / "routes" / rel)

    for candidate in candidates:
        if candidate.exists() and fn_name in by_file.get(candidate, {}):
            return candidate, by_file[candidate][fn_name]

    for candidate_dir in candidate_dirs:
        if candidate_dir.is_dir():
            for candidate in sorted(candidate_dir.rglob("*.rs")):
                if is_test_file(candidate):
                    continue
                if fn_name in by_file.get(candidate, {}):
                    return candidate, by_file[candidate][fn_name]

    matches = by_name.get(fn_name, [])
    if len(matches) == 1:
        return matches[0]
    return None


# File-module and inline-module declarations, capturing immediately preceding
# attributes in any order. The test-only module graph uses this for `#[cfg]`,
# `#[path]`, and inline test-module context; the older `_MOD_DECL_RE` name is
# kept as an alias for callers/tests that intentionally inspect this parser.
# Attributes start at `#`, so a whitespace run (blanked prose) is not rescanned at every offset.
_MOD_DECL_RE = re.compile(
    r"(?P<attrs>(?:#\[[^\]]*\]\s*)*)"
    r"(?:pub(?:\([^)]*\))?\s+)?mod\s+"
    r"(?P<name>[A-Za-z_][A-Za-z0-9_]*)\s*"
    r"(?P<kind>[{;])",
    re.MULTILINE,
)
_PATH_ATTR_RE = re.compile(r'#\[\s*path\s*=\s*"(?P<path>[^"]+)"\s*\]')


@dataclass(frozen=True)
class _InlineModuleContext:
    end: int
    module_dir: Path
    requires_test: bool
    conditions: tuple[str, ...] = ()


def _active_views(text: str) -> tuple[str, str]:
    """(comments and literals blanked, comments blanked) at ``text``'s offsets.

    Matching on the first keeps commented-out or quoted attributes inactive;
    reading the same span from the second keeps the real literals.
    """
    return blank_segments(text, {COMMENT, LITERAL}, {COMMENT})


def _active_attrs(pattern: re.Pattern[str], code: str, view: str) -> Iterator[re.Match[str]]:
    """Matches of ``pattern`` in ``view`` that start at real code in ``code``."""
    return (match for match in pattern.finditer(view) if code[match.start()] == "#")


def _path_attr(code: str, view: str) -> str | None:
    match = next(_active_attrs(_PATH_ATTR_RE, code, view), None)
    return match.group("path") if match else None


_WORKSPACE_LIB_ROOT_RE = re.compile(r"adk_[a-z0-9_]+_lib\.rs")


def _file_module_dir(parent: Path) -> Path:
    # Workspace crates build `src/adk_*_lib.rs` as their lib root, so children sit beside it like lib.rs.
    if parent.name in {"lib.rs", "main.rs", "mod.rs"} or _WORKSPACE_LIB_ROOT_RE.fullmatch(parent.name):
        return parent.parent
    return parent.parent / parent.stem


def _declared_child_paths(
    parent: Path,
    name: str,
    *,
    base: Path | None = None,
    path_attr: str | None = None,
) -> tuple[Path, ...]:
    """Resolve the file(s) a `mod <name>;` declaration in ``parent`` points to."""

    if path_attr is not None:
        path_base = base if base is not None else parent.parent
        return ((path_base / path_attr).resolve(),)
    base = base or _file_module_dir(parent)
    return ((base / f"{name}.rs").resolve(), (base / name / "mod.rs").resolve())


def _module_file_declarations(
    parent: Path,
    text: str,
    *,
    parent_requires_test: bool = False,
    views: tuple[str, str] | None = None,
) -> list[ModuleFileDeclaration]:
    declarations: list[ModuleFileDeclaration] = []
    contexts: list[_InlineModuleContext] = []
    if "mod" not in text:
        return declarations
    code, view = views if views is not None else _active_views(text)
    for match in _MOD_DECL_RE.finditer(code):
        start = match.start()
        contexts = [context for context in contexts if start < context.end]
        attrs_code = match.group("attrs") or ""
        attrs = view[match.start("attrs") : match.end("attrs")] if attrs_code else ""
        conditions = (contexts[-1].conditions if contexts else ()) + attribute_conditions(attrs)
        gate = cfg_conditions_gate(conditions)
        requires_test = parent_requires_test or gate is not None
        name = match.group("name")

        if match.group("kind") == "{":
            try:
                _body, end = scan_balanced(text, match.end() - 1, "{", "}")
            except ParseError:
                continue
            base = contexts[-1].module_dir if contexts else _file_module_dir(parent)
            contexts.append(
                _InlineModuleContext(
                    end=end,
                    module_dir=base / name,
                    requires_test=requires_test,
                    conditions=conditions,
                )
            )
            continue

        base = contexts[-1].module_dir if contexts else None
        declarations.append(
            ModuleFileDeclaration(
                parent=parent,
                name=name,
                child_paths=_declared_child_paths(
                    parent,
                    name,
                    base=base,
                    path_attr=_path_attr(attrs_code, attrs),
                ),
                requires_test=requires_test,
                conditions=conditions,
                feature_dependent=gate == "feature" and not parent_requires_test,
            )
        )
    return declarations


def test_only_module_files(
    production_files: Iterable[Path] | None = None,
    *,
    all_files: Iterable[Path] | None = None,
    read_text_fn: Callable[[Path], str] = read_text,
    parsed_sources: dict[Path, RustSource] | None = None,
) -> set[Path]:
    """Files whose module is declared *only* under a test-requiring cfg.

    A test-gated parent excludes its whole fixture subtree from the production
    giant-file surface (#3036). A module mounted in both contexts stays production.
    """
    if parsed_sources is not None:
        read_text_fn = lambda path: parsed_sources[path].text
    prod_file_items = list(production_files or production_rust_files())
    prod_by_resolved = {path.resolve(): path for path in prod_file_items}
    prod_files = list(prod_by_resolved)
    source_files = [path.resolve() for path in (all_files or all_rust_files())]
    prod_file_set = set(prod_files)
    declarations_by_parent: dict[Path, list[ModuleFileDeclaration]] = {}
    for path in source_files:
        try:
            text = read_text_fn(path)
        except (OSError, UnicodeDecodeError):
            continue
        declarations_by_parent[path] = _module_file_declarations(
            path,
            text,
            parent_requires_test=is_test_file(path),
            views=parsed_sources[path].active_views if parsed_sources is not None else None,
        )
    read_code = None if parsed_sources is None else lambda path: parsed_sources[path].cfg_code()
    declarations_by_parent = demote_uncomposed_feature_mounts(declarations_by_parent, read_text_fn, read_code=read_code)
    result: set[Path] = set()
    while True:
        test_targets: set[Path] = set()
        prod_targets: set[Path] = set()
        for parent, declarations in declarations_by_parent.items():
            parent_is_test = is_test_file(parent) or parent in result
            for declaration in declarations:
                target_set = (
                    test_targets
                    if (parent_is_test or declaration.requires_test)
                    else prod_targets
                )
                target_set.update(declaration.child_paths)

        test_only_dirs = [
            target.parent
            for target in (test_targets - prod_targets)
            if target.name == "mod.rs"
        ]
        next_result: set[Path] = set()
        direct_test_only = test_targets - prod_targets
        test_only_dir_set = set(test_only_dirs)
        for path in prod_files:
            if path in direct_test_only or not test_only_dir_set.isdisjoint(path.parents):
                next_result.add(path)

        if next_result == result:
            return {
                prod_by_resolved[path] for path in next_result if path in prod_file_set
            }
        result = next_result


def collect_modules() -> list[ModuleEntry]:
    modules: list[ModuleEntry] = []
    test_only = test_only_module_files()
    for path in production_rust_files():
        text = read_text(path)
        total = line_count(text)
        if path in test_only:
            # Whole file is reached only through a test-gated parent `mod`; count
            # every line as test so the production surface is not frozen (#3036).
            prod_lines, test_lines = 0, total
        else:
            prod_lines, test_lines = split_prod_test_lines(text)
        flags: list[str] = []
        # Giant-file freezing keys off *production* LoC so that a module which
        # is only large because of inline test fixtures is not frozen against
        # legitimate prod-side bugfixes or further test growth (#3036).
        if prod_lines >= GIANT_FILE_THRESHOLD:
            flags.append("giant-file")
        modules.append(
            ModuleEntry(
                module_path=module_path_for_file(path),
                file_path=rel_posix(path),
                line_count=total,
                prod_line_count=prod_lines,
                test_line_count=test_lines,
                flags=tuple(flags),
            )
        )
    modules.sort(key=lambda item: item.module_path)
    return modules


_REGISTRY_SECTION_RE = re.compile(r"^\[(?P<name>\[?[A-Za-z0-9_.-]+\]?)\]$")
_REGISTRY_LIST_KV_RE = re.compile(r'^"(?P<value>[^"]+)"\s*,?\s*$')
_REGISTRY_KV_RE = re.compile(r'^(?P<key>[A-Za-z0-9_]+)\s*=\s*"(?P<value>[^"]*)"$')
_REGISTRY_ARRAY_RE = re.compile(r"^(?P<name>[A-Za-z0-9_]+)\s*=\s*\[\s*(?P<rest>.*)$")
_DEADLINE_RE = re.compile(r"^\d{4}-\d{2}-\d{2}$")
_ISSUE_RE = re.compile(r"^#(?P<number>[1-9]\d*)$")
_REGISTRY_ENTRY_FIELDS = ("file",)
_REGISTRY_ARRAY_NAMES = ("grandfathered", "grandfathered_baseline_paths")
_PLACEHOLDER_VALUES = frozenset({"tbd", "unknown", "none", "umbrella"})
_DECOMPOSE_ISSUE_SELF_REFERENCE = "#4519"
_DECISION_SHRINK = "shrink"
_DECISION_KEEP = "keep"
GIANT_FILE_ISSUE_METADATA = REPO_ROOT / "scripts" / "giant_file_issue_metadata.json"


def _is_real_value(value: str) -> bool:
    return bool(value.strip()) and value.strip().lower() not in _PLACEHOLDER_VALUES


def _parse_deadline(value: str) -> date | None:
    if not _DEADLINE_RE.fullmatch(value):
        return None
    try:
        return date.fromisoformat(value)
    except ValueError:
        return None


def _is_real_decompose_issue(value: str) -> bool:
    match = _ISSUE_RE.fullmatch(value.strip())
    return match is not None and value.strip() != _DECOMPOSE_ISSUE_SELF_REFERENCE


def load_giant_file_issue_snapshot(
) -> tuple[dict[int, dict[str, object]], dict[str, int]]:
    """Read structured issue truth; stale planning data warns without blocking measurement."""
    try:
        payload = json.loads(read_text(GIANT_FILE_ISSUE_METADATA))
    except (OSError, json.JSONDecodeError) as error:
        raise ParseError(f"invalid giant-file issue metadata: {error}") from error
    if not isinstance(payload, dict):
        raise ParseError("giant-file issue metadata must be a JSON object")
    if payload.get("schema_version") != 2 or not isinstance(payload.get("issues"), list):
        raise ParseError("giant-file issue metadata must use schema_version 2 and an issues list")
    raw_ratchets = payload.get("ratchets")
    if not isinstance(raw_ratchets, dict):
        raise ParseError("giant-file issue metadata must include a ratchets object")
    ratchets: dict[str, int] = {}
    for key in GIANT_FILE_ISSUE_RATCHET_KEYS:
        value = raw_ratchets.get(key)
        if not isinstance(value, int) or isinstance(value, bool) or value < 0:
            raise ParseError(
                f"giant-file issue metadata ratchets.{key} must be a non-negative integer"
            )
        ratchets[key] = value
    refreshed_at = payload.get("refreshed_at")
    if not isinstance(refreshed_at, str):
        raise ParseError("giant-file issue metadata must include a refreshed_at UTC timestamp")
    try:
        refreshed = datetime.strptime(refreshed_at, "%Y-%m-%dT%H:%M:%SZ").replace(
            tzinfo=timezone.utc
        )
    except ValueError as error:
        raise ParseError(
            "giant-file issue metadata refreshed_at must use YYYY-MM-DDTHH:MM:SSZ"
        ) from error
    snapshot_age = now_utc() - refreshed
    if snapshot_age < timedelta(0):
        print("WARNING: giant-file issue metadata refreshed_at is in the future", file=sys.stderr)
    if snapshot_age > GIANT_FILE_ISSUE_SNAPSHOT_MAX_AGE:
        fresh_through = refreshed + GIANT_FILE_ISSUE_SNAPSHOT_MAX_AGE
        issue_refs = ", ".join(f"#{issue.get('number')}" for issue in payload["issues"]
                               if isinstance(issue, dict))
        staleness_problem = (
            f"{GIANT_FILE_ISSUE_METADATA}: giant-file issue metadata "
            "snapshot is older than 30 days; freshness "
            f"expired after {fresh_through.strftime('%Y-%m-%dT%H:%M:%SZ')}; "
            f"issues {issue_refs}; optional refresh: "
            "`python3 scripts/refresh_giant_file_issue_metadata.py`"
        )
        print(f"WARNING: {staleness_problem}", file=sys.stderr)
    issues: dict[int, dict[str, object]] = {}
    for issue in payload["issues"]:
        if not isinstance(issue, dict):
            raise ParseError(f"invalid giant-file issue metadata record: {issue!r}")
        number = issue.get("number")
        state = issue.get("state")
        title = issue.get("title")
        owners = issue.get("owners")
        files = issue.get("files")
        if (
            not isinstance(number, int)
            or isinstance(number, bool)
            or number <= 0
            or not isinstance(state, str)
            or state not in {"open", "closed"}
            or not isinstance(title, str)
            or not _is_real_value(title)
            or not isinstance(owners, list)
            or not owners
            or any(not isinstance(owner, str) or not _is_real_value(owner) for owner in owners)
            or not isinstance(files, list)
            or not files
            or any(
                not isinstance(file, str) or not file.startswith("src/") or not file.endswith(".rs")
                for file in files
            )
            or len(files) != len(set(files))
            or number in issues
        ):
            raise ParseError(f"invalid or duplicate giant-file issue metadata record: {issue!r}")
        issues[number] = issue
    return issues, ratchets


def load_giant_file_issue_metadata() -> dict[int, dict[str, object]]:
    """Return checked-in open/closed issue truth after snapshot validation."""
    issues, _ratchets = load_giant_file_issue_snapshot()
    return issues


def load_giant_file_issue_ratchets() -> dict[str, int]:
    """Return checked-in closed-deadline and transition-list baselines."""
    _issues, ratchets = load_giant_file_issue_snapshot()
    return ratchets


def load_giant_file_closed_issue_transition_list() -> set[str]:
    """Load registry paths temporarily allowed to retain closed deadlines."""
    if not GIANT_FILE_CLOSED_ISSUE_TRANSITION_LIST.is_file():
        raise ParseError(
            f"giant-file closed-issue transition list missing: "
            f"{rel_posix(GIANT_FILE_CLOSED_ISSUE_TRANSITION_LIST)}"
        )

    allowed_paths: set[str] = set()
    for line in read_text(GIANT_FILE_CLOSED_ISSUE_TRANSITION_LIST).splitlines():
        line = line.strip()
        if not line or line.startswith("#"):
            continue
        if line.startswith("src/"):
            allowed_paths.add(line)

    return allowed_paths


def giant_file_issue_ratchet_problems(
    *,
    closed_deadline_entries: int,
    transition_list_entries: int,
    baselines: dict[str, int],
) -> list[str]:
    """Describe advisory planning counts against snapshot baselines."""
    measured = {
        "closed_deadline_entries": closed_deadline_entries,
        "transition_list_entries": transition_list_entries,
    }
    labels = {
        "closed_deadline_entries": "closed deadline entries",
        "transition_list_entries": "closed-issue transition-list entries",
    }
    problems: list[str] = []
    for key in GIANT_FILE_ISSUE_RATCHET_KEYS:
        current = measured[key]
        baseline = baselines[key]
        if current > baseline:
            problems.append(
                f"giant-file {labels[key]} grew from snapshot baseline {baseline} "
                f"to {current}; advisory count in {rel_posix(GIANT_FILE_ISSUE_METADATA)}"
            )
        elif current < baseline:
            problems.append(
                f"giant-file {labels[key]} shrank from snapshot baseline {baseline} "
                f"to {current}; optional snapshot refresh: "
                f"`{GIANT_FILE_ISSUE_RATCHET_WRITER}`"
            )
    return problems


def giant_file_closed_deadline_ratchet_paths(
    closed_registry_paths: set[str],
    *,
    registered_paths: set[str],
    transition_paths: set[str],
    prod_loc: dict[str, int],
    retain_transition_only: bool,
) -> set[str]:
    """Return the paths governed by the closed-deadline count ratchet.

    Progress snapshots retain frozen transition authority for a same-path root
    after it drops below the giant threshold. Those transition-only retired
    paths therefore remain closed-deadline debt until the transition list is
    changed by a separately authorized follow-up.
    """
    measured = set(closed_registry_paths)
    if retain_transition_only:
        measured.update(
            path
            for path in transition_paths - registered_paths
            if 0 <= prod_loc.get(path, GIANT_FILE_THRESHOLD) < GIANT_FILE_THRESHOLD
        )
    return measured


def validate_decompose_issue_metadata(
    path: str,
    owner: str,
    decompose_issue: str,
    issues: dict[int, dict[str, object]],
) -> str | None:
    match = _ISSUE_RE.fullmatch(decompose_issue.strip())
    if match is None:
        return None
    number = int(match.group("number"))
    issue = issues.get(number)
    if issue is None:
        return f"[[entry]] {path!r} decompose_issue #{number} is absent from checked-in issue metadata"
    owners = issue["owners"]
    if owner not in owners:
        return (
            f"[[entry]] {path!r} owner {owner!r} is outside decompose_issue #{number} "
            f"owner scope {owners!r}"
        )
    files = issue["files"]
    if path not in files:
        return (
            f"[[entry]] {path!r} is not an explicit candidate in decompose_issue "
            f"#{number} checked-in file scope"
        )
    return None


def closed_decompose_issue_problem(
    path: str,
    decompose_issue: str,
    issues: dict[int, dict[str, object]],
    deadline: str = "",
) -> str | None:
    """Name one registry entry whose checked-in issue state is closed."""
    match = _ISSUE_RE.fullmatch(decompose_issue.strip())
    if match is None:
        return None
    number = int(match.group("number"))
    issue = issues.get(number)
    if issue is None or issue["state"] != "closed":
        return None
    return (
        f"[[entry]] {path!r} has a dead deadline {deadline!r}: decompose_issue #{number} "
        "is closed in the checked-in issue snapshot"
    )


def giant_deadline_warning(path: str, deadline: str, issue: str) -> str:
    return f"WARNING: giant-file overdue: {path}; deadline {deadline}; decompose_issue {issue}"


def _markdown_table_value(value: str) -> str:
    """Normalize registry metadata before interpolating it into Markdown cells."""
    return (
        value.replace("\\", "\\\\")
        .replace("|", "\\|")
        .replace("\r\n", " ")
        .replace("\r", " ")
        .replace("\n", " ")
    )


def _strip_toml_comment(line: str) -> str:
    in_string = False
    for index, ch in enumerate(line):
        if ch == '"':
            in_string = not in_string
        elif ch == "#" and not in_string:
            return line[:index].rstrip()
    return line.rstrip()


def load_giant_file_registry() -> tuple[list[str], list[dict[str, str]], list[str] | None]:
    """Parse the tiny TOML subset used by the giant-file registry.

    Supports the ``grandfathered`` and ``grandfathered_baseline_paths`` string
    arrays (each possibly spread over multiple lines) and any number of
    ``[[entry]]`` tables with quoted string values. Avoids a hard dependency on
    ``tomllib`` so the check runs on the same interpreters as the existing audit
    scripts. Returns ``(grandfathered, entries, baseline_paths)`` where
    ``baseline_paths`` is ``None`` if the array is absent.
    """

    if not GIANT_FILE_REGISTRY.is_file():
        raise ParseError(f"giant-file registry metadata missing: {rel_posix(GIANT_FILE_REGISTRY)}")

    arrays: dict[str, list[str]] = {}
    seen_arrays: set[str] = set()
    entries: list[dict[str, str]] = []
    current_entry: dict[str, str] | None = None
    active_array: str | None = None

    def consume_array_tokens(target: list[str], text: str) -> bool:
        """Append quoted paths from ``text``; return True when the array closes."""
        closed = False
        if "]" in text:
            text, _after = text.split("]", 1)
            closed = True
        for token in text.split(","):
            token = token.strip()
            if not token:
                continue
            match = _REGISTRY_LIST_KV_RE.fullmatch(token + ",")
            if match is None:
                raise ParseError(f"unparsable registry array entry: {token!r}")
            target.append(match.group("value"))
        return closed

    for raw_line in read_text(GIANT_FILE_REGISTRY).splitlines():
        line = _strip_toml_comment(raw_line).strip()
        if not line:
            continue

        if active_array is not None:
            if consume_array_tokens(arrays[active_array], line):
                active_array = None
            continue

        section = _REGISTRY_SECTION_RE.fullmatch(line)
        if section:
            name = section.group("name")
            if name == "[entry]":
                current_entry = {}
                entries.append(current_entry)
            else:
                current_entry = None
            continue

        array_open = _REGISTRY_ARRAY_RE.fullmatch(line)
        if array_open and array_open.group("name") in _REGISTRY_ARRAY_NAMES:
            name = array_open.group("name")
            if name in seen_arrays:
                raise ParseError(f"duplicate registry array: {name!r}")
            seen_arrays.add(name)
            arrays[name] = []
            current_entry = None
            if not consume_array_tokens(arrays[name], array_open.group("rest")):
                active_array = name
            continue

        if current_entry is not None:
            kv = _REGISTRY_KV_RE.fullmatch(line)
            if kv is None:
                raise ParseError(f"unparsable registry entry line: {line!r}")
            current_entry[kv.group("key")] = kv.group("value")

    baseline_paths = arrays.get("grandfathered_baseline_paths")
    return arrays.get("grandfathered", []), entries, baseline_paths


def build_giant_registrations(
    modules: list[ModuleEntry],
    *,
    allow_overdue: bool = False,
    evaluation_date: date | None = None,
) -> list[GiantFileRegistration]:
    """Build measured giant rows and warn about planning metadata drift.

    Unreadable or malformed inputs still raise; size gates consume measurements
    independently of owner, deadline, registration and issue bookkeeping.
    """

    grandfathered, entries, baseline_paths = load_giant_file_registry()
    issue_metadata = load_giant_file_issue_metadata()
    transition_list = load_giant_file_closed_issue_transition_list()
    issue_ratchets = load_giant_file_issue_ratchets()
    prod_giants = {
        entry.file_path: entry.prod_line_count
        for entry in modules
        if "giant-file" in entry.flags
    }
    prod_loc = {entry.file_path: entry.prod_line_count for entry in modules}

    problems: list[str] = []
    closed_registry_paths: set[str] = set()
    seen: set[str] = set()

    # Report grandfathered paths outside the frozen planning snapshot.
    # Size measurements and planning metadata are advisory.
    if baseline_paths is None:
        problems.append(
            "missing `grandfathered_baseline_paths` array in "
            f"{rel_posix(GIANT_FILE_REGISTRY)}"
        )
    else:
        baseline_set = set(baseline_paths)
        for path in sorted(set(grandfathered) - baseline_set):
            problems.append(
                f"grandfathered path {path!r} is not in the frozen "
                "`grandfathered_baseline_paths` baseline; new giants must be "
                "registered as an [[entry]] with shrink(owner + deadline + issue) "
                "or keep(owner + reason) instead of grandfathered"
            )

    registrations: list[GiantFileRegistration] = []
    for entry in entries:
        missing = [field for field in _REGISTRY_ENTRY_FIELDS if not entry.get(field)]
        if missing:
            problems.append(
                f"[[entry]] {entry.get('file', '<no file>')!r} missing required "
                f"field(s): {', '.join(missing)}"
            )
            if not entry.get("file"):
                continue
        path = entry["file"]
        # Registrations created before #4519 have no decision; retain their
        # established decomposition contract by treating omission as `shrink`.
        decision = entry.get("decision", _DECISION_SHRINK)
        owner = entry.get("owner", "")
        deadline = entry.get("deadline", "")
        decompose_issue = entry.get("decompose_issue", "")
        keep_reason = entry.get("keep_reason", "")
        if decision not in {_DECISION_SHRINK, _DECISION_KEEP}:
            problems.append(
                f"[[entry]] {path!r} decision {decision!r} must be `shrink` or `keep`"
            )
        elif decision == _DECISION_SHRINK:
            if not _is_real_value(owner):
                problems.append(f"[[entry]] {path!r} shrink requires a real owner")
            parsed_deadline = _parse_deadline(deadline)
            if parsed_deadline is None:
                problems.append(
                    f"[[entry]] {path!r} shrink deadline {deadline!r} is not a calendar-valid YYYY-MM-DD"
                )
            elif parsed_deadline < (evaluation_date or today_utc()) and not allow_overdue:
                print(giant_deadline_warning(path, deadline, decompose_issue), file=sys.stderr)
            if not _is_real_decompose_issue(decompose_issue):
                problems.append(
                    f"[[entry]] {path!r} shrink decompose_issue {decompose_issue!r} must be a real numeric issue and cannot be #4519"
                )
            else:
                issue_problem = validate_decompose_issue_metadata(
                    path, owner, decompose_issue, issue_metadata
                )
                if issue_problem:
                    problems.append(issue_problem)
                closed_issue_problem = closed_decompose_issue_problem(
                    path, decompose_issue, issue_metadata, deadline
                )
                if closed_issue_problem:
                    closed_registry_paths.add(path)
                    problems.append(closed_issue_problem)
            if keep_reason:
                problems.append(f"[[entry]] {path!r} shrink forbids keep_reason")
        elif decision == _DECISION_KEEP:
            if not _is_real_value(owner):
                problems.append(f"[[entry]] {path!r} keep requires a real owner")
            if not _is_real_value(keep_reason):
                problems.append(f"[[entry]] {path!r} keep requires a substantive keep_reason")
            if deadline:
                problems.append(f"[[entry]] {path!r} keep forbids deadline")
            if decompose_issue:
                problems.append(f"[[entry]] {path!r} keep forbids decompose_issue")
        if path in seen:
            problems.append(f"duplicate registry path: {path!r}")
        seen.add(path)
        prod = prod_giants.get(path)
        if prod is None:
            problems.append(
                f"ghost registration: [[entry]] {path!r} is no longer a prod-giant "
                f"(>= {GIANT_FILE_THRESHOLD} prod lines); remove it once decomposed"
            )
            continue
        registrations.append(
            GiantFileRegistration(
                file_path=path,
                decision=decision,
                owner=owner,
                deadline=deadline,
                decompose_issue=decompose_issue,
                keep_reason=keep_reason,
                prod_line_count=prod,
            )
        )

    for path in grandfathered:
        if path in seen:
            problems.append(f"duplicate registry path: {path!r}")
            continue
        seen.add(path)
        prod = prod_giants.get(path)
        if prod is None:
            problems.append(
                f"ghost registration: grandfathered {path!r} is no longer a "
                f"prod-giant (>= {GIANT_FILE_THRESHOLD} prod lines); remove it"
            )
            continue
        registrations.append(
            GiantFileRegistration(
                file_path=path,
                decision="",
                owner="",
                deadline="",
                decompose_issue="",
                keep_reason="",
                prod_line_count=prod,
            )
        )

    unregistered = sorted(set(prod_giants) - seen)
    for path in unregistered:
        problems.append(
            f"unregistered giant: {path!r} has {prod_giants[path]} prod lines "
            f"(>= {GIANT_FILE_THRESHOLD}) but is missing from "
            f"{rel_posix(GIANT_FILE_REGISTRY)}; add an [[entry]] with "
            "shrink(owner + deadline + issue) or keep(owner + reason)"
        )
        registrations.append(GiantFileRegistration(path, "", "", "", "", "", prod_giants[path]))

    awaiting_backfill = [reg.file_path for reg in registrations if not reg.decision]
    if awaiting_backfill:
        problems.append(
            "grandfathered metadata backfill is closed; promote every remaining path "
            "to an explicit [[entry]] decision: " + ", ".join(sorted(awaiting_backfill))
        )

    # A progress snapshot retains frozen transition authority after a same-path
    # root drops below the giant threshold; direct generation warns about it.
    registry_paths = {reg.file_path for reg in registrations}
    closed_deadline_paths = giant_file_closed_deadline_ratchet_paths(
        closed_registry_paths,
        registered_paths=registry_paths,
        transition_paths=transition_list,
        prod_loc=prod_loc,
        retain_transition_only=allow_overdue,
    )
    retired_transition = closed_deadline_paths - closed_registry_paths
    # Validate transition list entries exist in registry (no orphans)
    if transition_list:
        orphan_entries = transition_list - registry_paths
        for orphan in sorted(orphan_entries - retired_transition):
            problems.append(
                f"transition list entry {orphan!r} is not in the registry or is not a giant file; "
                "remove it from the transition list or add it to the registry"
            )

    problems.extend(
        giant_file_issue_ratchet_problems(
            closed_deadline_entries=len(closed_deadline_paths),
            transition_list_entries=len(transition_list),
            baselines=issue_ratchets,
        )
    )

    if problems:
        for problem in sorted(problems):
            print(f"WARNING: giant-file registry: {problem}", file=sys.stderr)

    registrations.sort(key=lambda item: item.file_path)
    return registrations


def giant_file_snapshot(root: Path, *, evaluation_date: date | None = None) -> dict[str, object]:
    """Evaluate structured giant truth; only proven-retirement debt is collected."""
    root = root.resolve()
    rooted_paths = {
        "REPO_ROOT": root,
        "SRC_ROOT": root / "src",
        "GIANT_FILE_REGISTRY": root / "scripts" / "giant_file_registry.toml",
        "GIANT_FILE_ISSUE_METADATA": root / "scripts" / "giant_file_issue_metadata.json",
        "GIANT_FILE_CLOSED_ISSUE_TRANSITION_LIST": root / "scripts" / "giant_file_closed_issue_transition_list.txt",
    }
    previous = {name: globals()[name] for name in rooted_paths}
    try:
        globals().update(rooted_paths)
        modules = collect_modules()
        registrations = build_giant_registrations(modules, allow_overdue=True,
                                                   evaluation_date=evaluation_date)
    finally:
        globals().update(previous)
    effective_date = evaluation_date or today_utc()
    metadata = {item.file_path: (item.decision, item.owner, item.deadline,
                                 item.decompose_issue, item.keep_reason)
                for item in registrations}
    return {
        "modules": {item.file_path: item.prod_line_count for item in modules},
        "raw_modules": {item.file_path: item.line_count for item in modules},
        "registrations": metadata,
        "overdue": sorted(
            item.file_path
            for item in registrations
            if item.decision == _DECISION_SHRINK
            and (deadline := _parse_deadline(item.deadline)) is not None
            and deadline < effective_date
        ),
    }


def render_giant_file_registry(registrations: list[GiantFileRegistration]) -> str:
    tracked = [reg for reg in registrations if reg.decision]
    grandfathered = [reg for reg in registrations if not reg.decision]
    lines = [
        "# Giant-file Registry",
        "",
        "> Generated by `python3 scripts/generate_inventory_docs.py` from "
        "`scripts/giant_file_registry.toml`. Do not edit manually.",
        "",
        f"- Giant-file threshold: `>= {GIANT_FILE_THRESHOLD}` production lines "
        "(excludes `#[cfg(test)] mod` blocks).",
        f"- Registered giant files: `{len(registrations)}`",
        f"- Tracked (decision + owner): `{len(tracked)}`",
        f"- Grandfathered (awaiting owner/decision backfill or decomposition): "
        f"`{len(grandfathered)}`",
        "",
        "## Tracked Decisions",
        "",
        "| Path | Prod | Decision | Owner | Deadline | Decompose Issue | Keep Reason |",
        "| --- | ---: | --- | --- | --- | --- | --- |",
    ]
    if tracked:
        for reg in tracked:
            lines.append(
                f"| `{_markdown_table_value(reg.file_path)}` | {reg.prod_line_count} | "
                f"{_markdown_table_value(reg.decision)} | {_markdown_table_value(reg.owner)} | "
                f"{_markdown_table_value(reg.deadline)} | "
                f"{_markdown_table_value(reg.decompose_issue)} | "
                f"{_markdown_table_value(reg.keep_reason)} |"
            )
    else:
        lines.append("| _none_ | | | | | | |")
    lines.extend(
        [
            "",
            "## Grandfathered",
            "",
            "> Predate the decision mandate (#4519). Each must be decomposed "
            "(drops off this list) or promoted to shrink(owner + deadline + issue) "
            "or keep(owner + reason).",
            "",
            "| Path | Prod |",
            "| --- | ---: |",
        ]
    )
    for reg in grandfathered:
        lines.append(f"| `{reg.file_path}` | {reg.prod_line_count} |")
    lines.append("")
    return "\n".join(lines)


def extract_call_args(text: str, match: re.Match[str]) -> tuple[str, int]:
    open_index = match.end() - 1
    args, end_index = scan_balanced(text, open_index)
    return args, end_index


def parse_method_chain(method_expr: str) -> list[tuple[str, str]]:
    entries: list[tuple[str, str]] = []
    index = 0
    while index < len(method_expr):
        while index < len(method_expr) and method_expr[index] in " \t\r\n.":
            index += 1
        matched = False
        for method in HTTP_METHODS:
            prefix = method_expr[index : index + len(method)]
            next_index = index + len(method)
            if prefix == method and next_index < len(method_expr) and method_expr[next_index] == "(":
                handler, end_index = scan_balanced(method_expr, next_index)
                entries.append((method.upper(), handler.strip()))
                index = end_index
                matched = True
                break
        if not matched:
            break
    if not entries:
        raise ParseError(f"could not parse route methods from: {strip_wrapping_whitespace(method_expr)!r}")
    return entries


def parse_route_file(
    path: Path,
    path_prefix: str,
    by_file: dict[Path, dict[str, int]],
    by_name: dict[str, list[tuple[Path, int]]],
) -> list[RouteEntry]:
    text = read_text(path)
    entries: list[RouteEntry] = []
    route_re = re.compile(r"\.route\s*\(")
    for match in route_re.finditer(text):
        args, _ = extract_call_args(text, match)
        pieces = split_top_level(args, maxsplit=1)
        if len(pieces) != 2:
            raise ParseError(f"expected route(path, handler) in {path}")
        path_expr = pieces[0].strip()
        methods_expr = pieces[1].strip()
        if not path_expr.startswith('"') or not path_expr.endswith('"'):
            raise ParseError(f"unsupported non-literal path {path_expr!r} in {path}")
        route_path = path_expr[1:-1]
        decl_line = offset_to_line(text, match.start())
        for method, handler in parse_method_chain(methods_expr):
            resolved = resolve_function_source(handler, by_file, by_name)
            if resolved is None and "::" not in handler and handler in by_file.get(path, {}):
                resolved = (path, by_file[path][handler])
            if resolved is None:
                raise ParseError(f"could not resolve handler source for {handler!r}")
            handler_path, handler_line = resolved
            entries.append(
                RouteEntry(
                    method=method,
                    path=f"{path_prefix}{route_path}",
                    handler=f"`{handler}`",
                    handler_source=format_path_with_line(handler_path, handler_line),
                    route_decl=format_path_with_line(path, decl_line),
                )
            )
    return entries


def find_function_body(text: str, fn_name: str) -> tuple[str, int]:
    match = re.search(
        rf"(?:pub(?:\([^)]*\))?\s+)?(?:async\s+)?fn\s+{re.escape(fn_name)}\s*\(",
        text,
    )
    if match is None:
        raise ParseError(f"could not find function {fn_name}")
    open_brace = text.find("{", match.end())
    if open_brace == -1:
        raise ParseError(f"could not find body for function {fn_name}")
    body, _ = scan_balanced(text, open_brace, open_char="{", close_char="}")
    return body, open_brace + 1


def _router_source_path_from_merge_expr(expr: str, routes_root: Path) -> Path:
    stripped = expr.strip()
    domain_match = re.match(
        r"^(?:(?:crate::server::routes|self)::)?domains::"
        r"(?P<module>[A-Za-z_][A-Za-z0-9_]*)::router\s*\(",
        stripped,
    )
    if domain_match:
        source_path = routes_root / "domains" / f"{domain_match.group('module')}.rs"
    else:
        top_level_match = re.match(
            r"^(?:(?:crate::server::routes|self)::)?"
            r"(?P<module>[A-Za-z_][A-Za-z0-9_]*)::router\s*\(",
            stripped,
        )
        if top_level_match is None:
            raise ParseError(
                "unsupported compose_api_router merge expression: "
                f"{strip_wrapping_whitespace(stripped)!r}"
            )
        source_path = routes_root / f"{top_level_match.group('module')}.rs"

    if not source_path.exists():
        raise ParseError(
            "compose_api_router merge references missing router source: "
            f"{rel_posix(source_path) if source_path.is_relative_to(REPO_ROOT) else source_path}"
        )
    return source_path


def mounted_api_route_source_paths(
    routes_mod_path: Path | None = None,
    routes_root: Path | None = None,
) -> list[Path]:
    """Return route declaration files merged by ``compose_api_router``.

    ``src/server/web_surface.rs`` nests the composed API router under ``/api``. The
    composed router itself is centralized in ``src/server/routes/mod.rs``; parse
    that merge chain so coverage follows the actual mounted router graph instead
    of scanning files by convention.
    """

    if routes_mod_path is None:
        routes_mod_path = REPO_ROOT / "src" / "server" / "routes" / "mod.rs"
    if routes_root is None:
        routes_root = routes_mod_path.parent

    text = read_text(routes_mod_path)
    body, _offset = find_function_body(text, "compose_api_router")
    paths: list[Path] = []
    seen: set[Path] = set()
    for match in re.finditer(r"\.merge\s*\(", body):
        args, _end = extract_call_args(body, match)
        pieces = split_top_level(args, maxsplit=1)
        if len(pieces) != 1:
            raise ParseError(
                "expected one router expression in compose_api_router merge: "
                f"{strip_wrapping_whitespace(args)!r}"
            )
        source_path = _router_source_path_from_merge_expr(pieces[0], routes_root)
        if source_path not in seen:
            paths.append(source_path)
            seen.add(source_path)

    if not paths:
        raise ParseError(f"could not find merged API routers in {rel_posix(routes_mod_path)}")
    return paths


def collect_mounted_api_route_entries(
    function_paths: list[Path] | None = None,
    by_file: dict[Path, dict[str, int]] | None = None,
    by_name: dict[str, list[tuple[Path, int]]] | None = None,
) -> list[RouteEntry]:
    if by_file is None or by_name is None:
        if function_paths is None:
            function_paths = sorted(
                path
                for path in (REPO_ROOT / "src" / "server").rglob("*.rs")
                if path.is_file() and not is_test_file(path)
            )
        by_file, by_name = build_function_index(function_paths)

    route_entries: list[RouteEntry] = []
    for route_path in mounted_api_route_source_paths():
        route_entries.extend(parse_route_file(route_path, "/api", by_file, by_name))
    route_entries.sort(key=lambda entry: (entry.path, entry.method, entry.handler))
    return route_entries


def preceding_comment_block(text: str, offset: int) -> str:
    lines = text[:offset].splitlines()
    comments: list[str] = []
    cursor = len(lines) - 1
    while cursor >= 0:
        line = lines[cursor].rstrip()
        if not line:
            if comments:
                break
            cursor -= 1
            continue
        stripped = line.lstrip()
        if stripped.startswith("//"):
            comments.append(stripped[2:].strip())
            cursor -= 1
            continue
        break
    comments.reverse()
    return " ".join(comments)


def find_worker_target(inner: str) -> str:
    awaited_targets = re.findall(r"([A-Za-z_][A-Za-z0-9_:]*)\s*\([^;\n]*?\)\.await", inner, re.DOTALL)
    awaited_targets = [target for target in awaited_targets if not target.endswith("tick")]
    if awaited_targets:
        return awaited_targets[-1]
    block_on_match = re.search(r"block_on\(\s*([A-Za-z_][A-Za-z0-9_:]*)\s*\(", inner)
    if block_on_match is not None:
        return block_on_match.group(1)
    raise ParseError(f"could not infer worker target from block: {strip_wrapping_whitespace(inner)!r}")


def find_thread_name(prefix: str) -> str | None:
    match = re.search(r'\.name\("([^"]+)"', prefix)
    return match.group(1) if match else None


def collect_workers() -> list[WorkerEntry]:
    registry_path = REPO_ROOT / "src" / "server" / "worker_registry.rs"
    text = read_text(registry_path)
    workers: list[WorkerEntry] = []

    array_match = re.search(
        r"pub\(crate\)\s+const\s+WORKER_SPECS\s*:[^=]*=\s*\[(?P<body>.*?)\n\];",
        text,
        re.DOTALL,
    )
    if array_match is None:
        raise ParseError("could not locate WORKER_SPECS definition")

    spec_re = re.compile(r"WorkerSpec\s*\{(?P<body>.*?)\n\s*\}", re.DOTALL)
    kind_labels = {
        "TokioTask": "tokio::spawn",
        "DedicatedThread": "std::thread::spawn",
        "SpawnHelper": "spawn helper",
    }
    stage_labels = {
        "AfterBootReconcile": "after_boot_reconcile",
        "AfterWebsocketBroadcast": "after_websocket_broadcast",
    }
    restart_labels = {
        "SkipWhenDisabled": "skip_when_disabled",
        "LoopOwned": "loop_owned",
        "RestartableWithBudget": "restartable_with_budget",
        "ManualProcessRestart": "manual_process_restart",
    }
    shutdown_labels = {
        "RuntimeShutdown": "runtime_shutdown",
        "ProcessExit": "process_exit",
    }

    def capture(body: str, pattern: str, field: str) -> str:
        match = re.search(pattern, body)
        if match is None:
            raise ParseError(f"missing {field} in WORKER_SPECS entry: {strip_wrapping_whitespace(body)!r}")
        return match.group(1)

    array_body = array_match.group("body")
    for match in spec_re.finditer(array_body):
        body = match.group("body")
        full_offset = array_match.start("body") + match.start()
        line = offset_to_line(text, full_offset)
        worker = capture(body, r'name:\s*"([^"]+)"', "name")
        target = capture(body, r'target:\s*"([^"]+)"', "target")
        kind = kind_labels[capture(body, r"kind:\s*WorkerKind::([A-Za-z0-9_]+)", "kind")]
        stage = stage_labels[capture(body, r"start_stage:\s*WorkerStartStage::([A-Za-z0-9_]+)", "start_stage")]
        start_order = capture(body, r"start_order:\s*([0-9]+)", "start_order")
        restart = restart_labels[
            capture(
                body,
                r"restart_policy:\s*WorkerRestartPolicy::([A-Za-z0-9_]+)",
                "restart_policy",
            )
        ]
        shutdown = shutdown_labels[
            capture(
                body,
                r"shutdown_policy:\s*WorkerShutdownPolicy::([A-Za-z0-9_]+)",
                "shutdown_policy",
            )
        ]
        responsibility = capture(body, r'responsibility:\s*"([^"]+)"', "responsibility")
        owner = capture(body, r'owner:\s*"([^"]+)"', "owner")
        health_owner = capture(body, r'health_owner:\s*"([^"]+)"', "health_owner")
        notes = capture(body, r'notes:\s*"([^"]*)"', "notes")
        workers.append(
            WorkerEntry(
                worker=worker,
                kind=kind,
                target=f"`{target}`",
                source=format_path_with_line(registry_path, line),
                notes=(
                    f"stage={stage}; order={start_order}; restart={restart}; shutdown={shutdown}; "
                    f"owner={owner}; health={health_owner}; responsibility={responsibility}; {notes}"
                ),
            )
        )

    workers.sort(key=lambda item: int(item.source.rsplit(":", 1)[-1].rstrip("`")))
    return workers


def render_ascii_tree(root: Path) -> list[str]:
    lines: list[str] = [f"{root.name}/"]

    def walk(directory: Path, prefix: str) -> None:
        children = sorted(
            (child for child in directory.iterdir() if not is_inventory_ignored(child)),
            key=lambda child: (child.is_file(), child.name),
        )
        for index, child in enumerate(children):
            is_last = index == len(children) - 1
            branch = "└── " if is_last else "├── "
            label = child.name + ("/" if child.is_dir() else "")
            lines.append(f"{prefix}{branch}{label}")
            if child.is_dir():
                walk(child, prefix + ("    " if is_last else "│   "))

    walk(root, "")
    return lines


def replace_generated_block(
    text: str,
    start_marker: str,
    end_marker: str,
    replacement: str,
) -> str:
    start_index = text.find(start_marker)
    end_index = text.find(end_marker)
    if start_index == -1 or end_index == -1 or end_index < start_index:
        raise ParseError(f"could not locate generated block {start_marker!r} … {end_marker!r}")

    block_start = start_index + len(start_marker)
    return (
        text[:block_start]
        + "\n"
        + replacement.rstrip()
        + "\n"
        + text[end_index:]
    )


def render_architecture_doc() -> str:
    top_level_module_keys()
    current = read_text(ARCHITECTURE_DOC)
    current = replace_generated_block(
        current,
        ARCHITECTURE_SRC_TREE_START,
        ARCHITECTURE_SRC_TREE_END,
        "Run `python3 scripts/generate_inventory_docs.py --src-tree` for the current source tree.",
    )
    return replace_generated_block(
        current,
        ARCHITECTURE_TOP_LEVEL_MAP_START,
        ARCHITECTURE_TOP_LEVEL_MAP_END,
        "Run `python3 scripts/generate_inventory_docs.py --top-level-map` for the current module map.",
    )


def top_level_module_keys() -> list[str]:
    """Return the ordered top-level paths after validating purpose coverage."""
    entry_keys = [top_level_src_key(path) for path in top_level_src_entries()]
    missing = [key for key in entry_keys if key not in TOP_LEVEL_MODULE_PURPOSES]
    extra = sorted(key for key in TOP_LEVEL_MODULE_PURPOSES if key not in entry_keys)
    if missing or extra:
        problems: list[str] = []
        if missing:
            problems.append(f"missing descriptions for {', '.join(missing)}")
        if extra:
            problems.append(f"stale descriptions for {', '.join(extra)}")
        raise ParseError("top-level architecture map drift: " + "; ".join(problems))
    return entry_keys


def render_top_level_module_map() -> str:
    lines = [
        "> Generated by `python3 scripts/generate_inventory_docs.py --top-level-map`. Update `TOP_LEVEL_MODULE_PURPOSES` when `src/` top-level entries change.",
        "",
        "| Path | Purpose |",
        "| --- | --- |",
    ]
    for key in top_level_module_keys():
        lines.append(f"| `src/{key}` | {TOP_LEVEL_MODULE_PURPOSES[key]} |")
    lines.append("")
    return "\n".join(lines)


def render_module_inventory(entries: list[ModuleEntry]) -> str:
    namespace_counts = Counter(entry.module_path.split("::", 1)[0] for entry in entries)
    giant_count = sum(1 for entry in entries if "giant-file" in entry.flags)
    lines = [
        "# Module Inventory",
        "",
        "> Generated by `python3 scripts/generate_inventory_docs.py`. Do not edit manually.",
        "> Drift policy: see [docs/generated/README.md](README.md#generated-docs-drift-policy).",
        "",
        f"- Production Rust modules: `{len(entries)}`",
        f"- Giant-file threshold: `>= {GIANT_FILE_THRESHOLD}` production lines",
        f"- Giant files: `{giant_count}`",
        "",
        "> `Prod` excludes lines inside `#[cfg(test)] mod` blocks and whole",
        "> files reached only through test-only module declarations; the",
        "> giant-file flag tracks `Prod` so test fixtures do not freeze a module",
        "> (#3036/#4394). `Lines` is the raw total for reference.",
        "",
        "## Namespace Summary",
        "",
        "| Namespace | Modules |",
        "| --- | ---: |",
    ]
    for namespace, count in sorted(namespace_counts.items()):
        lines.append(f"| `{namespace}` | {count} |")
    lines.extend(
        [
            "",
            "## Detailed Inventory",
            "",
            "| Module | Path | Lines | Prod | Test | Flags |",
            "| --- | --- | ---: | ---: | ---: | --- |",
        ]
    )
    for entry in entries:
        flags = ", ".join(entry.flags) if entry.flags else ""
        lines.append(
            f"| `{entry.module_path}` | `{entry.file_path}` | {entry.line_count} | "
            f"{entry.prod_line_count} | {entry.test_line_count} | {flags} |"
        )
    lines.append("")
    return "\n".join(lines)


def render_route_inventory(entries: list[RouteEntry]) -> str:
    method_counts = Counter(entry.method for entry in entries)
    lines = [
        "# Route Inventory",
        "",
        "> Generated by `python3 scripts/generate_inventory_docs.py`. Do not edit manually.",
        "",
        f"- HTTP routes: `{len(entries)}`",
        f"- Methods: {', '.join(f'`{method}`={method_counts[method]}' for method in sorted(method_counts))}",
        "",
        "| Method | Path | Handler | Handler Source | Route Decl |",
        "| --- | --- | --- | --- | --- |",
    ]
    for entry in entries:
        lines.append(
            f"| `{entry.method}` | `{entry.path}` | {entry.handler} | {entry.handler_source} | {entry.route_decl} |"
        )
    lines.append("")
    return "\n".join(lines)


def render_worker_inventory(entries: list[WorkerEntry]) -> str:
    lines = [
        "# Bootstrap Worker Inventory",
        "",
        "> Generated by `python3 scripts/generate_inventory_docs.py`. Do not edit manually.",
        "",
        "- Scope: supervised worker specs registered in `server::worker_registry::WORKER_SPECS`.",
        f"- Workers: `{len(entries)}`",
        "",
        "| Worker | Kind | Target | Source | Notes |",
        "| --- | --- | --- | --- | --- |",
    ]
    for entry in entries:
        lines.append(
            f"| {entry.worker} | `{entry.kind}` | {entry.target} | {entry.source} | {entry.notes} |"
        )
    lines.append("")
    return "\n".join(lines)


def generated_route_inventory() -> str:
    """Collect and render only the mounted route inventory."""
    function_paths = sorted(
        path
        for path in (REPO_ROOT / "src" / "server").rglob("*.rs")
        if path.is_file() and not is_test_file(path)
    )
    by_file, by_name = build_function_index(function_paths)
    route_entries = collect_mounted_api_route_entries(function_paths, by_file, by_name)
    route_entries.extend(
        parse_route_file(REPO_ROOT / "src" / "server" / "web_surface.rs", "", by_file, by_name)
    )
    route_entries.sort(key=lambda entry: (entry.path, entry.method, entry.handler))
    return render_route_inventory(route_entries)


def giant_change_surface_document(modules: list[ModuleEntry]) -> tuple[Path, str]:
    path = REPO_ROOT / "docs/agent-maintenance/change-surfaces.md"
    current = read_text(path)
    start, end = "<!-- BEGIN GENERATED: GIANT PATHS -->", "<!-- END GENERATED: GIANT PATHS -->"
    body = "\n".join(["Measured giant paths (planning metadata remains manual):", "",
                      *(f"- `{entry.file_path}`" for entry in sorted(modules, key=lambda item: item.file_path)
                        if "giant-file" in entry.flags)])
    if start not in current and end not in current:
        return path, current.rstrip() + f"\n\n{start}\n{body}\n{end}\n"
    if current.count(start) != 1 or current.count(end) != 1:
        raise ParseError(f"ambiguous giant-path generated block in {rel_posix(path)}")
    return path, replace_generated_block(current, start, end, body)


def generated_documents(*, allow_overdue: bool = False) -> dict[Path, str]:
    module_entries = collect_modules()
    giant_registrations = build_giant_registrations(module_entries, allow_overdue=allow_overdue)
    route_inventory = generated_route_inventory()
    worker_entries = collect_workers()
    return {
        ARCHITECTURE_DOC: render_architecture_doc(),
        GENERATED_DOCS_DIR / "module-inventory.md": render_module_inventory(module_entries),
        GIANT_FILE_REGISTRY_DOC: render_giant_file_registry(giant_registrations),
        GENERATED_DOCS_DIR / "route-inventory.md": route_inventory,
        GENERATED_DOCS_DIR / "worker-inventory.md": render_worker_inventory(worker_entries),
    }


def write_documents(documents: dict[Path, str], check: bool) -> int:
    stale_paths: list[Path] = []
    wrote_files = False
    for path, content in documents.items():
        if check:
            current = path.read_text(encoding="utf-8") if path.exists() else None
            if current != content:
                stale_paths.append(path)
                print(f"stale generated doc: {rel_posix(path)}")
                if current is not None:
                    diff = difflib.unified_diff(
                        current.splitlines(),
                        content.splitlines(),
                        fromfile=f"{rel_posix(path)} (current)",
                        tofile=f"{rel_posix(path)} (expected)",
                        lineterm="",
                    )
                    for line in list(diff)[:80]:
                        print(line)
                continue
            print(f"up to date: {rel_posix(path)}")
            continue

        path.parent.mkdir(parents=True, exist_ok=True)
        current = path.read_text(encoding="utf-8") if path.exists() else None
        if current != content:
            path.write_text(content, encoding="utf-8")
            print(f"wrote {rel_posix(path)}")
            wrote_files = True
        else:
            print(f"unchanged {rel_posix(path)}")

    if stale_paths:
        print("")
        print("generated docs are stale; rerun `python3 scripts/generate_inventory_docs.py`")
        return 1

    if wrote_files:
        print("\nNOTE: Generated inventory changed. Check for existing open PRs to avoid duplicate inventory refreshes.")

    return 0


def parse_args() -> argparse.Namespace:
    parser = argparse.ArgumentParser(
        description="Generate deterministic code inventories or print an architecture view."
    )
    parser.add_argument(
        "--check",
        action="store_true",
        help="fail when committed generated docs differ from current source tree",
    )
    parser.add_argument("--review-docs-only", action="store_true",
                        help="write only ARCHITECTURE, route and worker tracked inventories")
    parser.add_argument("--sync-giant-docs", action="store_true",
                        help="refresh the measured giant-path block in change-surfaces.md")
    view = parser.add_mutually_exclusive_group()
    view.add_argument("--src-tree", action="store_true",
                      help="print the current src/ tree to stdout")
    view.add_argument("--top-level-map", action="store_true",
                      help="print the current top-level module map to stdout")
    args = parser.parse_args()
    if (args.src_tree or args.top_level_map) and (args.check or args.review_docs_only or args.sync_giant_docs):
        parser.error("--src-tree and --top-level-map cannot be combined with document generation options")
    return args


def main() -> int:
    args = parse_args()
    try:
        if args.src_tree:
            print("\n".join(render_ascii_tree(SRC_ROOT)))
            return 0
        if args.top_level_map:
            sys.stdout.write(render_top_level_module_map())
            return 0
        documents = generated_documents()
        if args.review_docs_only:
            documents = {path: content for path, content in documents.items()
                         if path == ARCHITECTURE_DOC or path.name in {"route-inventory.md", "worker-inventory.md"}}
        if args.sync_giant_docs:
            path, content = giant_change_surface_document(collect_modules())
            documents[path] = content
        return write_documents(documents, check=args.check)
    except ParseError as error:
        print(f"inventory generation failed: {error}", file=sys.stderr)
        return 2


if __name__ == "__main__":
    raise SystemExit(main())
