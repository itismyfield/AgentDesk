#!/usr/bin/env python3
"""Ratchet guard for blind `save_inflight_state(...)` writes (#4259).

`save_inflight_state` was the store-side "blind whole-blob write" half of the
inflight sidecar contract (src/services/discord/inflight/save_store.rs): it
serializes the WHOLE `InflightTurnState` row and clobbers whatever is on disk,
with no compare-and-set on turn identity. A concurrent turn that legitimately
re-owns the channel between a caller's snapshot and its write is silently
overwritten. The identity-guarded variant
`save_inflight_state_if_identity_unchanged(state, caller)`
(save_store/identity_gate.rs) refuses cross-turn re-ownership (returns
`GuardedSaveOutcome`); callers that can race same-turn writers must use a
lock-held narrow patch like the R4 bridge-entry seam so watcher progress is
preserved too.

This guard is a monotonic ceiling on the number of *production* blind
`save_inflight_state(` call sites. It may only ever go DOWN: converting a site
to the guarded variant (or a `_if_absent` / `_create_new` create-shaped variant)
drops the count, and the ceiling is lowered to match. It can never grow back, so
the blind-write debt converges to zero (#4259 PR-2..N do the per-track
conversions) without anyone having to remember to chase it. At baseline zero,
the blind helper and its facade re-export are `#[cfg(test)]`: production code
cannot name the API, so the compiler is the authoritative boundary and this
script remains the source inventory tripwire.

Only `src/services/discord/**/*.rs` is scanned. Test surfaces are excluded:
files named `tests.rs` / `*_tests.rs`, `*_test_support.rs` files whose `mod`
declaration carries a test or test-support cfg, and `#[cfg(test)]` / `#[cfg(all(test, ...))]`
modules/items (balanced-brace tracked). Suffixed variants
(`save_inflight_state_if_identity_unchanged`, `_in_root`, `_if_matches_identity`,
...) are NOT blind writes and are not counted — the regex requires `(` to follow
`save_inflight_state` directly. The `fn save_inflight_state(` definition itself is
skipped.

String/comment handling: a cross-line lexer (`StripState` / `strip_line`,
imported from `scripts/rust_lex.py`) blanks string literals
(normal strings with escapes, `b"…"`, and `r"…"` / `r#"…"#` raw strings — all
of which may span lines), char literals, `//` line comments, and nested
`/* … */` block comments BEFORE the cfg(test) brace tracking and call matching
run. Without the cross-line state, an unbalanced `{` inside a multi-line raw
string in a cfg(test) module would poison the brace depth, keep skip mode alive
past the module, and hide every later production call (codex r1).

To intentionally remove a blind write, convert the site then lower BASELINE to
the new count. Raising BASELINE is a deliberate, reviewable diff edit that should
carry justification — it is not the normal path.
"""

from __future__ import annotations

import re
import sys
from collections.abc import Iterator
from pathlib import Path

try:
    from rust_lex import StripState, strip_line
except ModuleNotFoundError:  # imported from a repo-root unittest
    from scripts.rust_lex import StripState, strip_line

# Monotonic ceiling: the number of production blind `save_inflight_state(`
# call sites permitted under src/services/discord. Lower this as sites convert
# to the identity-guarded variant; never raise it casually.
#
# #4259 PR-1 baseline = 29; PR-2a lowered to 26; #4596 lowered to 25;
# post-loop-finalize lowered to 21; external writers lowered to 13; R1 stream
# tick lowered to 8; R2 runtime-handoff atomic stamps lower to 3; R3 stream-loop
# terminal/cancel patches lower to 1. Remaining:
#   turn_bridge/runtime_handoff_loop.rs .. 0  (R2 field-scoped locked stamp)
#   turn_bridge/stream_tick.rs .......... 0  (R1)
#   turn_bridge/stream_loop.rs .......... 0  (R3 narrow locked patches)
#   turn_bridge/post_loop_finalize.rs ... 0
#   turn_bridge/mod.rs (hotfile, solo) .. 0  (R4)
#   external (router/session/tui) ....... 0
#
# R4 converts the final bridge-entry whole-row write to a lock-held narrow RMW,
# then removes the blind helper from production compilation entirely.
BASELINE = 0

SCAN_ROOT = Path("src") / "services" / "discord"

# `save_inflight_state` followed by `(` — a blind write. The left `\b` rejects
# longer identifiers ending in the name; `\s*` tolerates whitespace left behind
# by the stripper blanking an interleaved comment (`save_inflight_state /* x */ (`,
# a form rustfmt preserves — codex r2). Suffixed variants
# (`_if_identity_unchanged`, `_in_root`, ...) are still rejected because `_`
# is not whitespace.
CALL_RE = re.compile(r"\bsave_inflight_state\s*\(")
DEFN_RE = re.compile(r"\bfn\s+save_inflight_state\s*\(")
# Rule 14 support files count as test surfaces only when the `mod` that mounts them is cfg-gated;
# the name alone would let production code hide in a `*_test_support.rs`.
SUPPORT_SUFFIX = "_test_support.rs"
MOD_DECL_RE = re.compile(r"^\s*(?:pub(?:\([^)]*\))?\s+)?mod\s+(\w+)\s*;")
PATH_ATTR_RE = re.compile(r'#\[\s*path\s*=\s*"([^"]+)"\s*\]')
TEST_GATE_RE = re.compile(r'#\[\s*cfg\s*\((?![^\]]*\bnot\s*\()[^\]]*(?:\btest\b|"test-support")')
# `#[cfg(test)]`, `#[cfg(all(test, ...))]`, `#[cfg(any(test, ...))]`.
CFG_TEST_RE = re.compile(r"#\[\s*cfg\s*\(\s*(?:all|any)?\s*\(?\s*test\b")

