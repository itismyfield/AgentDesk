#!/usr/bin/env python3
"""Every acquisition of a process-global `Mutex<()>` must recover the poison (#5185).

WHY THIS IS A SCRIPT AND NOT A COMMENT
--------------------------------------
The rule it enforces was written down in `src/config.rs` first, and the same
sweep that produced the rule then measured what a documentation-only rule is
worth. One real failure (`voice_pcm_harness_unattended_e2e`) reported itself as
eleven, because every later acquirer of `config::shared_test_env_lock()` spelled
its acquisition `.lock().unwrap()` and died on the `PoisonError` the first panic
left behind. That was repaired site by site. A later sweep then turned one real
failure (`session_resume::tests::resume_production_path_clears_stale_binding_and_rebinds_runtime`)
into 68 -- 67 of 73 panics were `PoisonError` -- because the repair had been
applied to *that one mutex* while `tui_prompt_dedupe::TEST_LOCK`, a different
process-global `Mutex<()>` serialising 66 tests, still propagated.

So the class recurred once after being fixed, and recurred again after being
documented. `grep` over the tree found no script, lint, or test asserting it.
This repository has a name for a gate that exists only as prose: #5003.

THE RULE
--------
For every process-global `std::sync::Mutex<()>` in `src/` -- a `static`, or a
function returning `&'static Mutex<()>` -- every `.lock()` on it must recover a
poisoned guard instead of propagating the error. `.unwrap()`, `.expect(..)` and
`?` propagate; `unwrap_or_else(|poison| poison.into_inner())` and an explicit
`Err(poisoned) => poisoned.into_inner()` match recover. A direct
`if let Ok(..) = LOCK.lock()` or `while let Ok(..) = LOCK.lock()` discards the
poison and is rejected too.

WHY IT STOPS AT `Mutex<()>`
---------------------------
The unit payload is what makes blanket recovery unconditionally safe: there is
no data invariant a panicking holder could have torn, so the poison flag carries
no information a waiter must respect. A `Mutex<HashMap<..>>` is different and is
deliberately out of scope -- recovering one of those is a decision about the
guarded value, not about lock hygiene. `tokio::sync::Mutex` is out of scope too:
it cannot be poisoned at all.

WHAT THIS DOES NOT CLOSE
------------------------
It is a text scan, not a borrow-checked analysis of receiver types.

* It flags the four spellings that were actually measured turning one failure
  into a cascade -- `.unwrap()`, `.expect(..)`, `?`, and an `unwrap_or_else`
  whose closure never calls `into_inner`. It does NOT demand that every other
  shape recover. An earlier revision did, and every one of its 32 findings was
  a false positive: a `match` that recovers in a different syntax, a forwarding
  shim (`turn_orchestrator::SharedEnvLock::lock`) that hands the `LockResult`
  to a caller which recovers, and `unwrap_or_else(PoisonError::into_inner)`
  written as a path rather than a closure. A gate that cries wolf 32 times is
  a gate that gets deleted, so this one asserts less and means it.
* A direct `if let Ok(..) = NAME.lock()` or `while let Ok(..) = NAME.lock()`
  is classified from the lock result's consumer and rejected. The classifier
  tokenizes only the surrounding identifiers and delimiters; it is deliberately
  not a regular expression for Rust grammar. Once the mutex is poisoned the
  `Ok` arm never matches again, so the critical section is silently SKIPPED
  and mutual exclusion is lost for every later acquirer -- with no panic, no
  `PoisonError` in the transcript, and nothing for a cascade to point at.
  Parenthesized or block-wrapped lock expressions, `let ... else`, let-chains
  such as `if cond && let Ok(..) = NAME.lock()`, and other consumer forms are
  not inferred by this narrow check. A `match NAME.lock() { Ok(..) => ..,
  Err(..) => .. }` that discards the error is likewise outside the contract.
* An acquisition that DISCARDS poison through `.lock().ok()` (or a longer
  `.ok()` chain) remains unflagged. That is a known hole, not a claim that the
  shape is safe; the fixture tests pin this non-guarantee so a future change in
  the scanner cannot silently widen the contract.
* A `.lock()` reached through an alias (`let m = &SOME_LOCK; m.lock()`) or
  through a helper that takes `&'static Mutex<()>` as a parameter is not
  attributed to the static, so it is neither checked nor reported. The
  inventory below names what IS attributed, and it is printed on every run so
  the covered set is reviewable rather than assumed.
* Conversely, a same-named local binding shadowing an inventory name would be
  checked as if it were the static. That direction is fail-closed: it can only
  demand recovery somewhere it was not required, never permit propagation.
* Declaring a new process-global `Mutex<()>` inside a macro body, or behind a
  type alias, hides it from the inventory.
"""

