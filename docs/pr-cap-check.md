# Production PR size check

<!-- doc-path-refs: removed scripts/lib_test_inventory_manifest.txt scripts/pg_test_lane_manifest.txt -->

Run `bash scripts/pr_cap_check.sh [commit-ish]` in the repository being measured.
The target defaults to committed `HEAD`; an absolute helper path still measures
its caller's worktree. Uncommitted files never count. The local helper fetches
fresh `origin/main`, pins commits and measures from their merge-base. Fetch,
ambiguous/non-commit ref, merge-base and producer errors fail closed.

## Measurement and CI

The only size limit is **net +5000 code lines, no file cap**.
The check reports the production file count but never uses it to reject a PR.
A change of 40 production files and net +100 lines passes, as does net +5000;
net +5001 fails.
Code deletions offset code additions. Blank/comment-only lines, matching tests,
fixtures, generated paths and documentation do not count. Rust inline
`#[cfg(test)] mod name { ... }` blocks are excluded using rustfmt indentation;
a test-module declaration without an inline body does not hide following code.

`scripts/pr_cap_prod.py` uses the same net limit as the campaign skill.
Its `EXCLUDE` tuple skips: `tests/*`, `*/tests/*`, `*/fixtures/*`,
`*/testdata/*`, `*.snap`, `docs/*`, `*.md`,
`scripts/lib_test_inventory_manifest.txt`, `scripts/pg_test_lane_manifest.txt`,
`scripts/sql_execution_surface_inventory.json`, and `*/generated/*`.
`RUST_TEST_PATH` also skips `.rs` files under `test/`, `tests/`, `benches/` or `examples/`,
`.rs` files whose stem is `test` or `tests`, files named `*_test.rs`, `*_tests.rs` or `tests_*.rs`,
and paths where `test_support` is a whole name part, as in `db/pg_test_support.rs`.
Outside those paths, `test_*.py` files must define tests to qualify for exclusion.
Only eligible data matching a valid `scripts/cap_generated_data.tsv` row
gets the additional generated-data exemption.

The required Script checks runner invokes the cap unconditionally after its
protected aggregate. `PR_CAP_CI=1` reads the actual head and declared base SHA
from `GITHUB_EVENT_PATH`; the synthetic merge SHA is not the measurement head.
Stacked PRs therefore count the child delta, not their parent's changes. Both
commits must already exist in the checkout (`fetch-depth: 0`); CI does not
fetch unrelated `origin/main`. Local mode still requires the fresh fetch.

`CAP: PASS` means the measured net increase is at most 5000 code lines.
A measured violation prints `CAP: FAIL` and exits nonzero unless explicitly
advisory or exempt. Binary
entries fail instead of inventing line counts, including binaries on otherwise
excluded paths. Measurement errors cannot be converted to exemptions or warnings.

## Exception and kill-switch

A PR body may contain one nonblank, column-zero line:

```text
PR-CAP-EXEMPT: concrete reason this change cannot be split safely
```

CRLF and CR line endings are normalized. Fenced code, HTML comments and
quoted lines do not grant exemptions. Separate an exemption after a quotation
with a blank line so it is not a lazy quote continuation. Multiple reason lines
fail only when a measured violation is present. An empty reason grants nothing. This annotation
permits only a measured cap violation, and prints `CAP: EXEMPT`; it is not a
clean PASS. Reviewers must assess the reason and scope. Advisory, disabled and
exempt results emit a GitHub warning and step summary.

After editing the body or changing the base branch, push a new commit or
close/reopen the PR to obtain a fresh event and measurement. Re-running an old
run reuses its original payload. The current workflow does not run on `edited`.

Repository variable `PR_CAP_MODE` selects `enforce` (default), `report-only`
(measure and report violations without blocking), or `off` (explicit DISABLED,
no measurement). Unknown modes fail. The same environment variable works
locally. This is the operational kill-switch, not an alternate hidden threshold.

The rollout sample measured the latest 40 merged PRs by `mergedAt` (2026-10-06,
#6657 through #6613), using each landed merge's first parent: old gross
20-files/+800 failed 26/40 (65%); production 30-files/net+800 failed 0/40.
The production failure rate is below the 15% report-only trigger, so enforcement
was enabled immediately at +800. This sample is not a future warning baseline.

## Verification and producer limits

```bash
python3 -m unittest scripts.test_pr_cap_check tests.test_pr_cap_ci_wiring
```

The fixtures run real local bare remotes, including clean exact boundaries,
planted violations, exclusions, net deletions, error handling and actual PR
head/stacked-base selection. The suite pins the SHA256 of the repository producer.

The producer uses line-oriented Git numstat and `--no-renames`: a rename
can count both old and new production paths. Git-quoted paths, including non-ASCII and
tab/newline filenames, are not reliably counted. Lockfiles still consume the
budget.
Rust comment/test classification is lexical, not a Rust parser.
The repository producer uses `git cat-file --batch` and is not a byte-for-byte
copy of the skill. Policy changes need parity evidence and review.
The historical operator patch in `docs/operator-patches/5758-pr-cap-helper.patch`
is not the current production-cap policy.
