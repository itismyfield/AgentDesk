# AgentDesk `src/services/discord/router/` 시험 전수 분류 보고서 (#8463 / #8588)

- **분석 기준 커밋**: `origin/main` = `80fd088005` (읽기 전용 미러 `/Volumes/External/adk-lanes/burn-read`에서 `git ls-tree`/`git cat-file`로 직접 판독; 참고로 해당 미러의 작업 트리 HEAD는 구 커밋 `003050e5d4`였으므로 반드시 `80fd088005` 트리 정본 기준)
- **분류 기준**: 12-02 6범주(유지) vs 범주 밖(삭제 가능)
- **검산 검증**: 시험 수 `140(유지) + 175(삭제 가능) = 315` (100% 일치) / 줄 수 보수치 `34,398(유지) + 9,466(삭제 가능) = 43,864` · 적극치 `31,520(유지) + 12,344(삭제 가능) = 43,864` (100% 일치)

## 0. `i8463-root-router` (`0aa47d9d0c`)가 351줄밖에 못 줄인 이유 한 줄 진단

> **한 줄 진단**: `0aa47d9d0c`(`80fd088005..0aa47d9d0c`, 32개 파일 `+1,399 / -1,750 = -351줄`)은 **범주 밖 시험을 0개도 지우지 않고** 제거 표시한 11개 시험을 전부 3개 통합 테이블 시험(`retained in ...`)으로 합치면서 268줄짜리 공용 헬퍼(`producer_error_test_support.rs`)까지 새로 추가해, **보일러플레이트 리팩터링만 수행했기 때문**이다.

## 1. 전체 집계 표 (`origin/main` `80fd088005`, `src/services/discord/router/`)

전체 `router/` 하위 `.rs` 파일은 **205개(71,286줄)**이며, 이 중 시험 대상 범위는 **전용 시험·지원 파일 103개 + 프로덕션 인라인 `#[cfg(test)]` 모듈 25개 파일**, 총 **43,864줄 · 315개 시험**이다.

| 구분 | 파일 수 | 총 줄 수 | `#[test]`/`#[tokio::test]` 수 | 비고 |
|---|---:|---:|---:|---|
| 전용 시험 파일 (`>=1` 시험 보유) | 90 | 38,947 | 255 | `*_tests.rs`, `tests.rs`, `tests/*.rs`, `*_tests/*.rs` |
| 전용 지원·래퍼 파일 (`0` 시험) | 13 | 736 | 0 | `*_test_support.rs`, test probe/seam 및 `mod` 래퍼 |
| 프로덕션 파일 인라인 `#[cfg(...test...)] mod` | 25 | 4,181 | 60 | `#[cfg(test)]` 및 `#[cfg(all(test, unix))]` 인라인 모듈 |
| **합계 (router 시험 전체)** | **103 전용 + 25 인라인** | **43,864** | **315** | 전체 `router/` 71,286줄의 **61.5%** |

> **참고 (분모 외 프로덕션 내 테스트 심)**: 시험 함수가 0개인 프로덕션 파일 5곳에 인라인 `#[cfg(test)]` probe/seam 모듈 207줄이 별도 존재한다(`enqueue_loss.rs` 48L, `replay_admission.rs` 23L, `stale_turn.rs` 11L, `owned_busy.rs` 103L, `held_effects.rs` 22L). 프로덕션 계측 훅이므로 위 43,864줄 시험 분모에는 넣지 않았다.

## 2. 12-02 6범주 vs 범주 밖 요약 표

- **보수치**: 0-유지 완전 삭제 가능 파일 21개(전부 삭제, 3,080줄) + 혼합 파일 내 범주 밖 시험 함수 본문만 삭제(공유 fixture는 유지). → **175개 시험(55.6%) · 9,466줄(21.6%) 삭제 가능**.
- **적극치**: 보수치 + 혼합 파일 내부에서 유지 시험 및 유지 자식 모듈 어디에서도 호출되지 않는 **AST 도달성 기준 dead private helper 2,878줄**까지 정리. → **175개 시험(55.6%) · 12,344줄(28.1%) 순감 가능** (추가로 `owner_input_tests.rs` `early_hourglass` 블록·단일 시험 거대 하네스 통합 시 ~14,500–16,000줄까지 확장 가능).

| 분류 | 시험 수 | 비중(시험) | 함수 본문 줄 | 공유 fixture·지원 줄 | 보수치 소계 줄 | 비중(줄) |
|---|---:|---:|---:|---:|---:|---:|
| ① 사고·이슈 RED→GREEN 회귀 | 44 | 14.0% | 3,037 | 5,877 | 8,914 | 20.3% |
| ② 전달 보장 불변식 (대표 1~2개) | 59 | 18.7% | 4,556 | 10,031 | 14,587 | 33.3% |
| ③ DB migration·스키마·데이터 삭제 경로 | 4 | 1.3% | 365 | 95 | 460 | 1.0% |
| ④ 보안·인증 경계 | 11 | 3.5% | 812 | 2,356 | 3,168 | 7.2% |
| ⑤ 외부 계약 (HTTP API·CLI·설정 파싱) | 16 | 5.1% | 1,195 | 2,443 | 3,638 | 8.3% |
| ⑥ 상태 차트(TLC)·E2E·smoke | 6 | 1.9% | 433 | 2,462 | 2,895 | 6.6% |
| 유지 지원·래퍼 파일 (13개, 0시험) | 0 | 0.0% | 0 | 736 | 736 | 1.7% |
| **유지 소계 (범주 ①~⑥ + 지원 13파일)** | **140** | **44.4%** | **10,398** | **24,000** | **34,398** | **78.4%** |
| 범주 밖 — 중복 불변식 초과분 | 124 | 39.4% | 5,783 | 0 | 5,783 | 13.2% |
| 범주 밖 — 내부 구현 세목·UI/리액션·헬퍼 단위 | 50 | 15.9% | 2,256 | 0 | 2,256 | 5.1% |
| 범주 밖 — 소스 텍스트·심볼 존재 검사 | 1 | 0.3% | 23 | 0 | 23 | 0.1% |
| 범주 밖 O4 — 완전 삭제 21개 파일의 fixture·helper | 0 | 0.0% | 0 | 1,404 | 1,404 | 3.2% |
| **범주 밖 삭제 가능 소계 (보수치)** | **175** | **55.6%** | **8,062** | **1,404** | **9,466** | **21.6%** |
| **총계 검산 (유지 + 삭제 가능)** | **315** | **100.0%** | **18,460** | **25,404** | **43,864** | **100.0%** |

- **적극치 재집계 (혼합 파일 AST dead private helper 2,878줄 회수 포함)**: 유지 **31,520줄 (71.9%)** + 삭제 가능 **12,344줄 (28.1%)** = **43,864줄**.
- **왜 시험은 55.6%(175개) 지울 수 있는데 보수치 줄 감축은 21.6%(9,466줄)에 그치는가?** `owner_input_idle_tests.rs`(2,362줄 중 2,049줄이 fixture, 시험 함수는 4~7줄 래퍼), `owner_input_native_read_tests.rs`(996줄 중 905줄 fixture), `owner_input_codex_native_tests.rs`(943줄 중 750줄 fixture), `activation_e2e_tests.rs`(982줄 중 966줄 fixture)처럼 **4~10줄짜리 얇은 `#[test]` 래퍼 아래 수백~2천 줄짜리 거대 하네스가 매달린 구조**이기 때문이다. 따라서 실제 순감을 뽑으려면 범주 밖 시험 제거와 동시에 그 시험만 부르던 파일 내 dead helper 정리(`+2,878줄`) 및 거대 하네스 다이어트가 필수다.

## 3. 전용 지원·래퍼 파일 13개 (736줄) 참조 판정

13개 지원 파일 전부를 저장소 전체(`src/`, `tests/`) 대상으로 교차 참조 검사한 결과, **고아 파일(0참조)은 0개**이며 모두 유지 시험 또는 `router/` 외부 테스트 모듈에서 참조한다. 따라서 13개 736줄 전부를 **유지/축소 가능**으로 분류한다.