from __future__ import annotations

import argparse
import re
import sys
from collections.abc import Collection
from dataclasses import dataclass
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[1]

# `static NAME: [LazyLock<|OnceLock<]Mutex<()>` in any std spelling. The type
# body is matched loosely up to the `Mutex<()>` so `std::sync::`, `sync::`, and
# a bare `Mutex` all land, while `Mutex<HashMap<..>>` cannot: `<()>` is exact.
STATIC_UNIT_MUTEX = re.compile(
    r"\bstatic\s+(?P<name>[A-Z_][A-Z0-9_]*)\s*:\s*"
    r"(?P<type>[^=;]*?\bMutex\s*<\s*\(\s*\)\s*>[^=;]*?)\s*=",
    re.DOTALL,
)

# `fn name(..) -> &'static ..Mutex<()>`: the accessor shape `shared_test_env_lock`
# uses, which hides its `static` inside the function body.
ACCESSOR_UNIT_MUTEX = re.compile(
    r"\bfn\s+(?P<name>[a-z_][a-z0-9_]*)\s*\([^)]*\)\s*->\s*"
    r"&\s*'static\s+(?P<type>[A-Za-z0-9_:]*)\bMutex\s*<\s*\(\s*\)\s*>",
)

# `tokio::sync::Mutex<()>` cannot be poisoned at all, so it is not in scope --
# and its `.lock().await` sites would otherwise be flagged wholesale.
TOKIO_MUTEX = re.compile(r"\btokio\s*::\s*sync\s*::")

# A `DashMap<K, Arc<Mutex<()>>>` of per-key mutexes contains the same characters
# as a process-global one and is NOT the same thing: those guards are scoped to
# a session or a channel, not to the process, so poison cannot cascade across
# unrelated tests. Only the singleton wrappers are in scope.
NOT_A_SINGLETON = re.compile(r"\b(?:Arc|Box|DashMap|HashMap|BTreeMap|Vec|RwLock)\b|,")

@dataclass(frozen=True)
class RustToken:
    text: str
    start: int
    end: int


def _is_identifier(text: str) -> bool:
    return bool(text) and (text[0].isalpha() or text[0] == "_") and all(
        char.isalnum() or char == "_" for char in text[1:]
    )


def _skip_quoted(text: str, start: int, quote: str) -> int:
    """Return the first position after a quoted Rust string/character."""
    index = start + 1
    while index < len(text):
        if text[index] == "\\":
            index += 2
        elif text[index] == quote:
            return index + 1
        else:
            index += 1
    return len(text)


def _char_literal_end(text: str, start: int) -> int | None:
    index = start + 1
    if index >= len(text):
        return None
    if text[index] != "\\":
        if text[index] in {"'", "\\", "\n", "\r"}:
            return None
        index += 1
    elif index + 1 >= len(text):
        return None
    elif text[index + 1] in "nrt\\0'\"":
        index += 2
    elif text[index + 1] == "x":
        digits = text[index + 2 : index + 4]
        if len(digits) != 2 or any(
            char not in "0123456789abcdefABCDEF" for char in digits
        ):
            return None
        index += 4
    elif text.startswith("\\u{", index):
        index += 3
        hex_digits = 0
        while index < len(text) and text[index] != "}":
            if text[index] in "0123456789abcdefABCDEF":
                hex_digits += 1
                if hex_digits > 6:
                    return None
            elif text[index] != "_":
                return None
            index += 1
        if not 1 <= hex_digits <= 6 or index >= len(text):
            return None
        index += 1
    else:
        return None
    return index + 1 if index < len(text) and text[index] == "'" else None


