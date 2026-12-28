# High-Risk Recovery Lane

이 문서는 재시작과 복구, outbox 전달, 지연된 worker 처리의 시험 범위와 공백을 기록한다. PR과 main에서 복구 시험은 [릴리스 게이트](ci/release-gates.md)의 공통 `rust_tests` 실행에 포함된다.

## Layer Model

| Layer | Responsibility | Primary code path | Stable command |
| --- | --- | --- | --- |
| `unit` | 파일 단위 직렬화/저장 규약, mailbox state | `src/services/turn_orchestrator.rs`, `src/services/tui_o/store/` | 모듈별 `cargo nextest run --lib <module::path>` (예: `cargo nextest run -p adk-engine --lib services::turn_orchestrator::`) |
| `state-transition integration` | DB + policy engine + dispatch 상태 전이 | PostgreSQL이 필요한 lib 시험(`scripts/ci/pg_test_classifier.py`가 분류) | `just test-postgres` (lib 시험 전체를 PG 시험 서버에 대고 실행, `POSTGRES_TEST_DATABASE_URL_BASE` 필요) |
| `failure-recovery` | restart / reconcile / outbox delivery / delayed-worker recovery 경계 | `scripts/ci/targeted-test-selectors.txt`의 `High-risk recovery` 절 | `cargo nextest run --lib <선택자>` |

선택자로 실행할 때는 `--lib`를 쓴다. `--bin agentdesk`로 실행해 시험 수가 0이면 통과로 보지 않는다.

## P0 Coverage Inventory

| TEST_PLAN bucket | Existing coverage (code-backed) | Missing / not yet explicit |
| --- | --- | --- |
| `Restart During Active Turn` | `src/services/turn_orchestrator/recovery_kickoff_tests.rs`: `kickoff_then_try_start_preserves_the_recovery_claim` | `restart_generation_gating_skips_old_state`, `restart_pending_drains_all_turns_first`, `restart_report_saved_on_graceful_shutdown`, `restart_deferred_until_active_turn_completes` |
| `Handoff State` | 없음. durable handoff 기록은 폐기됐다(#2613) | `handoff_dedup_prevents_double_execution`, `handoff_ttl_10min_auto_cleanup` |
| `Turn Lifecycle` | `src/services/turn_orchestrator.rs`: `cancel_active_turn_with_reason_writes_label_and_flips_atomically`; `src/services/turn_orchestrator/recovery_kickoff_tests.rs`: `kickoff_then_try_start_preserves_the_recovery_claim`; `src/services/discord/recovery_known_ids.rs`: `active_turn_outranks_a_stale_queue_entry_for_the_same_id` | `turn_creates_placeholder_in_discord`, `turn_edits_placeholder_with_final_response`, `turn_increments_global_active_counter`, `turn_decrements_counter_on_completion` |
