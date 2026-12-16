#!/usr/bin/env python3
"""Ratchet guard for `#[allow(clippy::await_holding_lock)]` (#3034).

`await_holding_lock` is denied crate-wide in Cargo.toml `[lints.clippy]`, so any
NEW hold-lock-across-await site fails CI on its own. This guard covers the other
direction: the count of *existing* per-site `#[allow(clippy::await_holding_lock)]`
escape hatches may only ever go DOWN. It can never grow back, so the suppression
debt converges to zero without anyone having to remember to chase it.

To intentionally remove a suppression, delete the `#[allow]` (and fix the site),
then lower BASELINE to the new count. Raising BASELINE is a deliberate, reviewable
diff edit and should carry justification — it is not the normal path.
"""

from __future__ import annotations

import argparse
import re
import subprocess
import sys
from pathlib import Path

# Monotonic ceiling: the number of `#[allow(clippy::await_holding_lock)]`
# attributes permitted across the workspace. Lower this as sites are removed;
# never raise it casually.
#
# 34 → 36 (#3982): the two backstop regression tests
# `backstop_orphan_reclaim_downgrades_then_claims` and
# `backstop_failed_reclaim_falls_back_to_bounded_abort`
# (src/services/discord/tui_direct_pending_start/tests.rs) hold `worker_test_lock()`
# across `tokio::time::advance` awaits that drive `run_worker`. The guard
# serializes tests mutating the process-wide PRESENT index / durable-store root;
# releasing it before the awaits would let concurrent tests stomp the statics.
# Both are test-only and cannot deadlock a live task. Justified, reviewable raise.
# -2: pruning duplicate relay tests removed two test-only allow sites.
# -1 (#8709): retiring the tmux health probe removed its call-site witness test.
BASELINE = 33  # Maximum number of allowed await_holding_lock sites.

ALLOW_LITERAL = "clippy::await_holding_lock"
ALLOW_RE = re.compile(r"#\[allow\([^)]*\bclippy::await_holding_lock\b")


def _tracked_rs_files(repo_root: Path) -> list[Path]:
    """Return the repo's git-tracked `*.rs` files (as absolute paths).

    Enumerating with `git ls-files` instead of `repo_root.rglob("*.rs")` is what
    keeps the count independent of the developer's local checkout (#4376). A
    worktree-based dev environment leaves gitignored `.claude/worktrees/<id>/`
    clones — each a full `src/` copy — sitting in the repo root. A raw rglob
    walks into them and counts every suppression site once per nested worktree,
    so a developer with active worktrees is always locally red (e.g. 1027 vs
    baseline 53) while CI (a fresh, worktree-free checkout) stays green. Tracked
    files are exactly what CI sees; `target/`, `node_modules/`, and the worktree
    clones are gitignored/untracked and drop out automatically, so the old
    `"target" in rel.parts` special-case is no longer needed.
    """
    result = subprocess.run(
        ["git", "ls-files", "-z", "--", "*.rs"],
        cwd=repo_root,
        capture_output=True,
        text=True,
        check=True,
    )
    return [repo_root / rel for rel in result.stdout.split("\0") if rel]


def count_allows(repo_root: Path) -> tuple[int, list[str]]:
    """Count real `#[allow(clippy::await_holding_lock)]` attributes.

    Only git-tracked `*.rs` files are scanned (see `_tracked_rs_files`), so the
    result matches CI regardless of local worktree clones (#4376).

    Best-effort source scan: full-line comments are skipped and trailing line
    comments are stripped so prose mentioning the lint (e.g. lib.rs guidance)
    is not counted. Assumes single-line attributes, which rustfmt (enforced by
    fmt-check in CI) normalizes to. Staged `-W clippy::all` downgrades the
    configured deny; warning totals and this suppression count are separate
    gates. This scan does not count unsuppressed lock warnings.
    """
    total = 0
    locations: list[str] = []
    for path in sorted(_tracked_rs_files(repo_root)):
        rel = path.relative_to(repo_root)
        text = path.read_text(encoding="utf-8")
        if ALLOW_LITERAL not in text:
            continue
        for lineno, line in enumerate(text.splitlines(), start=1):
            if line.lstrip().startswith("//"):
                continue
            code = line.split("//", 1)[0]
            for _ in ALLOW_RE.finditer(code):
                total += 1
                locations.append(f"{rel}:{lineno}")
    return total, locations


def main(*, require_exact: bool = False) -> int:
    repo_root = Path(__file__).resolve().parent.parent
    current, locations = count_allows(repo_root)

    if current > BASELINE:
        print(
            f"FAIL: {current} `#[allow(clippy::await_holding_lock)]` sites "
            f"exceed the ratchet baseline of {BASELINE}.",
            file=sys.stderr,
        )
        print(
            "      The await_holding_lock allow count may only decrease. "
            "Remove/fix a site instead of adding one.",
            file=sys.stderr,
        )
        for loc in locations:
            print(f"        {loc}", file=sys.stderr)
        return 1

    if current < BASELINE:
        detail = (
            f"{current} allow sites is below the baseline of {BASELINE}. "
            f"Lower BASELINE to {current} in scripts/check_await_holding_lock_ratchet.py "
            "to lock in the win."
        )
        if require_exact:
            print(f"FAIL: {detail}", file=sys.stderr)
            return 1
        print(f"NOTE: {detail}")
        return 0

    print(f"OK: {current} `#[allow(clippy::await_holding_lock)]` sites (baseline {BASELINE}).")
    return 0


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--require-exact", action="store_true")
    raise SystemExit(main(require_exact=parser.parse_args().require_exact))