def _raw_string_end(text: str, start: int) -> int | None:
    """Return the end of a Rust raw string beginning at *start*, if any."""
    if text.startswith(("br", "rb"), start):
        prefix_end = start + 2
    elif text.startswith("r", start):
        prefix_end = start + 1
    else:
        return None
    hash_end = prefix_end
    while hash_end < len(text) and text[hash_end] == "#":
        hash_end += 1
    if hash_end >= len(text) or text[hash_end] != '"':
        return None
    hashes = text[prefix_end:hash_end]
    terminator = '"' + hashes
    body_start = hash_end + 1
    close = text.find(terminator, body_start)
    return len(text) if close < 0 else close + len(terminator)


def _skip_block_comment(text: str, start: int) -> int:
    """Skip a possibly nested Rust block comment."""
    depth = 1
    index = start + 2
    while index < len(text) and depth:
        if text.startswith("/*", index):
            depth += 1
            index += 2
        elif text.startswith("*/", index):
            depth -= 1
            index += 2
        else:
            index += 1
    return index


def _lex_rust_tokens(text: str) -> list[RustToken]:
    """Tokenize enough Rust to classify a direct lock-result consumer.

    This is intentionally a lexer, not a grammar regex. It preserves token
    offsets for the existing lock-site matcher and leaves full Rust parsing to
    rustc; the consumer check only needs identifiers, delimiters, and `=`.
    """
    tokens: list[RustToken] = []
    index = 0
    multi_char = (
        "::",
        "=>",
        "==",
        "!=",
        "<=",
        ">=",
        "&&",
        "||",
        "->",
        "+=",
        "-=",
        "*=",
        "/=",
        "%=",
        "&=",
        "|=",
        "^=",
        "<<",
        ">>",
    )
    while index < len(text):
        char = text[index]
        if char.isspace():
            index += 1
            continue
        raw_end = _raw_string_end(text, index)
        if raw_end is not None:
            index = raw_end
            continue
        if text.startswith("//", index):
            newline = text.find("\n", index + 2)
            index = len(text) if newline < 0 else newline
            continue
        if text.startswith("/*", index):
            index = _skip_block_comment(text, index)
            continue
        if char == '"':
            index = _skip_quoted(text, index, '"')
            continue
        # A lifetime (`'static`) is tokenized, while a structurally valid
        # character literal is skipped so its payload cannot resemble code.
        if char == "'":
            char_end = _char_literal_end(text, index)
            if char_end is not None:
                index = char_end
                continue
            tokens.append(RustToken(char, index, index + 1))
            index += 1
            continue
        if char.isalpha() or char == "_":
            end = index + 1
            while end < len(text) and (text[end].isalnum() or text[end] == "_"):
                end += 1
            tokens.append(RustToken(text[index:end], index, end))
            index = end
            continue
        match = next((operator for operator in multi_char if text.startswith(operator, index)), None)
        if match is not None:
            tokens.append(RustToken(match, index, index + len(match)))
            index += len(match)
            continue
        tokens.append(RustToken(char, index, index + 1))
        index += 1
    return tokens


def _mask_non_code(text: str, tokens: list[RustToken]) -> str:
    """Blank comments and literals while preserving source offsets and lines."""
    masked = [
        "\n" if char == "\n" else "\r" if char == "\r" else " "
        for char in text
    ]
    for token in tokens:
        masked[token.start : token.end] = text[token.start : token.end]
    return "".join(masked)


class LexerMismatch(RuntimeError):
    """Raised when a code-site match has no corresponding lexer token."""


def _delimiter_pairs(tokens: list[RustToken]) -> dict[int, int]:
    """Map matching `()`, `[]`, and `{}` token indexes in valid-ish Rust."""
    opening = {"(": ")", "[": "]", "{": "}"}
    closing = {value: key for key, value in opening.items()}
    stack: list[tuple[str, int]] = []
    pairs: dict[int, int] = {}
    for index, token in enumerate(tokens):
        if token.text in opening:
            stack.append((token.text, index))
        elif token.text in closing:
            expected = closing[token.text]
            for stack_index in range(len(stack) - 1, -1, -1):
                if stack[stack_index][0] == expected:
                    _, opening_index = stack[stack_index]
                    del stack[stack_index:]
                    pairs[index] = opening_index
                    pairs[opening_index] = index
                    break
    return pairs


