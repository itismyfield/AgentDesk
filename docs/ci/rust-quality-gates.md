# Rust Quality Gates

Issue #2954 introduces a Rust-native single entrypoint without pretending the
repository is already clippy-clean.

## Entrypoints

- `just check`: local aggregate for `just fmt-check`, staged clippy,
  `cargo check --workspace --all-features --all-targets` and `just test`.
- `just test`: the CI nextest run, `cargo nextest run --lib --profile ci`, over every
  lib test; the PostgreSQL ones need a dedicated test server.
- `just test-non-pg`: without PostgreSQL, the lib tests the source PG classifier leaves
  out through the native CI path, then every non-lib test and the `ClaudeBinary`
  compile-fail doctests.
- `just test-postgres`: every lib test against an explicit
  `POSTGRES_TEST_DATABASE_URL_BASE` server.
- `just lint-strict`: target end state, `cargo clippy --workspace --all-targets
  --features adk-base/test-support -- -D warnings`. Required CI uses the staged
  command.

Run `./scripts/ci-script-checks.sh --gate` on a committed head with
`TEST_LANE_BASELINE_REF=<base>`, `GFP_EVENT_NAME=pull_request`,
`SCRIPT_CHECK_CHANGES_RESULT=success` and `SCRIPT_CHECK_CHANGED_FILES` set to a
JSON array of changed paths. It runs the CI shards in parallel on isolated
worktrees of the same merge, selects checks by input and ends with `GATE_OK`
or `FAILED_CHECKS:` and the failed titles. Register checks once with `run_check`
in `scripts/ci/checks.d/`. Do not maintain a separate gate checklist. Record
only checks measured above 15 minutes on the gate host in `GATE_EXCLUSIONS`
in `scripts/ci/script_check_inputs.py`, with the measured duration.

## Current Staging

The root `Cargo.toml` defines eleven denies in `[workspace.lints.clippy]`.
The `correctness` group and the individual lints `dbg_macro`, `todo`,
`unimplemented`, `await_holding_lock`, `drop_non_drop`,
`mistyped_literal_suffixes`, `large_enum_variant`, `result_large_err`,
`too_many_arguments` and `type_complexity` apply to each package that opts in.
Every workspace package, including `agentdesk`, opts in with
`workspace = true` in its `[lints]` table. New packages need the same declaration.
The authoritative staged command is
`cargo clippy --workspace --all-targets --features adk-base/test-support -- -W clippy::all`.
The trailing group level lowers the Cargo levels of group-member denies;
the four structural complexity lints remain warnings.

Effective denies for lib/bin under the staged command: `dbg_macro`, `todo`,
`unimplemented`, `await_holding_lock`, `drop_non_drop`, `mistyped_literal_suffixes`
and the `correctness` group.

The first three are outside `clippy::all`. Each package's library and binary
crate roots use `#![deny(clippy::<lint>)]` for the other four entries to keep
them denied under this command. The attributes cover those targets and their
unit tests. Separate integration-test crates get their lint levels from Cargo
and the command line. Workspace library and binary roots leave
`absurd_extreme_comparisons`, `let_underscore_future`, `overly_complex_bool_expr`
and `suspicious_open_options` unsuppressed. An individual exception takes
precedence at the function or statement that declares it and must include a reason.

Main and PR lint run this same invocation once, adding only Cargo's JSON output
format. `check_clippy_warning_count.py` counts compiler warning diagnostics
(including Rust warnings), requires successful `build-finished`, and records
SHA, runner, actual rustc/Clippy versions, host, source and the protected argv.
Compilation still fails the step through pipefail. Invalid observations fail
the gate, never producing a valid zero. Main uploads the observation. The count
is compiler-emitted diagnostics, not source occurrences or a deduplicated
cross-target debt estimate.

The same observation also feeds a separate `--diff-base` guard: a Clippy
warning fails if its primary location touches a new or edited production Rust
line in the checked-out candidate. Unchanged lines, pure renames, and verified
test-only scopes do not count. The total still counts all compiler warnings.
PR lint uses the exact PR base SHA; main lint uses the first parent. The report
records the diff verdict and count separately from the total-warning gate. A
remote gate capturing the same JSON stream can pass its exact merged base to
the same command without another compilation.

