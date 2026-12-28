# Test Authoring Policy

꼭 필요한 시험만 쓴다 — 6범주(① 실제 사고·이슈 RED→GREEN 회귀 ② 전달 보장 불변식(유실·중복·custody·outbox), 불변식마다 대표 1~2 ③ DB migration·스키마·데이터 삭제 경로 ④ 보안·인증 경계 ⑤ 외부 계약(HTTP API·CLI 출력·설정 파싱) ⑥ E2E·smoke). 그 밖(내부 helper 단위·문자열·포맷·값만 바꾼 반복·legacy)은 쓰지 않는다.
리뷰는 6범주 밖 새 시험을 P2로 센다.
시험이 깨지면 기대값만 바꿔 통과시키지 말고, 그 시험이 평가하려던 불변식·결함을 evidence에 TEST_INTENT 한 줄로 쓴 뒤 코드를 고치거나 단언을 결과 수준으로 고치거나 지운다.

A test inside the six categories must survive a rewrite with the same behavior;
one that would break (change detector, tautology) is not written.

## Rules

1. Assert behavior at a public boundary: function results, HTTP responses, DB
   state, outgoing Discord messages.
2. Do not assert on source text. Do not read `.rs` files (`include_str!`,
   `read_to_string`, tree walks) to pin strings, call counts, call order, `use`
   lines or log fields. Express structural rules with visibility
   (`pub(in …)`), types, or an existing CI script.
3. Do not commit test switches in production code (`*_mutant()`, env-enabled
   branches). Prove mutants inside the lane and revert before committing. When a
   test needs a situation, inject it through an argument.
4. Name tests and files after behavior (`queued_followup_survives_restart`).
   Issue and stage numbers (`_7441`, `s2a_`, `f4r2_`) belong in PRs and commits.
   Rename an existing test only while changing it for another reason.
5. Category ② covers restart, loss, duplication, exactly-once, ordering, crash
   replay and server↔lane receipts; ⑤ includes API DTOs and the Discord output
   boundary. Internal module state and format helpers are outside. When
   cleaning up kept tests, only merge them into tables.
6. Variants that differ only by channel, provider, flag or value are one
   table-driven test.
7. Category ① needs a defect that actually reproduced (RED before the fix,
   GREEN after), once, at the owning boundary. No defensive tests for states no
   caller can produce.
   Count a RED only when the test fails on its own assertion, not on a panic in
   its setup. The JUnit XML in CI's `nextest-worker-*` artifacts proves that a named test ran.
8. Do not build infrastructure for tests (lexers, censuses, probes, tests of
   tests).
9. Do not synchronize with fixed sleeps. Use `tokio::time::pause`/`advance` or
   polling with a deadline.
10. When you delete code, delete the tests that target only that code in the
    same PR, and add a reason line to
    `scripts/ci/test-removals/<slice-name>.txt`.
11. Do not add `std::env::set_var` calls, new env-var test seams, new
    process-wide `static Mutex<()>` locks or test-hook statics. Where existing
    code still reads an env var, use the shared `TestEnvVarGuard` until it takes
    the value as an argument. Tests changing only the runtime root do not take
    the shared environment lock in a process executing one exact test or
    explicitly running with `--test-threads=1`. Run library tests with nextest;
    for a single libtest process use `--test-threads=1`. Unrecognized or
    parallel libtest invocations retain the lock. Tests changing any other
    environment value, configuration or global test state must acquire the
    existing lock before setting the root (use
    `TestRuntimeRootGuard::with_env_lock` or `with_isolated_config`).
12. Added test lines do not exceed changed production lines unless the PR
    states why (a category ① defect, a replaced guard). A rule 8 exception
    needs coordinator approval.
13. Every wait in a test goes through the capped helpers in `test_support::wait`
    (`join_within`, `recv_within`, `await_within`, default cap `WAIT_CAP`; a
    longer cap is an explicit argument). The cap bounds a cooperative wait; a
    blocking `Drop`, thread-local destructor or runtime teardown past the cap
    needs its own release.
14. Extend a module's existing test module or `*_tests.rs` file with new cases.
15. Share mock and fixture structs through the module's existing test support.
16. Make a provider CLI stub answer `--version`: the binary resolver skips a candidate whose version probe fails and can fall through to the real CLI on the login-shell `PATH`.

## Scope

This is an authoring policy for humans and agents. Rule 3 is enforced on added
lines by `scripts/audit_state_lint_hardening.py` for `*_MUTANT`/`*_MUTATION` env
names and `*mutant` hook functions; a switch under another name is left to review.
Source-text guards kept on purpose are listed in
`scripts/ci/source_text_guard_allowlist.txt`, and the same script fails added test
lines that read Rust source outside a listed guard. The lexer in
`src/test_support.rs` is a rule 8 exception that stays only for those guards.
Existing process-global environment dependencies (raw counts in `src/`: about
350 lines containing `set_var(` and 980 containing `shared_test_env_lock()`) are
cleaned up in #7819.
Existing tests are cleaned up in the #7344 slices; do not bulk-rewrite them outside
that work.