def _discarding_consumer(
    tokens: list[RustToken],
    pairs: dict[int, int],
    token_by_start: dict[int, int],
    lock_match: re.Match[str],
) -> str | None:
    """Classify a direct `if|while let Ok(..) = <lock>` consumer.

    The receiver may have Rust path qualifiers (`crate::module::LOCK`), but
    wrappers and aliases are deliberately outside this bounded contract.
    """
    receiver = token_by_start.get(lock_match.start())
    if receiver is None:
        raise LexerMismatch(
            f"no token at lock receiver offset {lock_match.start()}"
        )
    if tokens[receiver].text != lock_match.group("name"):
        raise LexerMismatch(
            f"token at lock receiver offset {lock_match.start()} is "
            f"{tokens[receiver].text!r}, not {lock_match.group('name')!r}"
        )
    while (
        receiver >= 2
        and tokens[receiver - 1].text == "::"
        and _is_identifier(tokens[receiver - 2].text)
    ):
        receiver -= 2
    if receiver == 0 or tokens[receiver - 1].text != "=":
        return None
    close = receiver - 2
    if close < 0 or tokens[close].text != ")":
        return None
    opening = pairs.get(close)
    if opening is None or opening < 3:
        return None
    ok = opening - 1
    let = ok - 1
    kind = let - 1
    if (
        tokens[ok].text != "Ok"
        or tokens[let].text != "let"
        or tokens[kind].text not in {"if", "while"}
    ):
        return None
    return f"{tokens[kind].text} let Ok(..)"


def _forward_consumer(
    tokens: list[RustToken], pairs: dict[int, int], lock_end: int
) -> str | None:
    consumer = lock_end + 1
    if consumer >= len(tokens):
        return None
    prefix = tuple(token.text for token in tokens[consumer : consumer + 4])
    if prefix[:1] == ("?",):
        return "?"
    if prefix[:3] == (".", "expect", "("):
        return "expect(..)"
    if prefix[:4] == (".", "unwrap", "(", ")"):
        return "unwrap()"
    if prefix[:3] != (".", "unwrap_or_else", "("):
        return None
    opening = consumer + 2
    end = pairs.get(opening)
    if end is None:
        raise LexerMismatch(
            f"unmatched unwrap_or_else opening delimiter at source offset "
            f"{tokens[opening].start}"
        )
    if any(token.text == "into_inner" for token in tokens[opening + 1 : end]):
        return None
    return "unwrap_or_else(..) without into_inner"

@dataclass(frozen=True)
class Violation:
    path: str
    line: int
    lock: str
    form: str

    def render(self) -> str:
        if self.form in {"if let Ok(..)", "while let Ok(..)"}:
            return (
                f"{self.path}:{self.line}: {self.lock}.lock().{self.form} "
                "discards PoisonError and silently skips the critical section"
            )
        return f"{self.path}:{self.line}: {self.lock}.lock().{self.form} propagates PoisonError"


class UntrustedScan(RuntimeError):
    """Raised when a file cannot be classified reliably."""


def discover_inventory(
    repo_root: Path, files: list[Path], *, lock_files: list[Path] | None = None
) -> dict[str, list[str]]:
    """Map each process-global `Mutex<()>` name to the files declaring it."""
    inventory: dict[str, list[str]] = {}
    for path in files:
        raw = path.read_text("utf-8", errors="replace")
        if lock_files is not None and "lock" in raw:
            lock_files.append(path)
        if "Mutex" not in raw or "static" not in raw or "<" not in raw:
            continue
        text = _mask_non_code(raw, _lex_rust_tokens(raw))
        rel = str(path.relative_to(repo_root))
        for match in STATIC_UNIT_MUTEX.finditer(text):
            declared = match.group("type")
            if TOKIO_MUTEX.search(declared) or NOT_A_SINGLETON.search(declared):
                continue
            inventory.setdefault(match.group("name"), []).append(rel)
        for match in ACCESSOR_UNIT_MUTEX.finditer(text):
            if TOKIO_MUTEX.search(match.group("type")):
                continue
            inventory.setdefault(match.group("name"), []).append(rel)
    return {name: sorted(set(paths)) for name, paths in inventory.items()}