The warning-total gate uses `scripts/clippy_warning_baseline.json`: **290**
diagnostics, measured locally on WSL at
`6330b17f93a7852c42580e65df8f0c90752a1765` after reducing the previous 342-warning
ceiling. The observation records its local WSL source, commit SHA and diagnostics
digest. It used Rust 1.94.1 on x86_64 Linux and enabled all workspace features.
The staged command now selects the same feature set explicitly. Main and PR CI
measure again in that Linux environment and reject warning growth or
invalid/mismatched observations. PR CI observes the merge ref with main, so the
combined change needs a fresh observation when it lands. The existing required
`Lint` mirror owns PR enforcement; no required context is added.

Lower the baseline with a valid observation when warning debt decreases.
Admission compares the committed PR base (main uses its first parent) and
rejects baseline increases. The checker accepts the explicit feature selection
rollout when `command_rollout_from` matches the base command and the other
environment fields match. Further environment changes require a separately
reviewed rollout. Existing suppression-occurrence
ratchets remain separate from warning totals. B3 (`lint-strict` required CI) remains
deferred until warning debt is zero under the authoritative environment.

The dead-code suppression ratchet freezes the observed per-file counts in
`src/**/*.rs`, including tests: 389 suppression bodies across 179 files.
It catches `allow`/`expect`, conditional attributes and broader `unused`/
`warnings` groups using the existing Rust lexical scanner. New paths and
per-file increases fail. Inner attributes have a separately measured 34-body
baseline, so replacing an outer suppression with an inner one cannot broaden
its scope under an unchanged total. Decreases require lowering the matching
allocation; admission rejects baseline increases against the committed base.
This is not permission to add more suppression or proof that dead code was
removed. Relocations to a new path require a separately reviewed admission
change that removes the old allocation; the default gate rejects new allocations.
No automatic baseline
rewrite is exposed. The baseline is suppression debt, not B2 warning debt.

`unwrap`, `expect`, and `panic` lint gates are intentionally deferred. The
current tree has many uses in tests, fixtures, and some existing runtime paths,
so enabling those lints in stage 1 would mix a broad policy decision with the
single-entrypoint work. A follow-up should decide whether the policy is
production-only, test-aware, or repo-wide before adding hard gates.

## Non-Postgres Test Scope

`just test-non-pg` runs the classifier's non-PG lib tests locally using the same
helper as nightly Windows. During a fresh sweep, `rust_build` archives the
lib tests and plans every listed test. Main and PRs targeting main or from
`land/` use one 12-worker wave. Other PRs can start with a scope wave.
Nightly uses six workers. See [verified sweep reuse](main-sweep-reuse.md)
for when CI Main and CI PR can use an earlier result. Each worker has its own PostgreSQL service. `test_evidence` audits
that every planned test ran. Main also compares the compiled inventory with
source and relay authority requirements in `test_evidence`. The
`scripts/check-ci-runner-hardening.sh` checks each workflow's job layout. PR and
Main plan `all-once`, and Nightly plans `policy`.
See [known-flaky-retry.md](known-flaky-retry.md).
After every successful PR build, `base_compare` checks the uploaded Linux test inventory against source and relay floors.
It compares with the base only for test runs. Workers do not wait for these checks; `CI required` does.

