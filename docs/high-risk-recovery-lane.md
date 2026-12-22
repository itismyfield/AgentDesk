# High-Risk Recovery Lane

고위험 회귀는 개별 함수 단위보다 상태 전이, 재시작, outbox 전달 경계, 지연된 worker 복구에서 더 자주 발생한다. 이 문서는 해당 영역을 `unit / state-transition integration / failure-recovery` 3계층으로 고정하고, 항상 실행되는 recovery lane과 남은 테스트 공백을 기록한다.

> **#3035 Phase 1 메모:** 레거시 SQLite 기반 `src/integration_tests.rs` (삭제됨) 및 `src/integration_tests/tests/high_risk_recovery.rs` (삭제됨) 하네스(legacy-sqlite-tests 게이트, 기본 빌드 미컴파일)는 제거되었다. 현재 활성 recovery lane 선택자의 단일 정본은 `scripts/ci/targeted-test-selectors.txt`의 `High-risk recovery` 절이다.

## Layer Model

| Layer | Responsibility | Primary code path | Stable command |
| --- | --- | --- | --- |
| `unit` | 파일 단위 직렬화/저장 규약, mailbox state | `src/services/discord/inflight.rs`, `src/services/turn_orchestrator.rs` | 모듈별 `cargo test --lib <module::path>` (예: `cargo test --lib services::discord::inflight::`) |
| `state-transition integration` | DB + policy engine + dispatch 상태 전이 | PostgreSQL이 필요한 lib 시험(`scripts/ci/pg_test_classifier.py`가 분류) | `just test-postgres` (lib 시험 전체를 PG 시험 서버에 대고 실행, `POSTGRES_TEST_DATABASE_URL_BASE` 필요) |
| `failure-recovery` | restart / reconcile / outbox delivery / delayed-worker recovery 경계 | [T3 이전 high risk recovery](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/high_risk_recovery.rs) | `cargo test --lib high_risk_recovery::` |

## Recovery Lane Commands

- 전체 recovery gate: `cargo test --lib high_risk_recovery::`
- 세부 영역별 CI 선택자는 중복 목록을 두지 않고 `scripts/ci/targeted-test-selectors.txt`의 `High-risk recovery` 절을 단일 정본으로 조회한다.
- 테스트는 모두 lib에 있다. `--bin agentdesk`로 돌리면 0개가 돌고 성공으로 끝나므로 쓰지 않는다. 실행 수가 0이면(`running 0 tests`) 통과가 아니라 실패로 본다.

## P0 Coverage Inventory

| TEST_PLAN bucket | Existing coverage (code-backed) | Missing / not yet explicit |
| --- | --- | --- |
| `Restart During Active Turn` | `src/services/turn_orchestrator/recovery_kickoff_tests.rs`: `empty_slot_kickoff_installs_and_releases_its_own_episode` | `restart_during_turn_saves_inflight_state`, `restart_recovery_resumes_completed_turn`, `restart_recovery_reattaches_watcher_if_tmux_alive`, `restart_generation_gating_skips_old_state`, `restart_pending_drains_all_turns_first`, `restart_report_saved_on_graceful_shutdown`, `restart_deferred_until_active_turn_completes` |
| `Inflight State Lifecycle` | `src/services/discord/inflight/host_locator.rs`: `rows_without_a_locator_keep_their_exact_bytes_for_every_runtime_kind` | `inflight_save_atomic_write`, `inflight_stale_cleanup_over_5min`, `inflight_malformed_json_graceful_skip`, `inflight_provider_mismatch_skip` |
| `Handoff State` | 없음. durable handoff 기록은 폐기됐다(#2613) | `handoff_dedup_prevents_double_execution`, `handoff_ttl_10min_auto_cleanup` |
| `Turn Lifecycle` | `src/services/turn_orchestrator.rs`: `cancel_active_turn_with_reason_writes_label_and_flips_atomically`; `src/services/turn_orchestrator/recovery_kickoff_tests.rs`: `kickoff_then_try_start_preserves_the_recovery_claim`; `src/services/discord/recovery_known_ids.rs`: `active_turn_outranks_a_stale_queue_entry_for_the_same_id` | `turn_creates_placeholder_in_discord`, `turn_edits_placeholder_with_final_response`, `turn_increments_global_active_counter`, `turn_decrements_counter_on_completion` |

## Notes

- PR은 모든 lib 시험을 nextest 한 번으로 돌리고 `High-risk recovery` context는 그 실행의 판정이다. 이 lane의 선택자는 `scripts/ci/targeted-test-selectors.txt`의 `High-risk recovery` 절에 두며, 계획된 시험과 맞지 않으면 build·evidence job이 실패한다. main은 아직 별도 `high-risk-recovery` job을 돌린다.
- inventory는 현재 "existing vs missing"을 분리해 기록한다. missing 항목은 lane 밖으로 숨기지 않고 문서에 남겨 다음 테스트 투자 우선순위를 고정한다.