def scan_file(repo_root: Path, path: Path, names: Collection[str]) -> list[Violation]:
    raw = path.read_text("utf-8", errors="replace")
    if "lock" not in raw or not any(name in raw for name in names):
        return []
    tokens = _lex_rust_tokens(raw)
    text = _mask_non_code(raw, tokens)
    rel = str(path.relative_to(repo_root))
    violations: list[Violation] = []
    pattern = re.compile(
        r"\b(?P<name>" + "|".join(map(re.escape, names)) + r")\b"
        r"\s*(?:\(\s*\))?\s*\.\s*lock\s*\(\s*\)"
    )
    matches = list(pattern.finditer(text))
    if not matches:
        return violations
    pairs = _delimiter_pairs(tokens)
    token_by_start = {token.start: index for index, token in enumerate(tokens)}
    for match in matches:
        try:
            receiver = token_by_start.get(match.start())
            if receiver is None:
                raise LexerMismatch(
                    f"no token at lock receiver offset {match.start()}"
                )
            if tokens[receiver].text != match.group("name"):
                raise LexerMismatch(
                    f"token at lock receiver offset {match.start()} is "
                    f"{tokens[receiver].text!r}, not {match.group('name')!r}"
                )
            lock_end = token_by_start.get(match.end() - 1)
            if lock_end is None or tokens[lock_end].text != ")":
                raise LexerMismatch(f"no lock-close token at offset {match.end()}")
            label = _forward_consumer(tokens, pairs, lock_end)
            if label is None:
                label = _discarding_consumer(tokens, pairs, token_by_start, match)
        except LexerMismatch as error:
            line = raw.count("\n", 0, match.start()) + 1
            raise UntrustedScan(
                f"{rel}:{line}: {error}; file scan is untrusted"
            ) from error
        if label is not None:
            violations.append(
                Violation(
                    rel,
                    raw.count("\n", 0, match.start()) + 1,
                    match.group("name"),
                    label,
                )
            )
    return violations


def check(repo_root: Path, source_root: Path) -> int:
    files = sorted(source_root.rglob("*.rs"))
    if not files:
        print(f"FAIL: no Rust sources under {source_root}", file=sys.stderr)
        return 2
    lock_files: list[Path] = []
    inventory = discover_inventory(repo_root, files, lock_files=lock_files)
    if not inventory:
        print(
            f"FAIL: no process-global Mutex<()> found under {source_root}; the "
            "detector matched nothing, which is a broken scan rather than a "
            "clean tree",
            file=sys.stderr,
        )
        return 2
    names = sorted(inventory, key=len)
    violations: list[Violation] = []
    untrusted: list[str] = []
    for path in lock_files:
        try:
            violations.extend(scan_file(repo_root, path, names))
        except UntrustedScan as error:
            untrusted.append(str(error))
    statics = sum(len(paths) for paths in inventory.values())
    print(
        f"process-global Mutex<()> inventory: {len(inventory)} distinct name(s), "
        f"{statics} declaration site(s)"
    )
    for name in sorted(inventory):
        print(f"  {name}: {', '.join(inventory[name])}")
    if untrusted:
        print(
            f"FAIL: {len(untrusted)} file scan(s) are untrusted because the lexer "
            "did not align with a lock-site match:",
            file=sys.stderr,
        )
        for error in untrusted:
            print(f"  {error}", file=sys.stderr)
        return 2
    if violations:
        print(
            f"FAIL: {len(violations)} acquisition(s) propagate or discard PoisonError "
            "instead of recovering it:",
            file=sys.stderr,
        )
        for violation in sorted(violations, key=lambda v: (v.path, v.line)):
            print(f"  {violation.render()}", file=sys.stderr)
        print(
            "Spell the acquisition `.lock().unwrap_or_else(|poison| poison.into_inner())`. "
            "Do not consume its result with `if let Ok(..)` or `while let Ok(..)`: "
            "a process-global Mutex<()> guards mutual exclusion, not data, so a "
            "panicking holder leaves nothing torn -- propagating or silently "
            "skipping turns one real failure into a cascade (measured: 1 -> 11, "
            "then 1 -> 68).",
            file=sys.stderr,
        )
        return 1
    print(
        f"test mutex poison recovery: {len(files)} file(s) scanned, "
        "0 propagating or discarding acquisitions"
    )
    return 0


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--repo-root", type=Path, default=REPO_ROOT)
    parser.add_argument("--source-root", type=Path, default=None)
    args = parser.parse_args(argv)
    repo_root = args.repo_root.resolve()
    source_root = (args.source_root or repo_root / "src").resolve()
    return check(repo_root, source_root)


if __name__ == "__main__":
    raise SystemExit(main())