The `lint` job runs fmt, clippy, and the policy JS tests. CI Main and CI PR
run `--bins --test '*'` and the `ClaudeBinary` compile-fail doctests in
`test_non_lib`. Nightly Windows uses `scripts/ci/nextest-native.sh` to
compare, plan, preflight, record and audit the non-PG lib tests selected by
`scripts/ci/pg_test_classifier.py` on one worker. Both the macOS and Windows
jobs run the non-lib targets with `cargo test` and the non-Postgres skips.
Nightly macOS lib tests are paused due to hosted-runner memory pressure (#6082).

The macOS-only `herdr_loaded_image_macos_` tests currently run outside CI.
`scripts/ci/herdr_loaded_image_macos_ids.txt` lists them and a static test pins it
to the macOS source inventory. A local Mac run checks that exactly those ran:
`python3 scripts/run_test_lane.py --lane macos-loaded-image --expected-ids scripts/ci/herdr_loaded_image_macos_ids.txt -- env -u AGENTDESK_ROOT_DIR cargo test -p adk-runtime --lib herdr_loaded_image_macos_ -- --test-threads=1`.

A broader sweep was attempted with:

`cargo test --workspace --all-features --all-targets -- --skip _pg --skip pg_ --skip postgres --test-threads=1`

That sweep is not CI-safe yet: it fails existing legacy/full integration,
route, config, dispatch, and engine tests that require additional environment
or database setup beyond the current fast lane. Stage 1 therefore documents the
known gap instead of silently pretending the broad sweep passes.

Follow-up split: separate deterministic unit tests from environment-dependent
integration tests, add explicit setup/feature boundaries for each group, then
replace the staged subset with a broader non-PG command in `just check`.

## Windows CI Scope

The Windows PR lane intentionally remains inline cargo commands for stage 1
instead of calling `just check`. The root `justfile` uses bash-oriented recipe
semantics, while that lane is meant to provide cross-OS compile and targeted
test signal. It also stays default-feature-only with `cargo check --workspace
--all-targets`: the retired SQLite-only feature is no longer declared in
`Cargo.toml`, and Windows remains a default-feature compile/test signal. The
Ubuntu lint jobs (PR `Lint runner`, main `Main lint`) are the authoritative format, clippy, and
full workspace gates until remaining Unix-only tmux tests are made portable or
cfg-guarded.
`ci-nightly.yml` has the same Windows boundary today: its Windows lane runs
default-feature lib tests through nextest and the other targets with `cargo test`.
`ci-windows-cache-warm.yml` `windows_cache_warm` builds the same Windows compile
when a `main` push changes `Cargo.lock`, `Cargo.toml`, `rust-toolchain.toml` or
the cargo config, and once a day inside the 7-day cache eviction window
(`cargo check --workspace --all-targets` and `cargo test --lib --no-run`, no
tests run). It saves the registry and sccache entries the PR Windows jobs
restore. A day without a warm only slows those jobs; it never decides them. It
is advisory (`continue-on-error`) and not a required context;
`scripts/check-ci-runner-hardening.sh` keeps its env, setup steps and
rust-cache inputs equal to the PR Windows jobs so both hash to the same keys,
and rejects a second warm job in `ci-main.yml`.

### Shared Windows GNU compile check

PR and main Script checks run the Windows GNU workspace compile from the
existing Cargo shard. The merged-candidate `--gate` runner and crate-split
equivalence check use the same `scripts/ci/windows_cross_check.py` entry point.
It owns the GNU target and runs `cargo check --workspace --all-targets` for it.
Checking only libraries and integration tests would omit other Windows targets.

Linux GitHub Actions runners install the Rust target if missing. GitHub-hosted runners
also install MinGW-w64, libclang and NASM. Self-hosted runners need these native tools preinstalled. With
MinGW-w64, libclang and NASM installed on a non-CI host, use the repository toolchain:

```bash
rustup target add "$(python3 scripts/ci/windows_cross_check.py --print-target)"
python3 scripts/ci/windows_cross_check.py
```

The script discovers the MinGW headers from the GCC installation and respects
a supplied target-specific `BINDGEN_EXTRA_CLANG_ARGS` override. A missing
toolchain or a compiler failure fails the check. This covers `cfg(windows)` and
`not(unix)` compilation, not native MSVC execution. The existing native Windows
CI and exact-target checks remain separate.

## Strict Clippy Debt

`cargo clippy --workspace --all-targets --features adk-base/test-support -- -D warnings`
currently fails with existing warnings, mostly in tests and relay/Discord code:

- unused imports/variables/assignments in doctor, dispatch outbox, onboarding,
  pipeline, route tests, and server tests
- `clippy::inconsistent_digit_grouping` in Discord/tmux test channel IDs
- `clippy::empty_line_after_outer_attr` in kanban transition tests
- `unexpected_cfgs` for `feature = "pg_integration"` not declared in
  `Cargo.toml`
- `clippy::io_other_error`, `clippy::collapsible_match`,
  `clippy::unnecessary_get_then_check`, `clippy::needless_update`,
  `clippy::useless_concat`, `clippy::redundant_closure_call`,
  `clippy::write_literal`, and `clippy::useless_vec`
- dead test helper code such as `GeminiPathOverride`

Follow-up split: first remove pure mechanical warnings in tests, then decide
whether `pg_integration` should become a real feature or a checked cfg, then
promote `just lint-strict` into `just check`.