# Cross-line string/comment stripper imported from scripts/rust_lex.py.
# Blanked output keeps `{` / `}` / `;` counts honest for the cfg(test)
# brace tracking below: without cross-line state, an unbalanced `{` in a
# multi-line raw string poisons the brace depth.


def discord_sources(repo_root: Path) -> Iterator[tuple[Path, str]]:
    gated: set[Path] = set()
    candidates: list[tuple[Path, str]] = []
    for decl in sorted((repo_root / "src").rglob("*.rs")):
        source = decl.read_text(encoding="utf-8")
        rel = decl.relative_to(repo_root)
        if (
            rel.is_relative_to(SCAN_ROOT)
            and "target" not in rel.parts
            and decl.name != "tests.rs"
            and not decl.name.endswith("_tests.rs")
            and "save_inflight_state" in source
        ):
            candidates.append((rel, source))

        attrs: list[str] = []
        for line in source.splitlines():
            stripped = line.strip()
            if stripped.startswith("#["):
                attrs.append(stripped)
                continue
            decl_match = MOD_DECL_RE.match(line)
            if decl_match:
                path_attr = next((m for m in map(PATH_ATTR_RE.search, attrs) if m), None)
                if path_attr:
                    target = decl.parent / path_attr.group(1)
                elif decl.name in ("mod.rs", "lib.rs", "main.rs"):
                    target = decl.parent / f"{decl_match.group(1)}.rs"
                else:
                    target = decl.with_suffix("") / f"{decl_match.group(1)}.rs"
                if target.name.endswith(SUPPORT_SUFFIX) and any(map(TEST_GATE_RE.search, attrs)):
                    gated.add(target.resolve())
            if stripped and not stripped.startswith("//"):
                attrs = []

    for rel, source in candidates:
        if rel.name.endswith(SUPPORT_SUFFIX) and (repo_root / rel).resolve() in gated:
            continue
        yield rel, source


def count_blind_saves(repo_root: Path) -> tuple[int, list[str]]:
    """Count production blind `save_inflight_state(` call sites under
    src/services/discord. Excludes test files, `#[cfg(test)]` modules/items
    (balanced-brace tracked), comments/strings (cross-line stripped), and the
    fn definition."""
    total = 0
    locations: list[str] = []
    for rel, source in discord_sources(repo_root):
        if "save_inflight_state" not in source:
            continue
        strip_state = StripState()
        brace_depth = 0
        mode = "normal"  # normal | armed (saw cfg(test) attr) | skip (in test block)
        skip_start_depth = 0
        for lineno, raw in enumerate(source.splitlines(), start=1):
            code = strip_line(raw, strip_state)
            countable = mode == "normal"

            if mode == "normal" and CFG_TEST_RE.search(code):
                mode = "armed"

            # Walk braces / statement terminators to update the test-region state
            # machine. An armed cfg(test) attribute resolves on the item that
            # follows: a `{` opens a balanced-brace skip region; a `;` at the
            # attribute's depth means a statement item (use/const/type) — disarm.
            for ch in code:
                if ch == "{":
                    if mode == "armed":
                        mode = "skip"
                        skip_start_depth = brace_depth
                    brace_depth += 1
                elif ch == "}":
                    brace_depth -= 1
                    if mode == "skip" and brace_depth <= skip_start_depth:
                        mode = "normal"
                elif ch == ";":
                    if mode == "armed":
                        mode = "normal"

            if not countable:
                continue
            if DEFN_RE.search(code):
                continue
            for _ in CALL_RE.finditer(code):
                total += 1
                locations.append(f"{rel}:{lineno}")

    return total, locations


def main() -> int:
    repo_root = Path(__file__).resolve().parent.parent
    current, locations = count_blind_saves(repo_root)

    if current > BASELINE:
        print(
            f"FAIL: {current} blind `save_inflight_state(` call sites exceed the "
            f"ratchet baseline of {BASELINE}.",
            file=sys.stderr,
        )
        print(
            "      The blind-write count may only decrease. Use a field-scoped "
            "lock-held RMW (or a `_if_absent` / `_create_new` create variant) "
            "instead of adding a blind write.",
            file=sys.stderr,
        )
        for loc in locations:
            print(f"        {loc}", file=sys.stderr)
        return 1

    if current < BASELINE:
        print(
            f"NOTE: {current} blind save sites is below the baseline of {BASELINE}. "
            f"Lower BASELINE to {current} in "
            "scripts/check_inflight_blind_save_ratchet.py to lock in the win."
        )
        return 0

    print(f"OK: {current} blind `save_inflight_state(` call sites (baseline {BASELINE}).")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
