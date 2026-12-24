#!/usr/bin/env python3
"""Per-file exact-count allowlist for the completed-turn ledger writers (#5071 T1 S8).

WHAT IS PINNED. Catch-up reads the completed-turn ledger
(`src/services/discord/outbound/completed_turn_ledger.rs`) to decide which Discord
messages a finished turn already covers, so a stray writer can lose an input.
`EXPECTED_CALL_SITES` below names the ledger's write functions and fixes a
`{file: count}` map over ALL of `src/` for each. Any deviation fails: a call
added, a call deleted, a call moved to another file, or a call appearing in a
file the map does not list. Both append functions are test support and are
pinned at zero production callers.

WHAT THIS GATE DOES NOT SEE. It is a LEXICAL SCAN over stripped source text; it
does not parse Rust, does not resolve paths or types, and does not run rustc.
Concretely, and each of these was exercised by a mutation in the accompanying
test module:

  * ALIAS AND RE-EXPORT. The CALL-SITE subscan does not see
    `use ...::record_merged_alias as w;` followed by `w(..)`, nor a renamed
    `pub use`. A separate scan rejects every alias of a pinned name whose
    spelling starts with ASCII `[A-Za-z_]`. That includes a raw-identifier alias
    such as `r#w` (the lexical matcher captures its ASCII `r` prefix); an alias
    whose first character is non-ASCII remains unseen. A module alias is
    different and IS seen, because the function name survives it:
    `ledger::f(..)`, `completed_turn_ledger::f(..)` and a bare `f(..)` all match
    identically.
  * NAME-CONSTRUCTING MACROS. A macro whose body contains the literal spelling
    IS counted (the text is there, once per textual occurrence, and expansion
    count is invisible to a text scan -- a call inside a macro invoked three
    times counts 1). A macro that ASSEMBLES the name (`paste!`,
    `concat_idents!`) is NOT seen.
  * INDIRECTION THROUGH VALUES. `let f = record_merged_alias;` is not a
    CALL-SITE match (no `(` follows the name) and the later `f(..)` is not one
    either. The bare-reference scan rejects the named capture itself.
  * SPELLING COUPLING. Because the completion criterion is a literal grep, the
    whole contract is bound to the spelling. Renaming a symbol does not weaken
    the gate silently -- the count drops to 0 and it fails -- but any route that
    reaches the same code under a different spelling is outside it.
  * CFG. The lexical cfg classifier excludes `#[cfg(test)]` and cfg expressions
    that require `test` (including nested `all(test, ...)`) from production,
    while `cfg(any(test, X))` and `cfg(not(test))` remain production because
    they have a non-test configuration. `X = feature = "test-support"` counts
    as `test`: only test builds enable that feature. Other target/feature predicates are
    not compiler-evaluated, so a target-gated call counts on every target.
  * PROSE. Comments (`//`, `/* */`) and string literals (including raw strings)
    are BLANKED before matching, so the symbol written in a doc comment or a
    log message is not a call site. Stripping is the right trade here because
    the map has to hold exact per-file integers, and prose would make those
    integers arbitrary -- but it does mean a call hidden by a stripper bug is a
    silent miss, which is why the cross-line stripper is exercised directly in
    the test module.
  * SEMANTICS. It says nothing about whether a call is reachable, reached, or
    correct. That is what the Rust runtime tests are for.

WHAT IT DOES BUY. Every supported textual call site in every regular `.rs` file
under `src/`, per file, is exactly counted. The gate enumerates all regular
files first and fails closed if any non-`.rs` file is present, so an extension
cannot make a file invisible.

PRODUCTION vs TEST. Files named `tests.rs` / `*_tests.rs` and files the shared
inventory resolver classifies as test-only are skipped whole. Basenames follow
the name rule and reject production module mounts; resolver paths match the
pin in `scripts/test_only_module_skip_pin_paths.py` plus `.d/` fragments; `src/` symlinks are rejected.
The skipped census equals basename count plus resolver pin count. Symlink checks
are lexical rather than atomic against post-enumeration replacements; CI assumes
a static checkout. In remaining files, only cfg expressions proven by the lexical
boolean classifier to require `test` are stripped; `cfg(any(test, X))` is
intentionally scanned as production unless X is `feature = "test-support"`.

RESOLVER NON-GUARANTEES. The reused resolver is intentionally unchanged and
does not guarantee at least seven measured forms: `#[path]` separated from
`mod` by a comment; macro-generated `mod`; `cfg(not(test))` plus `include!`;
`cfg(any(test, feature))` plus `include!`; `cfg_attr(path=)`; raw-string
`#[path]`; or ungated `include!`. The pin guarantees set membership only: a
content change can make an already pinned file production-reachable without a
set delta.

STRUCT FIELDS. A `#[cfg(test)]` struct field ends in `,`, so a resolver that
disarms on `{` or `;` alone stays armed past the struct and hides the next
`impl` block. This one also disarms on a top-level `,`, but only until an item
keyword that introduces a braced body (`fn`/`impl`/`mod`/`trait`/`macro_rules`)
has been seen, so a comma inside a generic return type cannot disarm a real
test fn.

TO CHANGE A COUNT. Edit `EXPECTED_CALL_SITES` in the same commit as the code
move, and say in the commit message which call site moved and why. That edit is
the reviewable artefact this gate exists to force.
"""