| 지원 파일 | 줄 수 | 판정 | 주요 참조처 |
|---|---:|---|---|
| `intake_dispatch/boot_probe.rs` | 177 | 유지 (외부 8파일+유지 #021 참조) | runtime_bootstrap/o_writer_host/tests/* (7), tmux_watcher/* (1), admission_policy_reentry_tests.rs |
| `intake_dispatch/initial_fresh_tests.rs` | 24 | 유지 (외부 1파일 참조) | runtime_bootstrap/o_writer_host/fence_tests/b1b_fresh_launch_tests.rs |
| `intake_dispatch/upload_take.rs` | 59 | 유지 (유지 시험 다수 참조) | transition_busy_tests.rs(#014), adk_thread.rs(#088), herdr_* 유지 시험 다수 |
| `intake_gate/busy_inject_test_support.rs` | 69 | 유지 (유지 시험 다수 참조) | mailbox_reaction_tests.rs(#093), herdr_* 유지 시험 다수 |
| `message_handler/input_payload/tests.rs` | 4 | 유지 (유지 모듈 래퍼) | input_payload/tests/pg_tests.rs(#084) |
| `message_handler/provider_dispatch/input_result.rs` | 41 | 유지 (외부 3+파일 참조) | queue_io/input_owner/*, receipt_settle_tests.rs, replay_start.rs |
| `message_handler/provider_dispatch/owner_input/root_recovery_probe.rs` | 187 | 유지·축소 가능 (외부 2파일+유지 시험) | herdr_terminate/* (2), owner_input_idle_tests.rs(#151/#153/#156/#157) |
| `message_handler/provider_dispatch/producer_error_test_support.rs` | 11 | 유지 (외부 2파일 참조) | tmux_restart_handoff_mailbox_tests/*, tmux_watcher/codex_replacement_tests.rs |
| `message_handler/provider_dispatch/start_failure_state_tests.rs` | 5 | 유지 (유지 모듈 래퍼; 인라인화 가능) | handoff_retry_tests.rs(#109) |
| `message_handler/provider_dispatch_codex_herdr_activation_tests.rs` | 45 | 유지 (유지 시험 #210 참조) | provider_dispatch_codex_herdr_http_cancel_tests.rs(#210) |
| `message_handler/provider_dispatch_codex_t14_composed_tests.rs` | 15 | 유지 (유지 시험 #215 참조) | provider_dispatch_codex_t14_actual_tests.rs(#215) |
| `message_handler/provider_dispatch_herdr_tmux_launch_tests.rs` | 33 | 유지 (유지 시험 참조) | provider_dispatch_herdr_clear_fence_tests.rs(#230/#233) |
| `message_handler/provider_dispatch_submission_tests.rs` | 66 | 유지 (유지 시험 다수 참조) | handoff_retry(#109), owner_input_codex_native(#124/#126/#127), owner_input_native_read(#164/#166/#167), owner_input_rollback(#174/#175) |
| **합계** | **736** | **전원 유지/축소 가능** | 외부 모듈 참조 파일 6개 포함 |

## 4. 상위 삭제 후보 파일 Top 20 (적극치 순감 기준)

| 순위 | 파일 (`src/services/discord/router/` 상대경로) | 전체 줄 | 삭제/전체 시험 | 보수치 삭제 줄 | +Dead Helper(AST) | 적극치 삭제 줄 | 조치 유형 |
|---:|---|---:|---:|---:|---:|---:|---|
| 1 | `message_handler/provider_dispatch/owner_input_idle_tests.rs` | 2,362 | 9/13 | 136 | +1,578 | **1,714** | 범주 밖 시험+dead helper 제거 |
| 2 | `message_handler/provider_dispatch_herdr_http_start_tests.rs` | 1,510 | 9/11 | 599 | +279 | **878** | 범주 밖 시험+dead helper 제거 |
| 3 | `message_handler/provider_dispatch/owner_input_tests.rs` | 1,818 | 14/18 | 596 | +136 | **732** | 범주 밖 시험+dead helper 제거 |
| 4 | `message_handler/provider_dispatch_herdr_busy_late_tests.rs` | 907 | 5/7 | 315 | +253 | **568** | 범주 밖 시험+dead helper 제거 |
| 5 | `message_handler/provider_dispatch/owner_input_start_wait_tests.rs` | 489 | 2/2 | 489 | +0 | **489** | 파일/인라인 전면 삭제 |
| 6 | `message_handler/provider_dispatch/handoff_retry_tests.rs` | 776 | 5/6 | 454 | +0 | **454** | 범주 밖 시험+dead helper 제거 |
| 7 | `message_handler/provider_dispatch_idle_stash_tests.rs` | 333 | 1/1 | 333 | +0 | **333** | 파일/인라인 전면 삭제 |
| 8 | `message_handler/provider_dispatch/owner_input_codex_tests.rs` | 686 | 6/8 | 293 | +31 | **324** | 범주 밖 시험+dead helper 제거 |
| 9 | `message_handler/root_replaced_recovery_tests/preclaim_tests.rs` | 791 | 2/3 | 307 | +0 | **307** | 범주 밖 시험+dead helper 제거 |
| 10 | `message_handler/provider_dispatch/owner_input_codex_native_tests.rs` | 943 | 11/14 | 174 | +130 | **304** | 범주 밖 시험+dead helper 제거 |
| 11 | `message_handler/s1_entry_tests.rs` | 779 | 1/2 | 247 | +39 | **286** | 범주 밖 시험+dead helper 제거 |
| 12 | `message_handler/provider_dispatch_herdr_internal_start_tests.rs` | 249 | 2/2 | 249 | +0 | **249** | 파일/인라인 전면 삭제 |
| 13 | `intake_dispatch/queued/transition_busy_tests.rs` | 688 | 3/5 | 247 | +0 | **247** | 범주 밖 시험+dead helper 제거 |
| 14 | `message_handler/provider_dispatch_herdr_missing_input_tests.rs` | 536 | 3/4 | 239 | +0 | **239** | 범주 밖 시험+dead helper 제거 |
| 15 | `message_handler/provider_dispatch/owner_input_owned_stop_tests.rs` | 485 | 1/2 | 12 | +226 | **238** | 범주 밖 시험+dead helper 제거 |
| 16 | `message_handler/headless_turn/isolated_context_thread_tests.rs` | 976 | 7/9 | 233 | +0 | **233** | 범주 밖 시험+dead helper 제거 |
| 17 | `message_handler/provider_dispatch_herdr_missing_race_tests.rs` | 231 | 3/3 | 231 | +0 | **231** | 파일/인라인 전면 삭제 |
| 18 | `message_handler/provider_dispatch_restart_unrestorable_tests.rs` | 466 | 7/9 | 151 | +61 | **212** | 범주 밖 시험+dead helper 제거 |
| 19 | `message_handler/provider_dispatch_herdr_http_start_tests/thread_ingress_tests.rs` | 621 | 3/4 | 199 | +0 | **199** | 범주 밖 시험+dead helper 제거 |
| 20 | `message_handler/intake_turn/worker_entry/preserve_cancel_tests.rs` | 195 | 1/1 | 195 | +0 | **195** | 파일/인라인 전면 삭제 |
| — | **Top 20 소계** | **15,841** | **95/124** | **5,699** | **+2,733** | **8,432** | 전체 적극치 순감의 **68.3%** |

## 5. 전체 115개 시험 보유 파일 분류 표 (전용 90 + 인라인 25)

| 파일 | 유형 | 전체 줄 | 유지/삭제 시험 | 보수치 삭제 | 적극치 삭제 | 포함 범주 | 조치 |
|---|---|---:|---:|---:|---:|---|---|
| `message_handler/provider_dispatch/owner_input_idle_tests.rs` | 전용 | 2,362 | 4/9 | 136 | 1,714 | ①회귀, ②불변식, ④보안, O1(중복초과) | 범주 밖 시험+dead helper 제거 |
| `message_handler/provider_dispatch_herdr_http_start_tests.rs` | 전용 | 1,510 | 2/9 | 599 | 878 | ⑤외부계약, O1(중복초과) | 범주 밖 시험+dead helper 제거 |
| `message_handler/provider_dispatch/owner_input_tests.rs` | 전용 | 1,818 | 4/14 | 596 | 732 | ②불변식, O1(중복초과), O2(내부세목) | 범주 밖 시험+dead helper 제거 |
| `message_handler/provider_dispatch_herdr_busy_late_tests.rs` | 전용 | 907 | 2/5 | 315 | 568 | ②불변식, O1(중복초과) | 범주 밖 시험+dead helper 제거 |
| `message_handler/provider_dispatch/owner_input_start_wait_tests.rs` | 전용 | 489 | 0/2 | 489 | 489 | O1(중복초과), O2(내부세목) | 파일/인라인 전면 삭제 |
| `message_handler/provider_dispatch/handoff_retry_tests.rs` | 전용 | 776 | 1/5 | 454 | 454 | ②불변식, O1(중복초과) | 범주 밖 시험+dead helper 제거 |
| `message_handler/provider_dispatch_idle_stash_tests.rs` | 전용 | 333 | 0/1 | 333 | 333 | O1(중복초과) | 파일/인라인 전면 삭제 |
| `message_handler/provider_dispatch/owner_input_codex_tests.rs` | 전용 | 686 | 2/6 | 293 | 324 | ②불변식, O1(중복초과), O2(내부세목) | 범주 밖 시험+dead helper 제거 |
| `message_handler/root_replaced_recovery_tests/preclaim_tests.rs` | 전용 | 791 | 1/2 | 307 | 307 | ①회귀, O1(중복초과) | 범주 밖 시험+dead helper 제거 |
| `message_handler/provider_dispatch/owner_input_codex_native_tests.rs` | 전용 | 943 | 3/11 | 174 | 304 | ①회귀, ②불변식, O1(중복초과) | 범주 밖 시험+dead helper 제거 |
| `message_handler/s1_entry_tests.rs` | 전용 | 779 | 1/1 | 247 | 286 | ⑥상태차트/E2E, O1(중복초과) | 범주 밖 시험+dead helper 제거 |
| `message_handler/provider_dispatch_herdr_internal_start_tests.rs` | 전용 | 249 | 0/2 | 249 | 249 | O1(중복초과), O2(내부세목) | 파일/인라인 전면 삭제 |
| `intake_dispatch/queued/transition_busy_tests.rs` | 전용 | 688 | 2/3 | 247 | 247 | ②불변식, O1(중복초과), O2(내부세목) | 범주 밖 시험+dead helper 제거 |
| `message_handler/provider_dispatch_herdr_missing_input_tests.rs` | 전용 | 536 | 1/3 | 239 | 239 | ②불변식, O1(중복초과) | 범주 밖 시험+dead helper 제거 |
| `message_handler/provider_dispatch/owner_input_owned_stop_tests.rs` | 전용 | 485 | 1/1 | 12 | 238 | ②불변식, O1(중복초과) | 범주 밖 시험+dead helper 제거 |
| `message_handler/headless_turn/isolated_context_thread_tests.rs` | 전용 | 976 | 2/7 | 233 | 233 | ②불변식, O1(중복초과), O2(내부세목) | 범주 밖 시험+dead helper 제거 |
| `message_handler/provider_dispatch_herdr_missing_race_tests.rs` | 전용 | 231 | 0/3 | 231 | 231 | O1(중복초과) | 파일/인라인 전면 삭제 |
| `message_handler/provider_dispatch_restart_unrestorable_tests.rs` | 전용 | 466 | 2/7 | 151 | 212 | ②불변식, O1(중복초과) | 범주 밖 시험+dead helper 제거 |
| `message_handler/provider_dispatch_herdr_http_start_tests/thread_ingress_tests.rs` | 전용 | 621 | 1/3 | 199 | 199 | ⑤외부계약, O1(중복초과) | 범주 밖 시험+dead helper 제거 |
| `message_handler/intake_turn/worker_entry/preserve_cancel_tests.rs` | 전용 | 195 | 0/1 | 195 | 195 | O1(중복초과) | 파일/인라인 전면 삭제 |
| `message_handler/provider_dispatch.rs` | 인라인 | 195 | 0/2 | 195 | 195 | O2(내부세목) | 파일/인라인 전면 삭제 |
| `message_handler/provider_dispatch/owner_input_idle_tests/metadata_hold/review_tests.rs` | 전용 | 195 | 0/2 | 195 | 195 | O1(중복초과) | 파일/인라인 전면 삭제 |
| `message_handler/provider_dispatch_herdr_busy_running_tests.rs` | 전용 | 440 | 1/3 | 95 | 188 | ①회귀, O1(중복초과), O2(내부세목) | 범주 밖 시험+dead helper 제거 |
| `message_handler/intake_turn/runtime_transition.rs` | 인라인 | 181 | 0/2 | 181 | 181 | O1(중복초과) | 파일/인라인 전면 삭제 |
| `intake_gate/queue_effects.rs` | 인라인 | 406 | 1/6 | 176 | 176 | ②불변식, O1(중복초과), O2(내부세목) | 범주 밖 시험+dead helper 제거 |
| `message_handler/intake_turn/owned_busy_missing_tests.rs` | 전용 | 161 | 0/1 | 161 | 161 | O1(중복초과) | 파일/인라인 전면 삭제 |
| `message_handler/headless_turn/replay_start_origin_tests.rs` | 전용 | 233 | 1/2 | 142 | 153 | ⑤외부계약, O1(중복초과) | 범주 밖 시험+dead helper 제거 |
| `message_handler/provider_dispatch_codex_herdr_tests/restart_resume_tests.rs` | 전용 | 140 | 0/1 | 140 | 140 | O1(중복초과) | 파일/인라인 전면 삭제 |
| `message_handler/root_replaced_recovery_tests/handoff_launch_tests.rs` | 전용 | 139 | 0/2 | 139 | 139 | O1(중복초과) | 파일/인라인 전면 삭제 |
| `message_handler/provider_isolation.rs` | 인라인 | 264 | 2/3 | 137 | 137 | ①회귀, ⑤외부계약, O2(내부세목) | 범주 밖 시험+dead helper 제거 |
| `message_handler/session_strategy_lifecycle_tests.rs` | 전용 | 179 | 1/2 | 137 | 137 | ①회귀, O1(중복초과), O2(내부세목) | 범주 밖 시험+dead helper 제거 |
| `message_handler/provider_dispatch/owner_input_single_marker_tests.rs` | 전용 | 125 | 0/1 | 125 | 125 | O1(중복초과) | 파일/인라인 전면 삭제 |
| `message_handler/headless_turn/process_mailbox/tests.rs` | 전용 | 272 | 1/2 | 109 | 109 | ①회귀, O1(중복초과) | 범주 밖 시험+dead helper 제거 |
| `message_handler/intake_turn/placeholder_handoff.rs` | 인라인 | 209 | 1/1 | 108 | 108 | ①회귀, O2(내부세목) | 범주 밖 시험+dead helper 제거 |
| `message_handler/provider_dispatch_herdr_busy_entry_tests.rs` | 전용 | 1,489 | 2/1 | 99 | 99 | ②불변식, O1(중복초과) | 범주 밖 시험+dead helper 제거 |
| `message_handler/provider_dispatch/start_failure_missing_tests.rs` | 전용 | 285 | 1/1 | 97 | 97 | ②불변식, O1(중복초과) | 범주 밖 시험+dead helper 제거 |
| `message_handler/intake_turn.rs` | 인라인 | 94 | 0/3 | 94 | 94 | O2(내부세목) | 파일/인라인 전면 삭제 |
| `message_handler/provider_dispatch_herdr_reconnect_tests.rs` | 전용 | 349 | 2/1 | 88 | 88 | ②불변식, O2(내부세목) | 범주 밖 시험+dead helper 제거 |
| `message_handler/root_replaced_recovery_tests/preclaim_retry_wait_tests.rs` | 전용 | 88 | 0/1 | 88 | 88 | O1(중복초과) | 파일/인라인 전면 삭제 |
| `message_handler/headless_turn/replay_start_tests.rs` | 전용 | 513 | 1/1 | 84 | 84 | ①회귀, O1(중복초과) | 범주 밖 시험+dead helper 제거 |
| `message_handler/headless_turn/replay_start_tests/routine_provider_model_tests.rs` | 전용 | 318 | 3/1 | 84 | 84 | ①회귀, ⑤외부계약, O2(내부세목) | 범주 밖 시험+dead helper 제거 |
| `message_handler/watchdog.rs` | 인라인 | 303 | 2/2 | 83 | 83 | ①회귀, O1(중복초과), O3(심볼검사) | 범주 밖 시험+dead helper 제거 |
| `message_handler/watchdog_host_tests.rs` | 전용 | 310 | 1/1 | 79 | 79 | ②불변식, O1(중복초과) | 범주 밖 시험+dead helper 제거 |
| `message_handler/provider_dispatch_herdr_clear_fence_tests.rs` | 전용 | 281 | 2/2 | 77 | 77 | ②불변식, ⑤외부계약, O1(중복초과) | 범주 밖 시험+dead helper 제거 |
| `intake_dispatch/queued.rs` | 인라인 | 176 | 1/1 | 76 | 76 | ①회귀, O2(내부세목) | 범주 밖 시험+dead helper 제거 |
| `message_handler/root_replaced_recovery_tests/policy_tests.rs` | 전용 | 336 | 0/3 | 25 | 66 | O1(중복초과) | 시험 전면 삭제(자식 공유 struct 유지) |
| `message_handler/provider_dispatch/owner_input_native_read_tests.rs` | 전용 | 996 | 3/7 | 64 | 64 | ①회귀, ②불변식, O1(중복초과), O2(내부세목) | 범주 밖 시험+dead helper 제거 |
| `message_handler/intake_turn/session_preparation/restore_tests.rs` | 전용 | 62 | 0/1 | 62 | 62 | O1(중복초과) | 파일/인라인 전면 삭제 |
| `message_handler/provider_dispatch_codex_herdr_retired_tests.rs` | 전용 | 61 | 0/1 | 61 | 61 | O1(중복초과) | 파일/인라인 전면 삭제 |
| `intake_gate/gate.rs` | 인라인 | 152 | 1/2 | 56 | 56 | ④보안, O2(내부세목) | 범주 밖 시험+dead helper 제거 |
| `herdr_consent/service_tests.rs` | 전용 | 397 | 2/1 | 53 | 53 | ④보안, O2(내부세목) | 범주 밖 시험+dead helper 제거 |
| `message_handler/foreign_row.rs` | 인라인 | 288 | 2/1 | 50 | 50 | ②불변식, O1(중복초과) | 범주 밖 시험+dead helper 제거 |
| `intake_gate/busy_inject.rs` | 인라인 | 77 | 1/1 | 48 | 48 | ⑤외부계약, O1(중복초과) | 범주 밖 시험+dead helper 제거 |
| `intake_dispatch/tests/final_guards.rs` | 전용 | 46 | 0/1 | 46 | 46 | O1(중복초과) | 파일/인라인 전면 삭제 |
| `intake_queue_transaction.rs` | 인라인 | 263 | 2/1 | 44 | 44 | ②불변식, O1(중복초과) | 범주 밖 시험+dead helper 제거 |
| `message_handler/headless_turn.rs` | 인라인 | 64 | 1/2 | 37 | 37 | ①회귀, O1(중복초과), O2(내부세목) | 범주 밖 시험+dead helper 제거 |
| `herdr_consent/return_input_tests.rs` | 전용 | 480 | 2/1 | 29 | 29 | ②불변식, O2(내부세목) | 범주 밖 시험+dead helper 제거 |
| `message_handler/provider_dispatch/owner_start_failure_tests.rs` | 전용 | 682 | 2/2 | 29 | 29 | ⑥상태차트/E2E, O1(중복초과) | 범주 밖 시험+dead helper 제거 |
| `message_handler/provider_isolation/feature_settings.rs` | 인라인 | 28 | 0/1 | 28 | 28 | O2(내부세목) | 파일/인라인 전면 삭제 |
| `response_format/retry_prompt_context/tests.rs` | 전용 | 28 | 0/1 | 28 | 28 | O1(중복초과) | 파일/인라인 전면 삭제 |
| `message_handler/headless_turn/routine_metadata.rs` | 인라인 | 164 | 1/1 | 27 | 27 | ⑤외부계약, O2(내부세목) | 범주 밖 시험+dead helper 제거 |
| `intake_gate/reply_context.rs` | 인라인 | 23 | 0/1 | 23 | 23 | O2(내부세목) | 파일/인라인 전면 삭제 |
| `message_handler/provider_dispatch/owner_input/native_input/tests.rs` | 전용 | 967 | 4/2 | 23 | 23 | ①회귀, ②불변식, O1(중복초과) | 범주 밖 시험+dead helper 제거 |
| `intake_gate/busy_duplicate_notice.rs` | 인라인 | 17 | 0/1 | 17 | 17 | O2(내부세목) | 파일/인라인 전면 삭제 |
| `message_handler/headless_turn/unverified_thread_tests.rs` | 전용 | 54 | 1/1 | 10 | 10 | ①회귀, O1(중복초과) | 범주 밖 시험+dead helper 제거 |
| `message_handler/turn_mark_admission_tests.rs` | 전용 | 269 | 1/1 | 10 | 10 | ①회귀, O1(중복초과) | 범주 밖 시험+dead helper 제거 |
| `message_handler/provider_dispatch/owner_input/native_input/tests/activation_e2e_tests.rs` | 전용 | 982 | 2/2 | 8 | 8 | ⑥상태차트/E2E, O1(중복초과) | 범주 밖 시험+dead helper 제거 |
| `herdr_consent/custody_tests.rs` | 전용 | 392 | 2/0 | 0 | 0 | ②불변식 | 전원 유지 |
| `herdr_consent/startup_tests.rs` | 전용 | 103 | 1/0 | 0 | 0 | ②불변식 | 전원 유지 |
| `intake_dispatch/policy_channel.rs` | 인라인 | 194 | 1/0 | 0 | 0 | ⑤외부계약 | 전원 유지 |
| `intake_dispatch/queued/decision_tests.rs` | 전용 | 144 | 1/0 | 0 | 0 | ④보안 | 전원 유지 |
| `intake_dispatch/replay_admission_tests.rs` | 전용 | 155 | 1/0 | 0 | 0 | ②불변식 | 전원 유지 |
| `intake_dispatch/tests.rs` | 전용 | 242 | 1/0 | 0 | 0 | ①회귀 | 전원 유지 |
| `intake_dispatch/tests/admission_policy_reentry_tests.rs` | 전용 | 164 | 1/0 | 0 | 0 | ⑤외부계약 | 전원 유지 |
| `intake_gate/busy_inject/payload_tests.rs` | 전용 | 111 | 1/0 | 0 | 0 | ②불변식 | 전원 유지 |
| `intake_gate/decision_guard_tests.rs` | 전용 | 108 | 1/0 | 0 | 0 | ④보안 | 전원 유지 |
| `intake_gate/live_entry_tests.rs` | 전용 | 560 | 2/0 | 0 | 0 | ①회귀, ②불변식 | 전원 유지 |
| `message_handler/attachments.rs` | 인라인 | 119 | 3/0 | 0 | 0 | ④보안 | 전원 유지 |
| `message_handler/codex_resume_companion_queue_tests.rs` | 전용 | 583 | 1/0 | 0 | 0 | ②불변식 | 전원 유지 |
| `message_handler/goal_lifecycle.rs` | 인라인 | 252 | 2/0 | 0 | 0 | ③삭제/DB | 전원 유지 |
| `message_handler/headless_turn/isolated_context_tests.rs` | 전용 | 556 | 1/0 | 0 | 0 | ②불변식 | 전원 유지 |
| `message_handler/headless_turn/process_mailbox/bridge_tests.rs` | 전용 | 448 | 2/0 | 0 | 0 | ①회귀, ②불변식 | 전원 유지 |
| `message_handler/input_payload/tests/pg_tests.rs` | 전용 | 127 | 1/0 | 0 | 0 | ②불변식 | 전원 유지 |
| `message_handler/intake_turn/adk_thread.rs` | 인라인 | 201 | 1/0 | 0 | 0 | ④보안 | 전원 유지 |
| `message_handler/intake_turn/owned_busy/dead_bound_tests.rs` | 전용 | 85 | 1/0 | 0 | 0 | ①회귀 | 전원 유지 |
| `message_handler/intake_turn/race_loss/mailbox_reaction_tests.rs` | 전용 | 100 | 1/0 | 0 | 0 | ①회귀 | 전원 유지 |
| `message_handler/intake_turn/race_loss/requeue_tests.rs` | 전용 | 96 | 1/0 | 0 | 0 | ①회귀 | 전원 유지 |
| `message_handler/intake_turn/replay_start_tests.rs` | 전용 | 520 | 1/0 | 0 | 0 | ②불변식 | 전원 유지 |
| `message_handler/intake_turn/retry_prompt/tests.rs` | 전용 | 193 | 1/0 | 0 | 0 | ①회귀 | 전원 유지 |
| `message_handler/intake_turn/start_placeholder_tests.rs` | 전용 | 415 | 1/0 | 0 | 0 | ①회귀 | 전원 유지 |
| `message_handler/intake_turn/worker_entry/custody_pg_tests.rs` | 전용 | 377 | 2/0 | 0 | 0 | ②불변식 | 전원 유지 |
| `message_handler/intake_turn/worker_entry/goal_fresh_pg_tests.rs` | 전용 | 98 | 1/0 | 0 | 0 | ③삭제/DB | 전원 유지 |
| `message_handler/pre_admission_control.rs` | 인라인 | 71 | 1/0 | 0 | 0 | ①회귀 | 전원 유지 |
| `message_handler/provider_dispatch/owner_input_idle_tests/metadata_hold.rs` | 전용 | 184 | 1/0 | 0 | 0 | ①회귀 | 전원 유지 |
| `message_handler/provider_dispatch/owner_input_rollback_tests.rs` | 전용 | 582 | 2/0 | 0 | 0 | ②불변식 | 전원 유지 |
| `message_handler/provider_dispatch/owner_input_settled_front_tests.rs` | 전용 | 361 | 2/0 | 0 | 0 | ②불변식 | 전원 유지 |
| `message_handler/provider_dispatch/owner_input_stop_gate_tests.rs` | 전용 | 324 | 1/0 | 0 | 0 | ①회귀 | 전원 유지 |
| `message_handler/provider_dispatch/start_failure_seed_tests.rs` | 전용 | 199 | 1/0 | 0 | 0 | ①회귀 | 전원 유지 |
| `message_handler/provider_dispatch/stream_json_turn/admission_tests.rs` | 전용 | 164 | 2/0 | 0 | 0 | ④보안, ⑤외부계약 | 전원 유지 |
| `message_handler/provider_dispatch_codex_herdr_followup_tests.rs` | 전용 | 350 | 1/0 | 0 | 0 | ①회귀 | 전원 유지 |
| `message_handler/provider_dispatch_codex_herdr_http_cancel_tests.rs` | 전용 | 153 | 1/0 | 0 | 0 | ⑤외부계약 | 전원 유지 |
| `message_handler/provider_dispatch_codex_herdr_tests.rs` | 전용 | 793 | 2/0 | 0 | 0 | ②불변식 | 전원 유지 |
| `message_handler/provider_dispatch_codex_t14_actual_tests.rs` | 전용 | 736 | 1/0 | 0 | 0 | ⑥상태차트/E2E | 전원 유지 |
| `message_handler/provider_dispatch_herdr_dead_bound_tests.rs` | 전용 | 228 | 1/0 | 0 | 0 | ①회귀 | 전원 유지 |
| `message_handler/provider_dispatch_herdr_exact_close_tests.rs` | 전용 | 371 | 1/0 | 0 | 0 | ①회귀 | 전원 유지 |
| `message_handler/provider_dispatch_herdr_missing_success_tests.rs` | 전용 | 242 | 1/0 | 0 | 0 | ②불변식 | 전원 유지 |
| `message_handler/provider_dispatch_herdr_tests.rs` | 전용 | 961 | 2/0 | 0 | 0 | ②불변식, ⑤외부계약 | 전원 유지 |
| `message_handler/provider_dispatch_idle_compaction_tests.rs` | 전용 | 115 | 1/0 | 0 | 0 | ①회귀 | 전원 유지 |
| `message_handler/provider_isolation_host_tests.rs` | 전용 | 110 | 1/0 | 0 | 0 | ③삭제/DB | 전원 유지 |
| `message_handler/root_replaced_recovery_tests.rs` | 전용 | 550 | 1/0 | 0 | 0 | ①회귀 | 전원 유지 |
| `message_handler/tui_followup.rs` | 인라인 | 216 | 2/0 | 0 | 0 | ①회귀 | 전원 유지 |
| `message_handler/tui_followup/busy_refusal_reply_tests.rs` | 전용 | 50 | 1/0 | 0 | 0 | ①회귀 | 전원 유지 |
| `message_handler/turn_lifecycle.rs` | 인라인 | 93 | 1/0 | 0 | 0 | ①회귀 | 전원 유지 |
| `message_handler/unverified_thread_resume_tests.rs` | 전용 | 179 | 1/0 | 0 | 0 | ①회귀 | 전원 유지 |
| `response_format.rs` | 인라인 | 131 | 3/0 | 0 | 0 | ①회귀, ②불변식, ⑤외부계약 | 전원 유지 |

## 6. 부록: 315개 `#[test]`/`#[tokio::test]` 전수 분류 원장 (0누락)

| # | 파일 | 함수명 | 줄 수 | 판정 | 근거 |
|---:|---|---|---:|---|---|
| 001 | `herdr_consent/custody_tests.rs` | `live_mailbox_custody_sink_passes_shared_durable_conformance` | 87 | ②불변식 | mailbox durable custody conformance 대표 |
| 002 | `herdr_consent/custody_tests.rs` | `live_outbox_custody_sink_passes_shared_durable_conformance_pg` | 42 | ②불변식 | PG outbox durable custody conformance 대표 |
| 003 | `herdr_consent/return_input_tests.rs` | `retired_rollbacks_leave_originals_queued_in_fifo` | 38 | ②불변식 | consent rollback 원문 FIFO 무유실 대표 1/2 |
| 004 | `herdr_consent/return_input_tests.rs` | `return_refuses_and_writes_nothing_until_every_precondition_holds` | 29 | O2(내부세목) | return precondition 내부 가드 단위 |
| 005 | `herdr_consent/return_input_tests.rs` | `applied_boot_replay_never_runs_a_returned_input` | 48 | ②불변식 | Applied receipt 재기동 replay 중복실행 차단 대표 2/2 |
| 006 | `herdr_consent/service_tests.rs` | `thread_consent_requires_a_judged_user_default_endpoint` | 53 | O2(내부세목) | thread consent endpoint 판정 내부 세목 |
| 007 | `herdr_consent/service_tests.rs` | `actual_component_owner_guard_precedes_store_for_allowed_allowall_and_missing_owner` | 85 | ④보안 | 컴포넌트 소유자·allowlist 인증 경계 |
| 008 | `herdr_consent/service_tests.rs` | `actual_component_rejects_stale_nonce_and_wrong_message_before_peer_or_apply` | 193 | ④보안 | stale nonce·위변조 메시지 거부 보안 경계 |
| 009 | `herdr_consent/startup_tests.rs` | `startup_one_corrupt_snapshot_does_not_skip_valid_accepted_neighbors` | 49 | ②불변식 | 손상 스냅샷 1건으로 이웃 스냅샷 유실 방지 대표 |
| 010 | `intake_dispatch/policy_channel.rs` | `thread_inherit_yaml_controls_intake_policy_pg` | 187 | ⑤외부계약 | YAML thread_inherit 설정 파싱·정책 상속 계약 |
| 011 | `intake_dispatch/queued.rs` | `queued_admission_carries_every_absorbed_source_message_id` | 76 | O2(내부세목) | absorbed source_message_id 전달 단위 (#012 중복) |
| 012 | `intake_dispatch/queued.rs` | `actual_merge_persistence_restores_canonical_retry_lineage_4888` | 94 | ①회귀 | #4888 병합 재시도 lineage 복원 회귀 |
| 013 | `intake_dispatch/queued/decision_tests.rs` | `decision_original_leaves_the_queue_unrun_unless_its_event_is_open_pg` | 108 | ④보안 | 미승인/종료 Decision 이벤트 큐 실행 차단 경계 |
| 014 | `intake_dispatch/queued/transition_busy_tests.rs` | `t1_a_busy_restores_original_uploads_and_new_lease` | 199 | ②불변식 | transition busy 원문·업로드·lease 복원 대표 1/2 |
| 015 | `intake_dispatch/queued/transition_busy_tests.rs` | `t1_b_selection_before_restore_must_not_take_tail` | 60 | O1(중복초과) | transition busy 선택 순서 변형 |
| 016 | `intake_dispatch/queued/transition_busy_tests.rs` | `t4_failed_restore_holds_payload_until_sixty_second_retry` | 114 | O1(중복초과) | restore 실패 60초 재시도 타이머 변형 |
| 017 | `intake_dispatch/queued/transition_busy_tests.rs` | `p2_a_full_identity_changes_refuse_but_matching_identity_takes` | 73 | O2(내부세목) | identity 비교 필드 내부 세목 |
| 018 | `intake_dispatch/queued/transition_busy_tests.rs` | `race_lost_owner_returns_original_and_marker_before_exactly_one_execution` | 49 | ②불변식 | lease 경합 패자 반환·정확히 1회 실행 대표 2/2 |
| 019 | `intake_dispatch/replay_admission_tests.rs` | `prepare_commits_the_receipt_before_the_permit_and_never_reissues_pg` | 102 | ②불변식 | receipt-before-permit 멱등성·중복발급 차단 대표 |
| 020 | `intake_dispatch/tests.rs` | `raw_attachment_foreign_owner_blocks_before_outbox_or_local_state_pg` | 50 | ①회귀 | #4439/#4550 foreign owner 첨부 유입 차단 회귀 |
| 021 | `intake_dispatch/tests/admission_policy_reentry_tests.rs` | `owner_front_reentry_rechecks_changed_requirements_pg` | 148 | ⑤외부계약 | 변경된 설정·정책 재진입 재평가 계약 |
| 022 | `intake_dispatch/tests/final_guards.rs` | `a_deferred_open_route_input_the_mailbox_drops_is_asked_for_once` | 24 | O1(중복초과) | 유실 안내 1회 통지 변형 (#032 중복) |
| 023 | `intake_gate/busy_duplicate_notice.rs` | `silences_already_queued_source_id_duplicate_notice` | 12 | O2(내부세목) | 중복 안내 억제 UI 헬퍼 단위 |
| 024 | `intake_gate/busy_inject.rs` | `adopt_error_keeps_busy_commit_mailbox` | 48 | O1(중복초과) | busy-inject adopt 실패 메일박스 보존 변형 (#026 중복) |
| 025 | `intake_gate/busy_inject.rs` | `the_gate_opens_only_on_all_or_a_readable_channel_list` | 23 | ⑤외부계약 | busy-inject 채널 목록 설정 파싱 계약 |
| 026 | `intake_gate/busy_inject/payload_tests.rs` | `unavailable_pane_hands_back_without_losing_discord_input_pg` | 52 | ②불변식 | busy-inject 불가 pane 핸드백 원문 무유실 대표 |
| 027 | `intake_gate/decision_guard_tests.rs` | `decision_forum_message_stops_at_the_gate_before_agent_intake_pg` | 58 | ④보안 | Decision 포럼 메시지의 에이전트 인테이크 진입 차단 경계 |
| 028 | `intake_gate/gate.rs` | `human_slash_policy_preserves_raw_text_and_bot_boundaries` | 88 | ④보안 | #5034 사람/봇·슬래시 인테이크 경계 |
| 029 | `intake_gate/gate.rs` | `live_human_preservation_requires_determinate_non_utility_identity` | 23 | O2(내부세목) | utility identity 판정 헬퍼 단위 |
| 030 | `intake_gate/gate.rs` | `routine_incident_is_announce_turn_input_and_still_needs_a_required_mention` | 33 | O2(내부세목) | routine announce mention 조건 단위 |
| 031 | `intake_gate/live_entry_tests.rs` | `thread_guard_reports_queue_save_failure` | 7 | ①회귀 | 12-08 복원 queue-save 실패 보고 회귀 |
| 032 | `intake_gate/live_entry_tests.rs` | `drain_and_idle_backlog_ask_to_resend_a_lost_input` | 7 | ②불변식 | 유실 입력 재전송 안내 보장 대표 |
| 033 | `intake_gate/queue_effects.rs` | `production_adapter_emits_exactly_one_queue_fallback` | 23 | O2(내부세목) | 리액션 실패 폴백 어댑터 단위 |
| 034 | `intake_gate/queue_effects.rs` | `schedules_when_enqueued_and_slot_idle` | 4 | O2(내부세목) | idle drain 스케줄 boolean 헬퍼 단위 |
| 035 | `intake_gate/queue_effects.rs` | `skips_when_enqueue_was_refused` | 5 | O2(내부세목) | 거절 시 스케줄 스킵 boolean 헬퍼 단위 |
| 036 | `intake_gate/queue_effects.rs` | `generation_restart_duplicate_repair_converges_with_stored_queue_exit_owner` | 91 | ②불변식 | 재기동 세대 중복 수리 수렴 대표 |
| 037 | `intake_gate/queue_effects.rs` | `second_merged_followup_reuses_rekeyed_card` | 14 | O2(내부세목) | UI 큐 카드 재사용 단위 |
| 038 | `intake_gate/queue_effects.rs` | `three_queued_messages_collapse_to_one_card` | 17 | O2(내부세목) | UI 큐 카드 3→1 병합 단위 |
| 039 | `intake_gate/queue_effects.rs` | `actor_advances_under_persist_lock_and_consumers_redecide` | 113 | O1(중복초과) | persist lock 동시성 변형 (#036·#041-#043 중복) |
| 040 | `intake_gate/reply_context.rs` | `attachment_reply_context_keeps_canonical_message_id_and_all_files` | 18 | O2(내부세목) | reply context 구조체 조립 단위 |
| 041 | `intake_queue_transaction.rs` | `accepted_commit_applies_reaction_and_advances_checkpoint` | 61 | ②불변식 | 큐 커밋 원자성·체크포인트 전진 대표 1/2 |
| 042 | `intake_queue_transaction.rs` | `source_id_duplicate_refusal_repairs_existing_queue_reaction_without_checkpoint` | 44 | O1(중복초과) | 중복 거절 시 리액션 수리 변형 |
| 043 | `intake_queue_transaction.rs` | `persistence_failure_does_not_emit_misleading_reaction_or_checkpoint` | 28 | ②불변식 | 영속 실패 시 체크포인트·리액션 미발행 대표 2/2 |
| 044 | `message_handler/attachments.rs` | `attachment_saved_status_p2_allowed_mentions_keep_filename` | 9 | ④보안 | allowed_mentions 멘션 스푸핑 방지 경계 |
| 045 | `message_handler/attachments.rs` | `discord_attachment_url_guard_allows_discord_cdn_hosts` | 9 | ④보안 | SSRF URL guard Discord CDN 허용 경계 |
| 046 | `message_handler/attachments.rs` | `discord_attachment_url_guard_rejects_ssrf_shapes` | 13 | ④보안 | SSRF URL guard 악성 URL 차단 보안 경계 |
| 047 | `message_handler/codex_resume_companion_queue_tests.rs` | `resume_companion_settlement_preserves_queue_then_admits_once` | 34 | ②불변식 | Codex resume companion 정산 후 큐 1회 승인 대표 (외부 3모듈 Fixture 공유) |
| 048 | `message_handler/foreign_row.rs` | `an_external_row_requeues_the_promoted_input_and_starts_it_once_after_clear` | 55 | ②불변식 | 외부 inflight row 존재 시 승격 입력 재큐잉·1회 실행 대표 1/2 |
| 049 | `message_handler/foreign_row.rs` | `a_requeued_merged_head_keeps_each_body_on_its_own_id_through_a_partial_strip` | 50 | O1(중복초과) | 병합 head partial strip 변형 |
| 050 | `message_handler/foreign_row.rs` | `a_marked_row_left_unsettled_or_taken_by_a_successor_still_refuses` | 85 | ②불변식 | 미정산·후속 row 경합 시 원문 보존 거절 대표 2/2 |
| 051 | `message_handler/goal_lifecycle.rs` | `goal_clear_reports_a_refusal_before_any_session_clear_pg` | 89 | ③삭제/DB | /goal clear 세션 삭제 전 host guard 거절 데이터 삭제 경로 |
| 052 | `message_handler/goal_lifecycle.rs` | `fresh_session_boundary_reports_a_write_that_did_not_land_pg` | 128 | ③삭제/DB | /goal fresh 세션 삭제 전 durable boundary 쓰기 검증 삭제 경로 |
| 053 | `message_handler/headless_turn.rs` | `explicit_fresh_routine_is_fresh_for_every_channel_path` | 17 | O2(내부세목) | fresh flag boolean 분기 단위 |
| 054 | `message_handler/headless_turn.rs` | `two_dm_routines_on_one_agent_do_not_share_a_tmux_session` | 17 | ①회귀 | #3463 DM 루틴 tmux 세션명 충돌 방지 회귀 |
| 055 | `message_handler/headless_turn.rs` | `fresh_routine_path_does_not_clear_provider_when_boundary_fails` | 20 | O1(중복초과) | fresh boundary 실패 단위 변형 (#052·#103 중복) |
| 056 | `message_handler/headless_turn/isolated_context_tests.rs` | `a_headless_run_leaves_its_primary_channel_session_untouched_pg` | 102 | ②불변식 | 헤드리스 루틴의 주 채널 세션 비오염 대표 |
| 057 | `message_handler/headless_turn/isolated_context_thread_tests.rs` | `a_thread_create_nobody_confirmed_is_repeated_by_neither_the_run_nor_its_log_pg` | 118 | ②불변식 | 미확인 스레드 생성 중복 방지 대표 1/2 |
| 058 | `message_handler/headless_turn/isolated_context_thread_tests.rs` | `unusable_result_thread_moves_its_pin_pg` | 100 | ②불변식 | 불능 결과 스레드 pin 안전 이전 대표 2/2 |
| 059 | `message_handler/headless_turn/isolated_context_thread_tests.rs` | `a_start_under_its_own_key_keeps_the_threads_recorded_host_pg` | 60 | O1(중복초과) | 스레드 host 기록 보존 변형 |
| 060 | `message_handler/headless_turn/isolated_context_thread_tests.rs` | `routine_process_on_an_adopted_thread_posts_pg` | 18 | O1(중복초과) | adopted thread 게시 변형 |
| 061 | `message_handler/headless_turn/isolated_context_thread_tests.rs` | `routine_process_leaves_the_human_session_pg` | 71 | O1(중복초과) | 사람 세션 비오염 스레드 변형 (#056 중복) |
| 062 | `message_handler/headless_turn/isolated_context_thread_tests.rs` | `routine_process_claude_publishes_selected_thread_pg` | 10 | O2(내부세목) | Claude 스레드 게시 프로바이더별 중복 |
| 063 | `message_handler/headless_turn/isolated_context_thread_tests.rs` | `routine_process_codex_publishes_selected_thread_pg` | 10 | O2(내부세목) | Codex 스레드 게시 프로바이더별 중복 |
| 064 | `message_handler/headless_turn/isolated_context_thread_tests.rs` | `routine_process_records_thread_before_message_event_pg` | 18 | O2(내부세목) | 스레드·메시지 이벤트 기록 순서 세목 |
| 065 | `message_handler/headless_turn/isolated_context_thread_tests.rs` | `routine_process_reply_cold_fresh_then_verified_resume_pg` | 46 | O1(중복초과) | 스레드 답장 cold-fresh/resume 변형 (#083·#305 중복) |
| 066 | `message_handler/headless_turn/process_mailbox/bridge_tests.rs` | `stream_json_long_done_keeps_frozen_parts_only_when_it_starts_with_them` | 29 | ②불변식 | agy 장문 분할 rollover 중복·누락 방지 대표 |
| 067 | `message_handler/headless_turn/process_mailbox/bridge_tests.rs` | `i8216_explicit_thread_posts_only_the_final_message` | 77 | ①회귀 | #8216 explicit thread 최종 메시지 단독 게시 회귀 |
| 068 | `message_handler/headless_turn/process_mailbox/tests.rs` | `predecessor_cannot_remove_a_live_or_already_finished_successor` | 34 | ①회귀 | #7123 선행 턴의 후속 메일박스 오삭제 방지 회귀 |
| 069 | `message_handler/headless_turn/process_mailbox/tests.rs` | `finalization_preserves_queued_successor_messages_and_their_actor` | 58 | O1(중복초과) | #7123 종료 정산 후속 보존 변형 |
| 070 | `message_handler/headless_turn/process_mailbox/tests.rs` | `retained_or_unreadable_inflight_is_preserved_with_its_actor` | 51 | O1(중복초과) | #7123 판독불가 inflight 보존 변형 |
| 071 | `message_handler/headless_turn/replay_start_origin_tests.rs` | `p7340_start_route_origin_reaches_the_started_execution_pg` | 60 | ⑤외부계약 | HTTP start route origin→실행/receipt 전파 계약 |
| 072 | `message_handler/headless_turn/replay_start_origin_tests.rs` | `refused_delegation_releases_the_caller_origin_for_another_worker_pg` | 84 | O1(중복초과) | 위임 거절 시 origin 해제 변형 |
| 073 | `message_handler/headless_turn/replay_start_origin_tests.rs` | `p7340_exact_retry_keeps_the_origin_on_the_same_execution_pg` | 58 | O1(중복초과) | exact retry origin 유지 변형 (#071·#074 중복) |
| 074 | `message_handler/headless_turn/replay_start_tests.rs` | `p4_exact_begin_ack_loss_never_clears_or_starts_again_pg` | 41 | ①회귀 | begin ack 유실 시 중복 재실행·클리어 차단 회귀 |
| 075 | `message_handler/headless_turn/replay_start_tests.rs` | `fresh_headless_start_keeps_the_session_when_its_boundary_does_not_land_pg` | 84 | O1(중복초과) | fresh headless boundary 실패 변형 (#052·#103 중복) |
| 076 | `message_handler/headless_turn/replay_start_tests/routine_provider_model_tests.rs` | `persistent_antigravity_routine_applies_model_edits_only_to_a_new_conversation_pg` | 120 | ⑤외부계약 | 루틴 PATCH 모델 변경 적용 계약 |
| 077 | `message_handler/headless_turn/replay_start_tests/routine_provider_model_tests.rs` | `antigravity_routine_posts_no_body_for_a_repeated_no_reply_pg` | 72 | ①회귀 | #5938 반복 NO_REPLY 중복 게시·오경보 방지 회귀 |
| 078 | `message_handler/headless_turn/replay_start_tests/routine_provider_model_tests.rs` | `routine_model_reaches_native_cli_ahead_of_channel_model_and_unset_inherits_pg` | 38 | ⑤외부계약 | 루틴 모델→네이티브 CLI 인자 우선순위/상속 계약 |
| 079 | `message_handler/headless_turn/replay_start_tests/routine_provider_model_tests.rs` | `routine_lifecycle_thread_uses_the_selected_provider_parent_pg` | 84 | O2(내부세목) | 루틴 스레드 parent 선택 내부 세목 |
| 080 | `message_handler/headless_turn/routine_metadata.rs` | `e2e_thread_inherits_codex_launch_and_checks_effort_against_routine_model` | 102 | ⑤외부계약 | 루틴 스레드 Codex launch/effort 설정 검증 계약 |
| 081 | `message_handler/headless_turn/routine_metadata.rs` | `routine_thread_uses_parent_prompt_file_and_thread_binding_wins` | 27 | O2(내부세목) | prompt_file 해석 헬퍼 단위 |
| 082 | `message_handler/headless_turn/unverified_thread_tests.rs` | `persistent_herdr_routine_uses_verified_thread_key_pg` | 10 | O1(중복초과) | verified 스레드 키 대칭 변형 (#083 중복) |
| 083 | `message_handler/headless_turn/unverified_thread_tests.rs` | `an_api_turn_into_an_unverified_thread_starts_fresh_pg` | 36 | ①회귀 | #8372 미검증 스레드 API 턴 오염 재개 방지 회귀 |
| 084 | `message_handler/input_payload/tests/pg_tests.rs` | `normal_and_busy_preparation_preserve_attachment_bytes_and_retention_pg` | 106 | ②불변식 | 정상/busy 경로 첨부 바이트·보존 무유실 대표 |
| 085 | `message_handler/intake_turn.rs` | `builder_cannot_replace_an_already_adopted_intake_outbox_identity` | 23 | O2(내부세목) | outbox builder identity 교체 금지 단위 |
| 086 | `message_handler/intake_turn.rs` | `builder_persists_every_absorbed_source_message_id` | 42 | O2(내부세목) | outbox builder source_message_id 단위 (#012 중복) |
| 087 | `message_handler/intake_turn.rs` | `cleared_set_covers_every_intake_gate_queue_reaction` | 20 | O2(내부세목) | 리액션 이모지 상수 집합 대조 단위 |
| 088 | `message_handler/intake_turn/adk_thread.rs` | `e2e_role_conflict_settles_only_its_front_and_restores_original_input` | 142 | ④보안 | E2E 채널 role 충돌 격리·원문 복원 경계 |
| 089 | `message_handler/intake_turn/owned_busy/dead_bound_tests.rs` | `the_owner_is_compared_with_the_asking_provider_never_a_claude_constant` | 29 | ①회귀 | #8422 Claude 상수 하드코딩 버그 회귀 |
| 090 | `message_handler/intake_turn/owned_busy_missing_tests.rs` | `a_confirmed_missing_working_pane_ends_its_watch_without_dropping_the_front` | 149 | O1(중복초과) | missing working pane 워치 종료·원문보존 변형 (#253·#260 중복) |
| 091 | `message_handler/intake_turn/placeholder_handoff.rs` | `only_confirmed_missing_replaces_bound_busy_notice_4888` | 94 | ①회귀 | #4888 미확인 상태 busy notice 오교체 방지 회귀 |
| 092 | `message_handler/intake_turn/placeholder_handoff.rs` | `reused_busy_notice_deletes_stale_queued_card_only_when_unowned` | 108 | O2(내부세목) | UI stale queued card 삭제 세목 |
| 093 | `message_handler/intake_turn/race_loss/mailbox_reaction_tests.rs` | `busy_result_warns_without_claiming_queue_reaction` | 69 | ①회귀 | #4554 race loss 시 리액션 오점유 방지 회귀 |
| 094 | `message_handler/intake_turn/race_loss/requeue_tests.rs` | `owner_return_preserves_marker_rejects_wrong_lease_and_runs_once` | 75 | ①회귀 | #4794/#4960 원자적 리바인딩·잘못된 lease 거절 회귀 |
| 095 | `message_handler/intake_turn/replay_start_tests.rs` | `b_actual_leader_begin_races_spawned_worker_and_loser_keeps_delivery_custody_pg` | 148 | ②불변식 | leader vs worker 동시 begin 경합 시 custody 보존 대표 |
| 096 | `message_handler/intake_turn/retry_prompt/tests.rs` | `borrowed_preludes_survive_six_requeues_disk_restart_and_first_inflight_save_pg` | 173 | ①회귀 | 초안 있는 TUI 6회 재큐잉·재기동 서두/원문 무유실 회귀 |
| 097 | `message_handler/intake_turn/runtime_transition.rs` | `queued_busy_returns_only_owned_vector_and_keeps_later_session_uploads` | 48 | O1(중복초과) | transition busy 업로드 반환 변형 (#014 중복) |
| 098 | `message_handler/intake_turn/runtime_transition.rs` | `transition_busy_front_starts_once_after_the_holder_releases` | 119 | O1(중복초과) | transition 해제 후 1회 시작 변형 (#014·#018 중복) |
| 099 | `message_handler/intake_turn/session_preparation/restore_tests.rs` | `preparation_follows_a_pane_rotation_its_settle_pass_has_not_retired` | 58 | O1(중복초과) | /clear pane rotation 후속 세션 선택 변형 (#114·#231 중복) |
| 100 | `message_handler/intake_turn/start_placeholder_tests.rs` | `repeated_refused_starts_leave_no_placeholder_and_the_admitted_start_keeps_one` | 10 | ①회귀 | #7290 거절 시작마다 유령 자리표시 누적 회귀 |
| 101 | `message_handler/intake_turn/worker_entry/custody_pg_tests.rs` | `custody_pg_preexisting_unreceipted_open_delivery_is_preserved_not_replayed_pg` | 79 | ②불변식 | 미영수 open delivery 중복 재생 차단 대표 1/2 |
| 102 | `message_handler/intake_turn/worker_entry/custody_pg_tests.rs` | `owner_cleanup_unclaimed_legacy_pending_keeps_fifo_and_executes_once_pg` | 106 | ②불변식 | 클러스터 페일오버 미점유 legacy pending FIFO 1회 실행 대표 2/2 |
| 103 | `message_handler/intake_turn/worker_entry/goal_fresh_pg_tests.rs` | `intake_goal_fresh_keeps_the_session_when_its_boundary_does_not_land_pg` | 88 | ③삭제/DB | Codex 인테이크 /goal --fresh 경계 실패 시 세션 삭제 차단 경로 |
| 104 | `message_handler/intake_turn/worker_entry/preserve_cancel_tests.rs` | `a_called_off_start_requeues_its_input_with_the_preservation_it_was_claimed_with` | 11 | O1(중복초과) | cancel-preservation 표식 재큐잉 변형 (#312 중복) |
| 105 | `message_handler/pre_admission_control.rs` | `route_branch_table_is_pinned` | 29 | ①회귀 | #5660 S3 P1-1 /goal clear↔control 라우팅 우선순위 회귀 |
| 106 | `message_handler/provider_dispatch.rs` | `agy_discord_dispatch_preserves_turn_identity_policy_and_cancellation` | 63 | O2(내부세목) | agy dispatch 옵션 배선 내부 단위 |
| 107 | `message_handler/provider_dispatch.rs` | `configured_herdr_turn_reaches_no_tmux_or_process_driver_until_an_executor_is_wired_pg` | 125 | O2(내부세목) | 미배선 Herdr executor 게이트 순서 단위 |
| 108 | `message_handler/provider_dispatch/handoff_retry_tests.rs` | `a_decision_start_keeps_its_delay_clock_behind_a_prior_process_herdr_row` | 74 | O1(중복초과) | Decision 지연 시계 보존 변형 |
| 109 | `message_handler/provider_dispatch/handoff_retry_tests.rs` | `hold_effects_run_once_per_writer_generation_even_when_the_writer_changes_mid_notice` | 125 | ②불변식 | writer 세대별 hold effect 1회 실행 대표 |
| 110 | `message_handler/provider_dispatch/handoff_retry_tests.rs` | `http_start_rechecks_after_active_turn_ends_without_a_wake` | 144 | O1(중복초과) | wake 없이 active turn 종료 재점검 변형 |
| 111 | `message_handler/provider_dispatch/handoff_retry_tests.rs` | `http_start_rechecks_persisted_readiness_without_a_watch_pg` | 95 | O1(중복초과) | wake 없이 persisted readiness 재점검 변형 |
| 112 | `message_handler/provider_dispatch/handoff_retry_tests.rs` | `imessage_rechecks_when_session_transition_unlocks_without_a_wake_pg` | 58 | O1(중복초과) | iMessage transition unlock 재점검 변형 |
| 113 | `message_handler/provider_dispatch/handoff_retry_tests.rs` | `imessage_transition_hold_keeps_its_first_deadline_and_retains_unsent_pg` | 83 | O1(중복초과) | iMessage hold deadline 보존 변형 (#160 중복) |
| 114 | `message_handler/provider_dispatch/owner_input/native_input/tests.rs` | `first_claude_input_after_clear_reaches_the_new_tmux_execution` | 157 | ②불변식 | /clear 직후 첫 Claude 입력 새 tmux 도달 대표 |
| 115 | `message_handler/provider_dispatch/owner_input/native_input/tests.rs` | `native_8148_b2b2_created_primary_and_follower_ack_before_key` | 217 | ①회귀 | #8148 native primary/follower key 전 ACK 회귀 1/2 |
| 116 | `message_handler/provider_dispatch/owner_input/native_input/tests.rs` | `native_8148_b2b2_no_key_keeps_original_and_disarms_native_custody` | 5 | ①회귀 | #8148 no-key 원문 보존·custody 해제 회귀 2/2 |
| 117 | `message_handler/provider_dispatch/owner_input/native_input/tests.rs` | `native_no_key_record_outlasts_a_brief_registry_contention` | 7 | O1(중복초과) | no-key 레지스트리 경합 변형 |
| 118 | `message_handler/provider_dispatch/owner_input/native_input/tests.rs` | `native_no_key_turn_frees_the_channel_when_its_record_stays_busy` | 16 | O1(중복초과) | no-key busy 채널 해제 변형 |
| 119 | `message_handler/provider_dispatch/owner_input/native_input/tests.rs` | `a_producer_unwound_pre_key_start_still_rewinds_its_own_row` | 148 | ②불변식 | pre-key unwind 자기 row 되감기 대표 |
| 120 | `message_handler/provider_dispatch/owner_input/native_input/tests/activation_e2e_tests.rs` | `native_8148_activation_isolated_herdr_strict_resume_and_event_wake_pg` | 4 | ⑥상태차트/E2E | #8148 격리 Herdr strict resume + event wake E2E 1/2 |
| 121 | `message_handler/provider_dispatch/owner_input/native_input/tests/activation_e2e_tests.rs` | `native_8148_activation_isolated_herdr_stop_only_preserves_original_pg` | 4 | O1(중복초과) | #8148 stop-only 변형 (E2E 초과분) |
| 122 | `message_handler/provider_dispatch/owner_input/native_input/tests/activation_e2e_tests.rs` | `native_8148_activation_isolated_herdr_withdraw_event_wake_pg` | 4 | O1(중복초과) | #8148 withdraw event wake 변형 (E2E 초과분) |
| 123 | `message_handler/provider_dispatch/owner_input/native_input/tests/activation_e2e_tests.rs` | `native_8148_activation_isolated_herdr_current_remove_event_fifo_pg` | 4 | ⑥상태차트/E2E | #8148 격리 Herdr absorption + FIFO drain E2E 2/2 |
| 124 | `message_handler/provider_dispatch/owner_input_codex_native_tests.rs` | `a_held_codex_start_waits_twenty_minutes_behind_a_pane_turn` | 9 | ②불변식 | Codex pane turn 중 미전송 대기 대표 1/2 |
| 125 | `message_handler/provider_dispatch/owner_input_codex_native_tests.rs` | `a_held_codex_start_is_retained_when_its_rollout_becomes_unreadable_after_a_pane_turn` | 10 | O1(중복초과) | Codex rollout unreadable 보존 변형 |
| 126 | `message_handler/provider_dispatch/owner_input_codex_native_tests.rs` | `a_codex_start_waits_through_other_and_unnamed_ends_pg` | 5 | ①회귀 | Codex 타 turn 종료를 자기 turn 종료로 오인 회귀 |
| 127 | `message_handler/provider_dispatch/owner_input_codex_native_tests.rs` | `a_codex_start_runs_after_its_turns_own_abort_pg` | 5 | ②불변식 | Codex 자기 turn abort 후 1회 실행 대표 2/2 |
| 128 | `message_handler/provider_dispatch/owner_input_codex_native_tests.rs` | `a_codex_start_on_a_rollout_with_no_start_waits_pg` | 5 | O1(중복초과) | Codex rollout no-start 대기 변형 |
| 129 | `message_handler/provider_dispatch/owner_input_codex_native_tests.rs` | `a_codex_start_waits_while_a_new_start_line_is_torn_pg` | 5 | O1(중복초과) | Codex torn start line 대기 변형 |
| 130 | `message_handler/provider_dispatch/owner_input_codex_native_tests.rs` | `a_codex_start_waits_through_an_unnamed_end_after_its_turns_own_pg` | 5 | O1(중복초과) | Codex unnamed end 후속 대기 변형 |
| 131 | `message_handler/provider_dispatch/owner_input_codex_native_tests.rs` | `a_codex_start_reads_its_bound_rollout_over_a_newer_one_pg` | 5 | O1(중복초과) | Codex bound rollout 우선 판독 변형 |
| 132 | `message_handler/provider_dispatch/owner_input_codex_native_tests.rs` | `a_codex_start_waits_while_its_pane_is_bound_to_another_cwd_pg` | 5 | O1(중복초과) | Codex 타 cwd 바인딩 대기 변형 |
| 133 | `message_handler/provider_dispatch/owner_input_codex_native_tests.rs` | `a_codex_start_waits_while_its_verified_input_is_blocked_pg` | 5 | O1(중복초과) | Codex verified input blocked 대기 변형 |
| 134 | `message_handler/provider_dispatch/owner_input_codex_native_tests.rs` | `a_start_for_a_label_pane_reads_no_channel_session_rollout` | 9 | O1(중복초과) | Codex label pane rollout 미판독 변형 |
| 135 | `message_handler/provider_dispatch/owner_input_codex_native_tests.rs` | `a_claimed_codex_start_waits_unsent_for_a_turn_opened_before_its_late_read_pg` | 5 | O1(중복초과) | Codex late read unsent 대기 변형 |
| 136 | `message_handler/provider_dispatch/owner_input_codex_native_tests.rs` | `a_scheduled_start_keeps_its_cap_through_boot_when_the_pane_stays_unreadable` | 82 | O1(중복초과) | Codex 부팅 후 unreadable cap 유지 변형 |
| 137 | `message_handler/provider_dispatch/owner_input_codex_native_tests.rs` | `a_scheduled_start_reaches_its_cap_when_one_unreadable_look_precedes_pane_loss` | 38 | O1(중복초과) | Codex pane loss cap 도달 변형 |
| 138 | `message_handler/provider_dispatch/owner_input_codex_tests.rs` | `codex_renderer_exits_after_test_parent_is_killed` | 107 | O2(내부세목) | 가짜 codex renderer 프로세스 종료 테스트 하네스 자체 시험 |
| 139 | `message_handler/provider_dispatch/owner_input_codex_tests.rs` | `owner_drive_codex_delivers_draft_busy_and_unknown_turn_once` | 117 | ②불변식 | Codex owner drive draft/busy/unknown 1회 전달 대표 1/2 |
| 140 | `message_handler/provider_dispatch/owner_input_codex_tests.rs` | `a_codex_modal_that_closes_wakes_the_drive_to_deliver_once` | 38 | O1(중복초과) | Codex modal 닫힘 wake 변형 (#183 중복) |
| 141 | `message_handler/provider_dispatch/owner_input_codex_tests.rs` | `owner_codex_changed_source_and_late_copy_mode_never_receive_payload` | 26 | O1(중복초과) | Codex changed source/copy-mode 거절 변형 |
| 142 | `message_handler/provider_dispatch/owner_input_codex_tests.rs` | `an_idle_codex_load_that_fails_once_is_pasted_once_without_another_wake` | 16 | O1(중복초과) | Codex buffer load 1회 실패 재시도 변형 (#184 중복) |
| 143 | `message_handler/provider_dispatch/owner_input_codex_tests.rs` | `a_sent_idle_turn_whose_settlement_fails_holds_its_capacity_until_its_ai_turn_ends_pg` | 10 | ②불변식 | Enter 전송 후 정산 실패 시 용량 슬롯 보존 대표 2/2 |
| 144 | `message_handler/provider_dispatch/owner_input_codex_tests.rs` | `an_unsent_idle_write_whose_custody_fails_returns_its_capacity_at_once_pg` | 10 | O1(중복초과) | 미전송 실패 시 용량 즉시 반환 대칭 변형 (#143 중복) |
| 145 | `message_handler/provider_dispatch/owner_input_codex_tests.rs` | `a_codex_pane_or_load_failure_holds_timed_and_a_modal_waits_untimed` | 96 | O2(내부세목) | Codex 30s/2min 타이머·안내 정책 세목 |
| 146 | `message_handler/provider_dispatch/owner_input_idle_tests.rs` | `a_busy_arrival_uses_the_idle_turns_live_binding_before_its_row_handoff` | 6 | O1(중복초과) | idle→busy live binding 전이 변형 |
| 147 | `message_handler/provider_dispatch/owner_input_idle_tests.rs` | `queued_and_new_busy_arrivals_merge_once_before_the_idle_turns_row_handoff` | 4 | O1(중복초과) | busy 병합 1회 변형 |
| 148 | `message_handler/provider_dispatch/owner_input_idle_tests.rs` | `an_unobserved_busy_arrival_waits_and_starts_once_after_the_turn_boundary` | 4 | O1(중복초과) | unobserved busy 턴 경계 대기 변형 |
| 149 | `message_handler/provider_dispatch/owner_input_idle_tests.rs` | `clear_completion_resumes_the_busy_owner_once` | 7 | O1(중복초과) | clear 완료 후 busy 재개 변형 |
| 150 | `message_handler/provider_dispatch/owner_input_idle_tests.rs` | `short_intake_transition_waits_for_a_and_delivers_once` | 7 | O1(중복초과) | short intake transition 대기 변형 |
| 151 | `message_handler/provider_dispatch/owner_input_idle_tests.rs` | `idle_observer_delivers_the_first_input_before_its_transcript_exists` | 6 | ①회귀 | #7676 트랜스크립트 생성 전 첫 입력 전달 회귀 1/2 |
| 152 | `message_handler/provider_dispatch/owner_input_idle_tests.rs` | `tmux_owned_start_delivers_after_permission_mode` | 77 | O1(중복초과) | permission mode 대기 변형 (#276 중복) |
| 153 | `message_handler/provider_dispatch/owner_input_idle_tests.rs` | `an_idle_pane_takes_each_queued_front_once_through_its_own_observer` | 65 | ②불변식 | idle pane FIFO 다중 입력 각 1회 전달 대표 |
| 154 | `message_handler/provider_dispatch/owner_input_idle_tests.rs` | `an_observer_attaching_during_the_idle_refusal_preserves_its_wake` | 21 | O1(중복초과) | idle refusal 중 observer attach wake coalescing 변형 |
| 155 | `message_handler/provider_dispatch/owner_input_idle_tests.rs` | `a_pending_observer_becoming_readable_wakes_after_the_refused_token_finishes` | 5 | O1(중복초과) | pending observer readable wake 변형 |
| 156 | `message_handler/provider_dispatch/owner_input_idle_tests.rs` | `a_boot_recovery_hands_the_kept_front_to_the_owner_drive` | 39 | ①회귀 | #7676 부팅 V2 큐 재채택→owner drive 전달 회귀 2/2 |
| 157 | `message_handler/provider_dispatch/owner_input_idle_tests.rs` | `a_pane_under_another_account_is_replaced_before_any_front_is_written` | 67 | ④보안 | 타 계정 pane 키 입력 차단·교체 보안 격리 경계 |
| 158 | `message_handler/provider_dispatch/owner_input_idle_tests.rs` | `a_short_native_busy_attachment_waits_for_the_refused_token_to_finish` | 5 | O1(중복초과) | short native busy refused token 대기 변형 |
| 159 | `message_handler/provider_dispatch/owner_input_idle_tests/metadata_hold.rs` | `tmux_metadata_only_readiness_hold_refuses_once_without_another_wake_pg` | 116 | ①회귀 | #8222 재시작 뒤 유휴 압축 pane 무기한 Held 재발 회귀 |
| 160 | `message_handler/provider_dispatch/owner_input_idle_tests/metadata_hold/review_tests.rs` | `readiness_review_retry_inherits_the_exact_first_due_pg` | 73 | O1(중복초과) | readiness review first due 상속 변형 |
| 161 | `message_handler/provider_dispatch/owner_input_idle_tests/metadata_hold/review_tests.rs` | `readiness_review_modal_preserves_the_original_pg` | 5 | O1(중복초과) | readiness review modal 원문 보존 변형 |
| 162 | `message_handler/provider_dispatch/owner_input_native_read_tests.rs` | `a_start_behind_an_unsettled_boot_input_is_delivered_once_it_settles_pg` | 9 | O1(중복초과) | unsettled boot input 대기 변형 |
| 163 | `message_handler/provider_dispatch/owner_input_native_read_tests.rs` | `a_start_behind_a_restarted_herdr_row_is_delivered_once_it_settles_pg` | 9 | O1(중복초과) | restarted herdr row 대기 변형 |
| 164 | `message_handler/provider_dispatch/owner_input_native_read_tests.rs` | `i8457r_marked_row_is_settled_by_the_waiting_start_pg` | 9 | ①회귀 | #8457 marked row 대기 시작 정산 회귀 1/2 |
| 165 | `message_handler/provider_dispatch/owner_input_native_read_tests.rs` | `i8457r_a_bound_provider_exits_without_retire_and_the_waiting_start_is_delivered_pg` | 10 | O1(중복초과) | #8457 bound provider exit 변형 (초과분) |
| 166 | `message_handler/provider_dispatch/owner_input_native_read_tests.rs` | `i8457_md_cancelling_the_boot_watched_front_delivers_only_its_successor_pg` | 9 | ①회귀 | #8457 boot-watched front 취소 시 후속만 전달 회귀 2/2 |
| 167 | `message_handler/provider_dispatch/owner_input_native_read_tests.rs` | `a_start_waits_unclaimed_while_its_pane_reads_unknown_pg` | 9 | ②불변식 | native pane unknown 판독 시 미점유 대기 대표 |
| 168 | `message_handler/provider_dispatch/owner_input_native_read_tests.rs` | `a_start_held_late_by_a_native_turn_runs_once_after_it_ends_pg` | 9 | O1(중복초과) | late native turn 대기 변형 |
| 169 | `message_handler/provider_dispatch/owner_input_native_read_tests.rs` | `an_idle_late_read_is_registered_without_reading_the_pane_again_pg` | 9 | O2(내부세목) | idle late read 중복 판독 생략 내부 최적화 |
| 170 | `message_handler/provider_dispatch/owner_input_native_read_tests.rs` | `a_start_naming_no_pane_waits_on_the_pane_discord_names_pg` | 9 | O2(내부세목) | pane 이름 누락 시 Discord 이름 폴백 해석 |
| 171 | `message_handler/provider_dispatch/owner_input_native_read_tests.rs` | `a_start_whose_pane_name_lookup_failed_waits_unclaimed_until_named_pg` | 9 | O1(중복초과) | pane 이름 조회 실패 대기 변형 |
| 172 | `message_handler/provider_dispatch/owner_input_owned_stop_tests.rs` | `owner_busy_absorbed_without_a_token_stops_the_external_turn` | 34 | ②불변식 | 토큰 없는 busy 흡수 시 외부 턴 stop 전달 대표 |
| 173 | `message_handler/provider_dispatch/owner_input_owned_stop_tests.rs` | `an_open_but_submitted_durable_source_under_live_turn_chrome_stays_unconfirmed` | 12 | O1(중복초과) | live chrome 하 submitted source 미확정 변형 |
| 174 | `message_handler/provider_dispatch/owner_input_rollback_tests.rs` | `owned_front_on_a_busy_pane_is_pasted_once_without_completion` | 65 | ②불변식 | 외부 턴 busy pane 1회 주입·오완료 방지 대표 1/2 |
| 175 | `message_handler/provider_dispatch/owner_input_rollback_tests.rs` | `a_start_waiting_across_a_restart_runs_once_after_the_carried_row_closes_pg` | 135 | ②불변식 | 재기동 가로질러 carried row 종료 후 1회 실행 대표 2/2 |
| 176 | `message_handler/provider_dispatch/owner_input_settled_front_tests.rs` | `a_kept_front_another_node_completed_leaves_without_a_turn_pg` | 93 | ②불변식 | 타 노드 완료 receipt 존재 시 중복 턴 차단 대표 1/2 |
| 177 | `message_handler/provider_dispatch/owner_input_settled_front_tests.rs` | `a_front_with_merged_followers_starts_as_before_pg` | 29 | ②불변식 | 병합 follower 포함 시 primary receipt 오폐기 방지 대표 2/2 |
| 178 | `message_handler/provider_dispatch/owner_input_single_marker_tests.rs` | `busy_crash_snapshot_before_first_key_preserves_the_accepted_original` | 85 | O1(중복초과) | 첫 키 전 크래시 원문 보존 변형 (#187·#206 중복) |
| 179 | `message_handler/provider_dispatch/owner_input_start_wait_tests.rs` | `an_ended_executions_unsettled_record_lets_the_machine_start_go_pg` | 20 | O1(중복초과) | 종료 실행 미정산 해제 변형 (#164 중복) |
| 180 | `message_handler/provider_dispatch/owner_input_start_wait_tests.rs` | `reconnected_start_wait_logs_held_reason_pg` | 103 | O2(내부세목) | reconnected start wait held reason 로그 세목 |
| 181 | `message_handler/provider_dispatch/owner_input_stop_gate_tests.rs` | `cold_claude_first_input_waits_for_the_same_execution` | 321 | ①회귀 | #7754 cold Claude 첫 입력 중 !stop 키 주입 차단 회귀 |
| 182 | `message_handler/provider_dispatch/owner_input_tests.rs` | `the_front_handoff_runs_from_its_arguments_and_never_an_ungranted_front` | 43 | O2(내부세목) | handoff 인자 기반 실행 내부 단위 |
| 183 | `message_handler/provider_dispatch/owner_input_tests.rs` | `a_closing_modal_wakes_the_drive_to_deliver_its_held_front_once` | 31 | ②불변식 | modal 대기→닫힘 시 held front 1회 전달 대표 |
| 184 | `message_handler/provider_dispatch/owner_input_tests.rs` | `a_busy_buffer_that_fails_to_load_once_is_pasted_once_without_another_wake` | 18 | O1(중복초과) | busy buffer load 1회 실패 재시도 변형 |
| 185 | `message_handler/provider_dispatch/owner_input_tests.rs` | `a_due_passed_before_c_s_parks_nothing_and_refuses_the_busy_input` | 26 | O1(중복초과) | readiness due 만료 C-s 전 거절 변형 |
| 186 | `message_handler/provider_dispatch/owner_input_tests.rs` | `startup_enter_never_reaches_a_replaced_pane` | 47 | ②불변식 | 교체된 tmux pane에 startup Enter 오주입 차단 대표 |
| 187 | `message_handler/provider_dispatch/owner_input_tests.rs` | `owned_failure_after_a_key_keeps_the_created_session` | 18 | ②불변식 | 첫 키 이후 실패 시 Unknown 유지·중복 재전송 차단 대표 |
| 188 | `message_handler/provider_dispatch/owner_input_tests.rs` | `retained_unconfirmed_input_keeps_its_custody_notice_until_settled` | 46 | O2(내부세목) | custody notice UI 수명 단위 1/2 |
| 189 | `message_handler/provider_dispatch/owner_input_tests.rs` | `cancelled_known_not_sent_input_clears_its_custody_notice` | 54 | O2(내부세목) | cancel-queued 후 custody notice UI 삭제 단위 2/2 |
| 190 | `message_handler/provider_dispatch/owner_input_tests.rs` | `consecutive_input_goes_into_a_busy_turn_as_one_prompt` | 112 | ②불변식 | 동일 작성자 연속 입력 1회 병합·순서 전달 대표 |
| 191 | `message_handler/provider_dispatch/owner_input_tests.rs` | `busy_native_pin_submitted_write_arms_before_its_answer_observer` | 14 | O2(내부세목) | answer observer arming 내부 순서 단위 |
| 192 | `message_handler/provider_dispatch/owner_input_tests.rs` | `early_hourglass_only_idle_head_has_reaction_at_wake` | 37 | O2(내부세목) | early_hourglass UI 리액션 단위 1/8 |
| 193 | `message_handler/provider_dispatch/owner_input_tests.rs` | `early_hourglass_handoff_reuses_start_or_restores_mailbox` | 74 | O2(내부세목) | early_hourglass UI 리액션 단위 2/8 |
| 194 | `message_handler/provider_dispatch/owner_input_tests.rs` | `early_hourglass_cancel_during_or_after_add_removes_it` | 56 | O2(내부세목) | early_hourglass UI 리액션 단위 3/8 |
| 195 | `message_handler/provider_dispatch/owner_input_tests.rs` | `early_hourglass_handoff_return_settles_an_add_still_in_flight` | 43 | O2(내부세목) | early_hourglass UI 리액션 단위 4/8 |
| 196 | `message_handler/provider_dispatch/owner_input_tests.rs` | `early_hourglass_channel_clear_removes_hourglass` | 33 | O2(내부세목) | early_hourglass UI 리액션 단위 5/8 |
| 197 | `message_handler/provider_dispatch/owner_input_tests.rs` | `early_hourglass_worker_wake_distinguishes_routed_live_and_drained_input` | 40 | O2(내부세목) | early_hourglass UI 리액션 단위 6/8 |
| 198 | `message_handler/provider_dispatch/owner_input_tests.rs` | `early_hourglass_boot_clears_settled_empty_queue` | 67 | O2(내부세목) | early_hourglass UI 리액션 단위 7/8 |
| 199 | `message_handler/provider_dispatch/owner_input_tests.rs` | `early_hourglass_boot_clears_expired_front_and_keeps_started_input` | 45 | O2(내부세목) | early_hourglass UI 리액션 단위 8/8 |
| 200 | `message_handler/provider_dispatch/owner_start_failure_tests.rs` | `start_failure_repeated_retains_once_and_delivers_b_pg` | 20 | ⑥상태차트/E2E | #7787 start-failure 상태 차트 분류·유한 재시도 계약 1/2 |
| 201 | `message_handler/provider_dispatch/owner_start_failure_tests.rs` | `start_failure_discord_preserves_typed_confirmed_refusal_pg` | 13 | ⑥상태차트/E2E | #7787 start-failure 상태 차트 typed confirmed refusal 계약 2/2 |
| 202 | `message_handler/provider_dispatch/owner_start_failure_tests.rs` | `start_failure_blocked_notice_does_not_block_b_pg` | 16 | O1(중복초과) | start-failure notice 차단 방지 변형 |
| 203 | `message_handler/provider_dispatch/owner_start_failure_tests.rs` | `start_failure_own_timeout_waits_for_its_due_and_counts_no_failed_start_pg` | 13 | O1(중복초과) | start-failure own timeout 카운트 변형 |
| 204 | `message_handler/provider_dispatch/start_failure_missing_tests.rs` | `a_repaired_start_failure_discards_only_its_claim_and_notices_once` | 97 | O1(중복초과) | start-failure 1회 폐기·안내 변형 (#200·#254 중복) |
| 205 | `message_handler/provider_dispatch/start_failure_missing_tests.rs` | `a_discarded_claims_failed_reason_is_retried_once_by_the_existing_outbox_pg` | 181 | ②불변식 | 폐기된 claim 실패 사유 outbox 1회 재전송 대표 |
| 206 | `message_handler/provider_dispatch/start_failure_seed_tests.rs` | `a_start_whose_key_may_have_reached_the_pane_keeps_its_row` | 17 | ①회귀 | #8399 S3b-2 키 도달 가능 시점 row/seed 원자적 보존 회귀 |
| 207 | `message_handler/provider_dispatch/stream_json_turn/admission_tests.rs` | `only_the_exact_saved_discord_mailbox_claim_can_supply_the_input` | 40 | ④보안 | 정확히 일치하는 saved mailbox claim만 입력 공급 허용 경계 |
| 208 | `message_handler/provider_dispatch/stream_json_turn/admission_tests.rs` | `disabled_acp_dispatch_keeps_legacy_contract_without_relay` | 95 | ⑤외부계약 | ACP 비활성 설정 시 레거시 계약 유지 |
| 209 | `message_handler/provider_dispatch_codex_herdr_followup_tests.rs` | `model_selection_replaces_bound_once_and_delivers_both_inputs_pg` | 9 | ①회귀 | 12-07 복원 모델 전환 시 bound 1회 교체·양 입력 무유실 회귀 |
| 210 | `message_handler/provider_dispatch_codex_herdr_http_cancel_tests.rs` | `a_non_forced_http_cancel_settles_a_live_turn_on_its_own_abort_pg` | 54 | ⑤외부계약 | 12-08 복원 HTTP non-forced /stop 외부 계약 |
| 211 | `message_handler/provider_dispatch_codex_herdr_retired_tests.rs` | `a_retired_codex_row_starts_one_new_execution_that_takes_its_input_once_and_binds_pg` | 54 | O1(중복초과) | Retired Codex row 후속 1회 시작 변형 (#285 중복) |
| 212 | `message_handler/provider_dispatch_codex_herdr_tests.rs` | `stale_codex_herdr_turn_releases_only_after_its_own_rollout_completion_pg` | 113 | ②불변식 | Codex Herdr stale 턴 자기 rollout 완료 후 해제 대표 1/2 |
| 213 | `message_handler/provider_dispatch_codex_herdr_tests.rs` | `an_unclear_first_write_keeps_the_hold_and_the_next_prompt_writes_nothing_pg` | 20 | ②불변식 | Codex Herdr 불확실 첫 쓰기 hold·중복 쓰기 차단 대표 2/2 |
| 214 | `message_handler/provider_dispatch_codex_herdr_tests/restart_resume_tests.rs` | `resumed_pending_after_boot_reads_only_seed_reply_pg` | 135 | O1(중복초과) | Codex Herdr 재기동 resume 경계 변형 (#212·#263 중복) |
| 215 | `message_handler/provider_dispatch_codex_t14_actual_tests.rs` | `codex_actual_client_and_executor_keep_one_live_execution_pg` | 97 | ⑥상태차트/E2E | 12-07 복원 T14 실제 scratch Herdr + 실 클라이언트 풀스택 E2E |
| 216 | `message_handler/provider_dispatch_herdr_busy_entry_tests.rs` | `an_early_new_herdr_execution_cannot_borrow_its_old_global_pin_pg` | 168 | ②불변식 | 새 Herdr 실행 구 global pin 오차용 차단 대표 1/2 |
| 217 | `message_handler/provider_dispatch_herdr_busy_entry_tests.rs` | `an_input_before_source_promotion_wakes_once_on_its_authentic_hook_pg` | 287 | ②불변식 | source 승격 전 입력 정본 hook 1회 기상 대표 2/2 |
| 218 | `message_handler/provider_dispatch_herdr_busy_entry_tests.rs` | `a_pinless_held_input_wakes_on_idle_proof_without_another_hook_pg` | 99 | O1(중복초과) | pinless held input idle wake 변형 |
| 219 | `message_handler/provider_dispatch_herdr_busy_late_tests.rs` | `a_clear_discarded_late_held_original_never_returns_on_verified_clear_pg` | 42 | ②불변식 | clear 폐기 late-held 입력 부활 방지 대표 1/2 |
| 220 | `message_handler/provider_dispatch_herdr_busy_late_tests.rs` | `an_idle_herdr_front_waits_for_queue_eligible_turn_completion_pg` | 74 | O1(중복초과) | idle herdr front queue-eligible 대기 변형 |
| 221 | `message_handler/provider_dispatch_herdr_busy_late_tests.rs` | `unavailable_herdr_output_keeps_owned_input_in_custody_pg` | 61 | ②불변식 | Herdr 출력 불가 시 owned 입력 custody 유지 대표 2/2 |
| 222 | `message_handler/provider_dispatch_herdr_busy_late_tests.rs` | `background_task_lease_releases_herdr_front_and_follower_in_order_pg` | 4 | O1(중복초과) | background task lease 순서 해제 변형 |
| 223 | `message_handler/provider_dispatch_herdr_busy_late_tests.rs` | `monitor_parent_settles_before_followup_pg` | 4 | O1(중복초과) | monitor parent 선행 정산 변형 |
| 224 | `message_handler/provider_dispatch_herdr_busy_late_tests.rs` | `a_front_held_behind_a_background_turn_joins_the_next_self_started_turn_pg` | 72 | O1(중복초과) | background turn 후속 self-started 합류 변형 |
| 225 | `message_handler/provider_dispatch_herdr_busy_late_tests.rs` | `a_verified_clear_waits_for_its_held_attempts_own_unwind_pg` | 161 | O1(중복초과) | verified clear unwind 대기 변형 |
| 226 | `message_handler/provider_dispatch_herdr_busy_running_tests.rs` | `active_herdr_busy_input_rebinds_the_source_after_session_replacement_pg` | 179 | ①회귀 | #8114 세션 교체 후 active busy 입력 source 재바인딩 회귀 |
| 227 | `message_handler/provider_dispatch_herdr_busy_running_tests.rs` | `a_managed_herdr_busy_input_observes_early_once_without_a_late_read_pg` | 84 | O2(내부세목) | early observe 1회·late read 생략 내부 최적화 |
| 228 | `message_handler/provider_dispatch_herdr_busy_running_tests.rs` | `stale_herdr_turn_releases_only_after_the_pinned_turn_closes_pg` | 6 | O1(중복초과) | stale herdr turn pinned close 해제 변형 (#212 중복) |
| 229 | `message_handler/provider_dispatch_herdr_busy_running_tests.rs` | `idle_herdr_turn_releases_before_its_row_goes_stale_pg` | 5 | O1(중복초과) | idle herdr turn 조기 해제 변형 |
| 230 | `message_handler/provider_dispatch_herdr_clear_fence_tests.rs` | `forced_old_original_cannot_bypass_the_clear_fence_pg` | 8 | ②불변식 | clear fence 우회 구 입력 차단 대표 |
| 231 | `message_handler/provider_dispatch_herdr_clear_fence_tests.rs` | `verified_fresh_start_releases_the_fence_and_restart_resumes_the_new_session_pg` | 46 | O1(중복초과) | fresh 검증 후 fence 해제·재개 변형 |
| 232 | `message_handler/provider_dispatch_herdr_clear_fence_tests.rs` | `second_clear_before_fresh_verification_survives_release_and_forces_next_launch_fresh_pg` | 31 | O1(중복초과) | 이중 clear 생존 변형 |
| 233 | `message_handler/provider_dispatch_herdr_clear_fence_tests.rs` | `actual_slash_clear_and_restarted_runtime_produce_fresh_launch_argv_pg` | 47 | ⑤외부계약 | /clear 재기동 시 실제 Claude CLI fresh launch argv 계약 |
| 234 | `message_handler/provider_dispatch_herdr_dead_bound_tests.rs` | `a_dead_bound_wake_watch_start_launches_fresh_and_delivers_once_pg` | 195 | ①회귀 | #8422 12-08 복원 dead Bound wake-watch 새 실행 1회 전달 회귀 |
| 235 | `message_handler/provider_dispatch_herdr_exact_close_tests.rs` | `a_herdr_execution_retired_by_each_host_reboot_resumes_its_renumbered_transcript_pg` | 59 | ①회귀 | #8077 실 tmux exact-close 재부팅 트랜스크립트 재개 회귀 |
| 236 | `message_handler/provider_dispatch_herdr_http_start_tests.rs` | `external_herdr_http_start_executes_once_pg` | 4 | ⑤외부계약 | 외부 HTTP /turn/start 1회 실행 계약 대표 1/2 |
| 237 | `message_handler/provider_dispatch_herdr_http_start_tests.rs` | `external_herdr_http_idle_deliver_executes_once_pg` | 4 | O1(중복초과) | 외부 HTTP idle deliver 변형 |
| 238 | `message_handler/provider_dispatch_herdr_http_start_tests.rs` | `external_herdr_http_refusals_do_not_claim_the_guid_pg` | 78 | ⑤외부계약 | 외부 HTTP 거절 시 idempotency guid 미점유 계약 대표 2/2 |
| 239 | `message_handler/provider_dispatch_herdr_http_start_tests.rs` | `external_herdr_http_machine_waits_for_its_own_turn_pg` | 84 | O1(중복초과) | 외부 HTTP machine turn 대기 변형 |
| 240 | `message_handler/provider_dispatch_herdr_http_start_tests.rs` | `external_herdr_http_person_joins_busy_at_early_and_late_boundaries_pg` | 82 | O1(중복초과) | 외부 HTTP person busy 경계 합류 변형 |
| 241 | `message_handler/provider_dispatch_herdr_http_start_tests.rs` | `external_herdr_http_late_switch_change_retains_the_admitted_original_pg` | 59 | O1(중복초과) | 외부 HTTP late switch 변경 보존 변형 |
| 242 | `message_handler/provider_dispatch_herdr_http_start_tests.rs` | `external_herdr_http_driver_rechecks_idle_after_its_new_reservation_pg` | 88 | O1(중복초과) | 외부 HTTP 예약 후 idle 재점검 변형 |
| 243 | `message_handler/provider_dispatch_herdr_http_start_tests.rs` | `external_herdr_http_execution_gone_without_terminal_settles_once_pg` | 4 | O1(중복초과) | 외부 HTTP terminal 없이 소실 정산 변형 |
| 244 | `message_handler/provider_dispatch_herdr_http_start_tests.rs` | `external_herdr_http_turn_mode_aborted_terminal_settles_without_synthetic_reply_pg` | 56 | O1(중복초과) | 외부 HTTP aborted terminal synthetic reply 방지 변형 |
| 245 | `message_handler/provider_dispatch_herdr_http_start_tests.rs` | `external_herdr_http_machine_unknown_keeps_custody_and_wakes_on_idle_pg` | 104 | O1(중복초과) | 외부 HTTP machine unknown custody 유지 변형 |
| 246 | `message_handler/provider_dispatch_herdr_http_start_tests.rs` | `external_herdr_http_reply_before_and_after_terminal_pg` | 118 | O1(중복초과) | 외부 HTTP terminal 전후 reply 변형 |
| 247 | `message_handler/provider_dispatch_herdr_http_start_tests/thread_ingress_tests.rs` | `persistent_herdr_routine_refuses_conflicting_thread_rows_pg` | 9 | O1(중복초과) | 루틴 충돌 스레드 row 거절 변형 |
| 248 | `message_handler/provider_dispatch_herdr_http_start_tests/thread_ingress_tests.rs` | `external_thread_http_start_and_deliver_use_live_child_pg` | 68 | ⑤외부계약 | 자식 스레드 외부 HTTP /turn/start·/turn/deliver 계약 대표 |
| 249 | `message_handler/provider_dispatch_herdr_http_start_tests/thread_ingress_tests.rs` | `external_thread_http_unavailable_has_no_effect_pg` | 138 | O1(중복초과) | 자식 스레드 unavailable 무부작용 변형 |
| 250 | `message_handler/provider_dispatch_herdr_http_start_tests/thread_ingress_tests.rs` | `external_thread_http_revalidates_herdr_pane_before_first_key_pg` | 52 | O1(중복초과) | 자식 스레드 첫 키 전 pane 재검증 변형 (#186 중복) |
| 251 | `message_handler/provider_dispatch_herdr_internal_start_tests.rs` | `herdr_routine_own_key_refusal_is_visible_in_run_history_pg` | 79 | O2(내부세목) | 루틴 run history 거절 사유 기록 내부 세목 |
| 252 | `message_handler/provider_dispatch_herdr_internal_start_tests.rs` | `e0_herdr_channel_key_routine_withdraws_while_waiting_for_idle_pg` | 125 | O1(중복초과) | 대기 중 withdraw 변형 (#122 중복) |
| 253 | `message_handler/provider_dispatch_herdr_missing_input_tests.rs` | `a_missing_idle_bound_pane_retires_and_a_failed_restart_discards_the_front_pg` | 4 | ②불변식 | 소실 idle pane 은퇴·재시작 실패 안전 폐기 대표 1/2 |
| 254 | `message_handler/provider_dispatch_herdr_missing_input_tests.rs` | `a_confirmed_endpoint_mismatch_discards_the_front_with_one_notice_pg` | 4 | O1(중복초과) | endpoint 불일치 1회 안내 폐기 변형 |
| 255 | `message_handler/provider_dispatch_herdr_missing_input_tests.rs` | `a_busy_registration_failure_keeps_live_input_and_submits_once_on_idle_pg` | 96 | O1(중복초과) | busy 등록 실패 보존·idle 제출 변형 |
| 256 | `message_handler/provider_dispatch_herdr_missing_input_tests.rs` | `an_old_readiness_due_cannot_discard_a_front_reobserving_a_live_pane_pg` | 139 | O1(중복초과) | 구 readiness due 오폐기 방지 변형 |
| 257 | `message_handler/provider_dispatch_herdr_missing_race_tests.rs` | `a_pane_lost_after_early_busy_capture_rejudges_the_idle_front_once_pg` | 4 | O1(중복초과) | early busy capture 후 pane 소실 재판정 경합 1/3 |
| 258 | `message_handler/provider_dispatch_herdr_missing_race_tests.rs` | `an_unknown_snapshot_after_early_busy_capture_does_not_retire_or_discard_pg` | 4 | O1(중복초과) | early busy capture 후 unknown snapshot 보존 경합 2/3 |
| 259 | `message_handler/provider_dispatch_herdr_missing_race_tests.rs` | `a_successor_after_early_busy_capture_is_not_retired_or_discarded_by_the_old_probe_pg` | 4 | O1(중복초과) | early busy capture 후 구 probe의 successor 보호 경합 3/3 |
| 260 | `message_handler/provider_dispatch_herdr_missing_success_tests.rs` | `a_missing_idle_front_launches_a_fresh_execution_and_delivers_once_pg` | 239 | ②불변식 | 소실 idle pane 자동 새 실행·1회 전달 성공 대표 2/2 |
| 261 | `message_handler/provider_dispatch_herdr_reconnect_tests.rs` | `session_strategy_lifecycle_reports_cold_resumes_pg` | 88 | O2(내부세목) | cold resume 진단 리포트 내부 세목 |
| 262 | `message_handler/provider_dispatch_herdr_reconnect_tests.rs` | `missing_o_cursor_starts_fresh_and_delivers_two_turns_without_reposting_pg` | 75 | ②불변식 | O cursor 부재 시 fresh 시작·중복 재게시 방지 대표 1/2 |
| 263 | `message_handler/provider_dispatch_herdr_reconnect_tests.rs` | `t_r1_a_restart_reconnects_a_matched_bound_pane_and_its_next_turn_prompts_once_pg` | 30 | ②불변식 | 재기동 후 일치 Bound pane 재연결·1회 프롬프트 대표 2/2 |
| 264 | `message_handler/provider_dispatch_herdr_tests.rs` | `a_lost_create_reply_is_resolved_by_the_next_turn_which_launches_once_pg` | 42 | ②불변식 | create 응답 유실 후 다음 턴 1회 정리·기동 대표 |
| 265 | `message_handler/provider_dispatch_herdr_tests.rs` | `herdr_dispatch_passes_each_channel_effort_to_claude_launch` | 70 | ⑤외부계약 | 채널별 effort 설정→Claude CLI 실행 인자 전달 계약 |
| 266 | `message_handler/provider_dispatch_idle_compaction_tests.rs` | `a_verified_pane_accepts_one_front_with_an_undecided_compaction_tail_pg` | 107 | ①회귀 | 12-08 복원 idle compaction tail wake 회귀 |
| 267 | `message_handler/provider_dispatch_idle_stash_tests.rs` | `capped_held_head_new_input_and_duplicate_wakes_deliver_fifo_once` | 4 | O1(중복초과) | FIFO 중복 wake 방지 변형 (#153·#190 중복) |
| 268 | `message_handler/provider_dispatch_restart_unrestorable_tests.rs` | `a_restored_reply_with_no_active_turn_delivers_the_original_once_pg` | 6 | ②불변식 | 재시작 후 복원 idle 화면 원문 1회 전달 대표 1/2 |
| 269 | `message_handler/provider_dispatch_restart_unrestorable_tests.rs` | `a_resumed_herdr_turn_stays_idle_and_delivers_the_next_input_once_pg` | 20 | O1(중복초과) | resumed herdr idle 전달 변형 1/7 |
| 270 | `message_handler/provider_dispatch_restart_unrestorable_tests.rs` | `a_resumed_quiet_stop_without_a_live_proof_delivers_once_after_restart_pg` | 12 | O1(중복초과) | quiet stop 재시작 전달 변형 2/7 |
| 271 | `message_handler/provider_dispatch_restart_unrestorable_tests.rs` | `a_restored_photo_post_delivers_the_next_input_once_pg` | 7 | O1(중복초과) | restored photo post 전달 변형 3/7 |
| 272 | `message_handler/provider_dispatch_restart_unrestorable_tests.rs` | `a_live_photo_post_delivers_the_next_input_once_pg` | 12 | O1(중복초과) | live photo post 전달 변형 4/7 |
| 273 | `message_handler/provider_dispatch_restart_unrestorable_tests.rs` | `an_unfinished_tool_before_a_restart_delivers_the_original_once_to_the_idle_pane_pg` | 64 | O1(중복초과) | unfinished tool 재시작 전달 변형 5/7 |
| 274 | `message_handler/provider_dispatch_restart_unrestorable_tests.rs` | `an_idle_pane_with_unresolved_identity_after_restart_is_delivered_once_after_a_terminal_turn_pg` | 6 | O1(중복초과) | unresolved identity terminal-turn 해소 변형 6/7 |
| 275 | `message_handler/provider_dispatch_restart_unrestorable_tests.rs` | `an_idle_pane_whose_identity_never_resolves_is_settled_unsent_at_its_due_pg` | 5 | ②불변식 | 신원 미해소 시 due 만료 안전 정산 대표 2/2 |
| 276 | `message_handler/provider_dispatch_restart_unrestorable_tests.rs` | `a_verified_pane_with_unknown_jsonl_delivers_the_original_once_pg` | 30 | O1(중복초과) | unknown jsonl permission-mode 전달 변형 7/7 |
| 277 | `message_handler/provider_isolation.rs` | `prelaunch_claude_tui_seed_omits_wrapper_output_but_preserves_fifo` | 18 | O2(내부세목) | prelaunch seed wrapper 필터 단위 |
| 278 | `message_handler/provider_isolation.rs` | `codex_tui_prelaunch_without_raw_seed_keeps_the_wrapper_end_offset` | 45 | ①회귀 | #5264 CodexTui wrapper end offset 시드 회귀 |
| 279 | `message_handler/provider_isolation.rs` | `managed_linked_worktree_skips_provider_reisolation_without_session_state` | 79 | O2(내부세목) | linked worktree 재격리 스킵 세목 |
| 280 | `message_handler/provider_isolation.rs` | `thread_inherits_parent_role_workspace_and_memory_scope_by_default` | 55 | ⑤외부계약 | 스레드→부모 role/workspace/memory_scope 상속 계약 |
| 281 | `message_handler/provider_isolation.rs` | `redirect_uses_final_parent_for_inheritance_and_fast_mode_key` | 40 | O2(내부세목) | redirect 최종 부모 해석 세목 |
| 282 | `message_handler/provider_isolation/feature_settings.rs` | `truthful_legacy_thread_setting_reaches_turn` | 24 | O2(내부세목) | legacy 설정 필드 전달 단위 |
| 283 | `message_handler/provider_isolation_host_tests.rs` | `a_runtime_kind_mismatch_recreates_only_what_the_turn_key_admits_pg` | 60 | ③삭제/DB | runtime-kind 불일치 시 turn key 승인 범위 외 세션 삭제 차단 |
| 284 | `message_handler/root_replaced_recovery_tests.rs` | `rr_01_restart_retires_the_proven_old_execution_and_fresh_turn_binds_n2_once_pg` | 198 | ①회귀 | #7788 RootReplaced 구 실행 은퇴 + N2 1회 바인딩 회귀 1/2 |
| 285 | `message_handler/root_replaced_recovery_tests/handoff_launch_tests.rs` | `retired_after_server_restart_first_ingress_submits_original_to_new_execution_once_pg` | 20 | O1(중복초과) | #7788 재시작 첫 유입 변형 |
| 286 | `message_handler/root_replaced_recovery_tests/handoff_launch_tests.rs` | `retired_ended_journal_counts_an_actual_pre_pane_create_failure_pg` | 116 | O1(중복초과) | #7788 pre-pane create 실패 카운트 변형 |
| 287 | `message_handler/root_replaced_recovery_tests/policy_tests.rs` | `rr_policy_reader_observes_rebooted_server_with_old_grant_pg` | 4 | O1(중복초과) | #7788 정책 판독 변형 1/3 |
| 288 | `message_handler/root_replaced_recovery_tests/policy_tests.rs` | `rr_policy_postdated_config_stays_bound_and_never_creates_pg` | 12 | O1(중복초과) | #7788 postdated 설정 변형 2/3 |
| 289 | `message_handler/root_replaced_recovery_tests/policy_tests.rs` | `rr_policy_peer_read_failure_is_not_replaced_by_missing_proof_pg` | 9 | O1(중복초과) | #7788 peer read 실패 변형 3/3 |
| 290 | `message_handler/root_replaced_recovery_tests/preclaim_retry_wait_tests.rs` | `rr_preclaim_held_front_waits_unclaimed_and_is_handed_again_only_at_its_due_pg` | 83 | O1(중복초과) | #8399 preclaim 대기 타이머 변형 (#291 중복) |
| 291 | `message_handler/root_replaced_recovery_tests/preclaim_tests.rs` | `rr_preclaim_first_ingress_before_reader_recovers_and_submits_the_same_q_pg` | 77 | ①회귀 | #7788 S2 복구 전 유입 claim 전 보류→복구 후 1회 제출 회귀 2/2 |
| 292 | `message_handler/root_replaced_recovery_tests/preclaim_tests.rs` | `rr_preclaim_policy_held_keeps_the_unclaimed_front_and_owes_no_screen_notice_pg` | 76 | O1(중복초과) | #7788 preclaim notice 생략 변형 |
| 293 | `message_handler/root_replaced_recovery_tests/preclaim_tests.rs` | `rr_wake_reader_completion_restarts_the_same_held_ingress_through_the_live_drive_pg` | 231 | O1(중복초과) | #7788 reader 완료 live drive wake 변형 |
| 294 | `message_handler/s1_entry_tests.rs` | `s1_real_missing_namespace_reaches_selected_tmux_start_pg` | 295 | ⑥상태차트/E2E | S1 실 tmux 시작 진입 E2E (dl_turn_presence_unix_test_host 등록) |
| 295 | `message_handler/s1_entry_tests.rs` | `s1_fallback_only_and_restored_owner_only_live_hold_real_effects_pg` | 247 | O1(중복초과) | S1 fallback/owner-only 변형 (host 레지스트리 동반 정리 필요) |
| 296 | `message_handler/session_strategy_lifecycle_tests.rs` | `herdr_restart_classifies_reconnect_without_restore_banner` | 41 | O2(내부세목) | reconnect 배너 분류 내부 단위 |
| 297 | `message_handler/session_strategy_lifecycle_tests.rs` | `claude_busy_followup_defers_to_queue_without_readiness_poll` | 33 | ①회귀 | #3208 진행 중 턴 follow-up 즉시 큐 이관 회귀 |
| 298 | `message_handler/session_strategy_lifecycle_tests.rs` | `verified_codex_queued_followup_waits_before_dequeue_with_unknown_permission` | 96 | O1(중복초과) | Codex unknown permission 대기 변형 (#124·#133 중복) |
| 299 | `message_handler/tui_followup.rs` | `busy_retry_restores_dequeued_head_without_reversing_fifo_4795` | 123 | ①회귀 | #4795 busy 재시도 FIFO 역전 방지 회귀 |
| 300 | `message_handler/tui_followup.rs` | `busy_retry_treats_pending_or_active_source_as_already_processing_4797` | 59 | ①회귀 | #4797 이미 처리 중 소스 중복 실행 방지 회귀 |
| 301 | `message_handler/tui_followup/busy_refusal_reply_tests.rs` | `a_refused_input_without_a_placeholder_learns_why_as_a_reply` | 45 | ①회귀 | #7507 자리표시 없는 확정 턴 채널 거절 사유 답장 회귀 |
| 302 | `message_handler/turn_lifecycle.rs` | `text_intake_turn_start_waits_behind_queued_inbound` | 38 | ①회귀 | #5937 텍스트 인테이크 대기열 뒤 순서 진입 회귀 |
| 303 | `message_handler/turn_mark_admission_tests.rs` | `fresh_codex_stop_resumes_the_retained_body` | 10 | ①회귀 | #7154 fresh Codex admission mark 기준선·stop 복원 회귀 |
| 304 | `message_handler/turn_mark_admission_tests.rs` | `fresh_codex_clear_timeout_invalidates_before_transition_wait` | 10 | O1(중복초과) | #7154 clear timeout 무효화 변형 |
| 305 | `message_handler/unverified_thread_resume_tests.rs` | `unverified_thread_cold_resume_starts_fresh` | 94 | ①회귀 | #8372 미검증 스레드 cold resume fresh 시작 회귀 |
| 306 | `message_handler/watchdog.rs` | `contract_symbols_exist` | 23 | O3(심볼검사) | #4268/#4394 컴파일러 심볼 존재 확인만 수행 (동작 검증 없음) |
| 307 | `message_handler/watchdog.rs` | `deferred_paused_watcher_attach_retries_when_tmux_goes_live` | 67 | ①회귀 | #5776 tmux 기동 지연 시 paused watcher 재시도 회귀 1/2 |
| 308 | `message_handler/watchdog.rs` | `message_retry_after_precheck_preserves_handoff_incarnation` | 4 | ①회귀 | #5776 precheck 후 재시도 handoff incarnation 보존 회귀 2/2 |
| 309 | `message_handler/watchdog.rs` | `cold_start_retry_does_not_repause_existing_live_handoff_watcher` | 60 | O1(중복초과) | #5776 3번째 변형 (live handoff 미재정지) |
| 310 | `message_handler/watchdog_host_tests.rs` | `a_withheld_paused_attach_leaves_the_row_registry_and_retries_untouched_pg` | 79 | O1(중복초과) | 보류 paused attach 무부작용 변형 |
| 311 | `message_handler/watchdog_host_tests.rs` | `intake_on_an_o_body_makes_no_legacy_watcher_and_keeps_the_input_pg` | 218 | ②불변식 | O body 인테이크 시 레거시 watcher 중복 생성 차단·입력 보존 대표 |
| 312 | `response_format.rs` | `race_requeue_carries_the_intake_cancel_preservation_decision` | 33 | ②불변식 | race requeue 시 cancel-preservation 결정 보존 대표 |
| 313 | `response_format.rs` | `issue_4310_sak_layer_is_independent_of_memory_backend_state` | 44 | ①회귀 | #4310/#5168 SAK 레이어 메모리 백엔드 독립성 회귀 |
| 314 | `response_format.rs` | `sak_injection_is_a_fallback_for_configs_without_memento_mcp` | 46 | ⑤외부계약 | SAK auto/on/off 설정 파싱·폴백 계약 |
| 315 | `response_format/retry_prompt_context/tests.rs` | `six_requeues_and_restarts_render_one_wip_with_exact_raw_bytes` | 26 | O1(중복초과) | 6회 재큐잉 원문 바이트 단위 변형 (#096 실 PG 회귀와 중복) |