from __future__ import annotations

import importlib.util
import re
import sys
from collections.abc import Iterable
from pathlib import Path

try:
    from rust_production import production_lines, _production_text
except ModuleNotFoundError:  # imported from a repo-root unittest
    from scripts.rust_production import production_lines, _production_text

try:
    from rust_lex import StripState, strip_line
except ModuleNotFoundError:  # imported from a repo-root unittest
    from scripts.rust_lex import StripState, strip_line

# Every production call site of every pinned symbol, keyed by symbol then by
# repo-relative path. An empty map pins the symbol at zero production callers:
# the API compiles for tests, but nothing outside tests may reach it.
EXPECTED_CALL_SITES: dict[str, dict[str, int]] = {
    "append_completed_turn": {},
    "append_completed_episode": {},
    # The claim-side merged-head alias, written before the claim reports.
    "record_merged_alias": {
        "src/services/discord/queue_io/turn_admission.rs": 1,
    },
    # Queued agy inputs the user cancelled; catch-up must not run them again.
    "settle_agy_cancellations": {
        "src/services/discord/queue_io.rs": 1,
    },
}

# Scanning `src/` from the filesystem rather than `git ls-files` is deliberate:
# an untracked new module is still a new call site. Every regular `.rs` file
# under `src/` is enumerated; a regular non-`.rs` file is rejected before any
# skip/resolver classification, so no regular source file under `src/` gets to
# be invisible. Call sites in files reached by `#[path]`/`include!` targets
# resolving outside `src/` are not seen.
SCAN_ROOT = Path("src")


def _load_skip_pin_module():
    name = "test_only_module_skip_pin"
    if name in sys.modules:
        return sys.modules[name]
    spec = importlib.util.spec_from_file_location(
        name, Path(__file__).resolve().parent / "test_only_module_skip_pin.py"
    )
    if spec is None or spec.loader is None:
        raise RuntimeError("cannot load scripts/test_only_module_skip_pin.py")
    module = importlib.util.module_from_spec(spec)
    sys.modules[name] = module
    spec.loader.exec_module(module)
    return module


_SKIP_PIN = _load_skip_pin_module()
PINNED_TEST_ONLY_MODULE_FILES = _SKIP_PIN.PINNED_TEST_ONLY_MODULE_FILES

# `\b<symbol>\s*(` -- the trailing `(` is what makes longer names with the same
# prefix (`record_merged_alias_at`) NOT match: `_` is not whitespace. `\s*`
# tolerates the blank left by a stripped inline comment.
CALL_RES = {
    symbol: re.compile(rf"\b{re.escape(symbol)}\s*\(") for symbol in EXPECTED_CALL_SITES
}
DEFN_RES = {
    symbol: re.compile(rf"\bfn\s+{re.escape(symbol)}\s*\(") for symbol in EXPECTED_CALL_SITES
}


def is_test_file(name: str) -> bool:
    return _SKIP_PIN.is_basename_test_file(name)


def _scan_inputs(
    root: Path,
    pinned_test_only_files: Iterable[str],
) -> tuple[list[Path], frozenset[Path]]:
    return _SKIP_PIN.validated_scan_files(
        root,
        SCAN_ROOT,
        is_test_file,
        pinned_paths=pinned_test_only_files,
    )


def _production_paths(
    all_files: list[Path],
    whole_file_skips: frozenset[Path],
) -> list[Path]:
    return [path for path in all_files if path not in whole_file_skips]


def _production_texts(
    all_files: list[Path],
    whole_file_skips: frozenset[Path],
) -> dict[Path, str]:
    texts: dict[Path, str] = {}
    for path in _production_paths(all_files, whole_file_skips):
        raw = path.read_text(encoding="utf-8")
        texts[path] = _production_text(path) if any(_candidate_symbols(raw)) else ""
    return texts


def _candidate_symbols(text: str) -> Iterable[str]:
    return (symbol for symbol in EXPECTED_CALL_SITES if symbol in text)


def _call_count_outside_definitions(text: str, symbol: str) -> int:
    definitions = [match.span() for match in DEFN_RES[symbol].finditer(text)]
    return sum(
        1
        for match in CALL_RES[symbol].finditer(text)
        if not any(start <= match.start() < end for start, end in definitions)
    )


def production_call_sites(
    root: Path,
    *,
    pinned_test_only_files: Iterable[str] = PINNED_TEST_ONLY_MODULE_FILES,
    _scan: tuple[list[Path], frozenset[Path]] | None = None,
    _texts: dict[Path, str] | None = None,
) -> tuple[dict[str, dict[str, int]], int, int]:
    """Return ``(counts, scanned_files, skipped_test_files)`` over ``src/``."""
    found: dict[str, dict[str, int]] = {symbol: {} for symbol in EXPECTED_CALL_SITES}
    all_files, whole_file_skips = _scan or _scan_inputs(root, pinned_test_only_files)
    paths = _production_paths(all_files, whole_file_skips)
    for path in paths:
        rel = path.relative_to(root).as_posix()
        text = _texts[path] if _texts is not None else _production_text(path)
        for symbol in _candidate_symbols(text):
            hits = _call_count_outside_definitions(text, symbol)
            if hits:
                found[symbol][rel] = hits
    return found, len(paths), len(all_files) - len(paths)


USE_ITEM_RE = re.compile(r"\b(?:pub(?:\([^)]*\))?\s+)?use\b.*?;", re.DOTALL)
CALL_TAIL_RE = re.compile(r"\s*(?:::\s*<[^>]*>)?\s*\(")
ALIAS_TAIL_RE = re.compile(r"\s+as\s+([A-Za-z_]\w*)\b")


def _bare_reference_counts_in_text(
    text: str,
    symbols: Iterable[str],
) -> tuple[dict[str, int], dict[str, int]]:
    """Return bare-reference and prohibited-alias counts for one file."""

    use_spans = [match.span() for match in USE_ITEM_RE.finditer(text)]
    bare: dict[str, int] = {}
    aliases: dict[str, int] = {}
    names = "|".join(re.escape(symbol) for symbol in symbols)
    definition_re = re.compile(rf"\bfn\s+(?P<name>{names})\s*\(")
    definition_tokens = {match.span("name") for match in definition_re.finditer(text)}
    for token in re.finditer(rf"\b(?:{names})\b", text):
        start, end = token.span()
        symbol = token.group(0)
        in_use_span = next(
            (
                (begin, finish)
                for begin, finish in use_spans
                if begin <= start < finish
            ),
            None,
        )
        if in_use_span is not None:
            alias = ALIAS_TAIL_RE.match(text[end : in_use_span[1]])
            if alias and alias.group(1) != "_":
                aliases[symbol] = aliases.get(symbol, 0) + 1
        elif (start, end) not in definition_tokens and not CALL_TAIL_RE.match(text, end):
            bare[symbol] = bare.get(symbol, 0) + 1
    return bare, aliases


def production_bare_references(
    root: Path,
    *,
    pinned_test_only_files: Iterable[str] = PINNED_TEST_ONLY_MODULE_FILES,
    _scan: tuple[list[Path], frozenset[Path]] | None = None,
    _texts: dict[Path, str] | None = None,
) -> tuple[dict[str, dict[str, int]], dict[str, dict[str, int]]]:
    """Count bare pinned references and prohibited `use` aliases by file."""

    all_files, whole_file_skips = _scan or _scan_inputs(root, pinned_test_only_files)
    bare: dict[str, dict[str, int]] = {symbol: {} for symbol in EXPECTED_CALL_SITES}
    aliases: dict[str, dict[str, int]] = {
        symbol: {} for symbol in EXPECTED_CALL_SITES
    }
    for path in _production_paths(all_files, whole_file_skips):
        text = _texts[path] if _texts is not None else _production_text(path)
        if not text:
            continue
        rel = path.relative_to(root).as_posix()
        file_bare, file_aliases = _bare_reference_counts_in_text(text, EXPECTED_CALL_SITES)
        for symbol, count in file_bare.items():
            bare[symbol][rel] = count
        for symbol, count in file_aliases.items():
            aliases[symbol][rel] = count
    return bare, aliases


LIMITS = (
    "lexical scan of stripped source, not Rust parsing; not proof of reachability; "
    "renamed calls through `use .. as x` or re-exports are not resolved, but an alias "
    "of a pinned name whose captured spelling starts with ASCII `[A-Za-z_]` is "
    "rejected, including the ASCII prefix of raw-identifier aliases, while aliases "
    "whose first character is non-ASCII remain unseen; calls through values are not "
    "resolved, but a named capture is rejected; name-constructing macros remain "
    "unseen; the cfg classifier treats cfg(test)/test-required all(...)/any(test, "
    "test-support feature) as test-only and other cfg(any(test, X))/cfg(not(test)) as "
    "production without compiler target evaluation; non-.rs regular files fail closed "
    "before classification; whole-file skips use the basename rule plus resolver pin, "
    "reject production basename module mounts and src symlinks, and check the skipped "
    "census; symlink rejection is non-atomic outside a static CI checkout; the scan "
    "root is `src/`; call sites in files reached by `#[path]`/`include!` targets "
    "resolving outside `src/` are not seen; at least seven resolver forms are not "
    "guaranteed (path/mod comment, macro mod, two cfg/include forms, cfg_attr path, raw "
    "path, ungated include); pin membership cannot detect production reachability "
    "changes inside pinned files; textual occurrences are counted once regardless of "
    "macro expansion; replacing these regexes with AST/`syn`-based Rust parsing is "
    "tracked by follow-up issue #5370"
)


def check(
    root: Path,
    *,
    pinned_test_only_files: Iterable[str] = PINNED_TEST_ONLY_MODULE_FILES,
) -> tuple[bool, str]:
    try:
        scan = _scan_inputs(root, pinned_test_only_files)
        texts = _production_texts(*scan)
        found, scanned, skipped = production_call_sites(
            root,
            pinned_test_only_files=pinned_test_only_files,
            _scan=scan,
            _texts=texts,
        )
        bare_references, use_aliases = production_bare_references(
            root,
            pinned_test_only_files=pinned_test_only_files,
            _scan=scan,
            _texts=texts,
        )
    except RuntimeError as exc:
        return False, str(exc)
    problems: list[str] = []
    for symbol, expected in EXPECTED_CALL_SITES.items():
        actual = found[symbol]
        for rel in sorted(set(expected) | set(actual)):
            want = expected.get(rel, 0)
            have = actual.get(rel, 0)
            if want == have:
                continue
            if want == 0:
                problems.append(f"{symbol}: UNLISTED call site in {rel} ({have}x)")
            elif have == 0:
                problems.append(f"{symbol}: call site GONE from {rel} (expected {want}x)")
            else:
                problems.append(f"{symbol}: {rel} has {have}x, expected {want}x")
    for word, counts in (
        ("PROHIBITED bare reference", bare_references),
        ("PROHIBITED use alias", use_aliases),
    ):
        problems.extend(
            f"{symbol}: {word} in {rel} ({count}x)"
            for symbol, files in sorted(counts.items())
            for rel, count in sorted(files.items())
        )
    total_expected = sum(sum(m.values()) for m in EXPECTED_CALL_SITES.values())
    total_actual = sum(sum(m.values()) for m in found.values())
    zero_pinned = sorted(s for s, m in EXPECTED_CALL_SITES.items() if not m)
    if problems:
        detail = "\n  ".join(problems)
        return False, (
            f"FAIL: completed-turn ledger writer call sites moved (expected {total_expected}, "
            f"found {total_actual}).\n  {detail}\n"
            "Update EXPECTED_CALL_SITES in scripts/check_durable_frontier_writer_call_sites.py "
            "in the same commit, and say in the commit message which site moved and why.\n"
            f"({LIMITS})"
        )
    return True, (
        f"OK: completed-turn ledger writer call sites: {total_actual} production sites across "
        f"{len(EXPECTED_CALL_SITES)} symbols "
        f"({len(zero_pinned)} pinned at zero: {', '.join(zero_pinned)}); "
        f"scanned {scanned} Rust files under {SCAN_ROOT.as_posix()}/, "
        f"skipped {skipped} test files; ({LIMITS})"
    )


def main() -> int:
    ok, message = check(Path(__file__).resolve().parent.parent)
    print(message, file=sys.stdout if ok else sys.stderr)
    return 0 if ok else 1


if __name__ == "__main__":
    raise SystemExit(main())
