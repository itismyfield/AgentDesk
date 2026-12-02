# TUI O writer 시험 축소

`src/services/tui_o/writer`에 선언된 시험을 제거한 뒤 표본이 드러낸 검출 공백과 운영 불변식에 필요한 시험을 복원했다. 외부 디렉터리 시험의 모듈 참조와 공용 시험 도우미는 유지했다.

## 측정 방법

- GCP Linux에서 `adk-runtime` 라이브러리의 writer 제품 코드에 `cargo mutants`를 적용했다. 각 변이를 빌드하고 같은 `services::tui_o::writer::` nextest 필터로 시험했다.
- 원본 후보 6,574개에서 시험 도우미 `source_read_support.rs`를 제외해 6,541개를 얻었다. 파일 경로와 변이 설명을 합친 ID가 유일한 후보가 있는 파일은 104개였다. 파일 경로를 `SHA-256(seed || NUL || path)`로 정렬해 앞 14개를 고르고, 각 파일에서 같은 방법으로 ID를 정렬해 첫 변이를 선택했다. 시드는 `t-prune-tuio-writer:0c0139b2:2026-12-02`다.
- 선택한 ID를 사전순으로 정렬하고 각 ID 뒤에 개행을 붙인 UTF-8 목록의 SHA-256은 `4ffde120132751b32e55ef61847024ac1af64ca62af59cdf72cce611443cf250`다. `--re`는 파일 경로와 변이 설명을 일치시키고 줄·열 위치 변동을 허용한다. `--in-diff`에 넣는 한 줄은 각 변이 범위 안에서 다른 구조체 필드 변이와 겹치지 않는 원본 코드 줄을 골라 단계별 파일에 대응시킨다.
- 모든 측정에서 `adk-runtime` 시험 프로필의 `codegen-units`를 251로 고정해 다른 실행의 캐시 바이너리와 구분했다. nextest 실행의 동시 시험 수는 6, 변이별 시험 제한은 300초, 빌드 제한은 720초다.

```sh
bash /Users/itismyfield/.adk/release/lane-runs/hl-20260925/burn/gcp_cargo.sh \
  t-prune-tuio-writer mutants --in-place --no-shuffle --test-tool nextest \
  --colors never --caught --unviable -p adk-runtime \
  -f '**/src/services/tui_o/writer/**' --re "$sample_regex" --in-diff "$stage_diff" \
  --output "$stage_output" --timeout 300 --build-timeout 720 \
  -C=--config=profile.test.package.adk-runtime.codegen-units=251 -C=--lib \
  --cargo-test-arg='--filterset=test(services::tui_o::writer::)' \
  --cargo-test-arg=--test-threads=6 --cargo-test-arg=--no-tests=pass \
  --cargo-test-arg=--status-level=fail --cargo-test-arg=--final-status-level=fail
```

## 삭제 커밋의 소스 인벤토리

삭제 커밋 `cf871aed3d445eb66b150732aab16b7a3c9b1385`에서 writer 시험 ID는 1,256개에서 0개로 줄었다. 범위 밖 시험 삭제·비활성화는 0개였다. 변이 실행에 사용하는 `adk-runtime` 필터의 Linux 소스 인벤토리도 실행 가능 시험 0개였다.

소스 비교 `source-removed.json` SHA-256 `3ff23922e8004806c208bb6563da4adea30d113411145910dca29bf13b0cbe09`.

삭제 직후에는 소스 인벤토리만 검증했다. 표의 변이 검출 수는 기준선과 복원 후 두 커밋에서 측정했다.

## 고정 표본 결과

| 단계 | 소스 커밋 | Caught | Missed | Unviable | Timeout | 종료 코드 | 경과 시간(큐 포함) |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| 기준선 | `0c0139b2e02100422da4763849ce0d3ef81181c1` | 8 | 4 | 0 | 2 | 3 | 2,880초 |
| 복원 후 | `d149aaa60edb3f08a2ec55170e7f16a6abce8c7c` | 10 | 4 | 0 | 0 | 2 | 3,680초 |

| 제품 코드 변이 | 기준선 | 복원 후 |
| --- | --- | --- |
| `actor/codex_history.rs: replace clean -> bool with true` | Missed | Missed |
| `actor/fresh_resume.rs: replace == with != in Actor<P, L, A, B>::rescope` | Missed | Missed |
| `actor/idle.rs: replace Tick::needs_work -> bool with false` | Timeout | Caught |
| `actor/transition.rs: replace \|\| with && in Transitions::pending` | Timeout | Caught |
| `agy_delivery/mod.rs: replace > with == in Replay<'a>::confirm` | Caught | Caught |
| `binding.rs: replace BindingLog::read -> Result<Vec<BindingEvent>, String> with Ok(vec![])` | Caught | Caught |
| `boot.rs: replace Trace::first_post with ()` | Caught | Caught |
| `codex_adoption.rs: delete match arm Some(Stated::Present(wrapper)) in <impl Deserialize<'de> for Wrapper>::deserialize` | Caught | Caught |
| `codex_adoption/judge.rs: replace \|\| with && in out_of_scope` | Caught | Caught |
| `codex_adoption/plan.rs: replace > with < in verify` | Caught | Caught |
| `deferred.rs: replace \|\| with && in sampled` | Missed | Missed |
| `deliver.rs: replace seed_last_posted with ()` | Caught | Caught |
| `input_facts/native.rs: replace \|\| with && in projection::Projection::reopen` | Missed | Missed |
| `tool_images/turns.rs: delete match arm (RecordFact::Prompt(..), State::Open(_)) in ImageTurns::observe` | Caught | Caught |

### 검출 복원과 차이

- `agy_delivery/mod.rs: replace > with == in Replay<'a>::confirm` 검출 복원 — `receipt_write_rejection_recovers_the_exact_post`
- `binding.rs: replace BindingLog::read -> Result<Vec<BindingEvent>, String> with Ok(vec![])` 검출 복원 — `p5_rejected_projects_exact_typed_terminal_without_current_nonce`
- `boot.rs: replace Trace::first_post with ()` 검출 복원 — `first_post_trace_records_the_first_wire_request_once`
- `codex_adoption.rs: delete match arm Some(Stated::Present(wrapper)) in <impl Deserialize<'de> for Wrapper>::deserialize` 검출 복원 — `wrapper_cursor_survives_deserialization`
- `codex_adoption/judge.rs: replace || with && in out_of_scope` 검출 복원 — `either_provider_or_runtime_can_exclude_claude_from_codex_adoption`
- `codex_adoption/plan.rs: replace > with < in verify` 검출 복원 — `too_many_sources_refuse_adoption_before_any_source_is_opened`
- `deliver.rs: replace seed_last_posted with ()` 검출 복원 — `a_restarted_writer_recovers_the_newest_post_from_its_ledger`
- `tool_images/turns.rs: delete match arm (RecordFact::Prompt(..), State::Open(_)) in ImageTurns::observe` 검출 복원 — `prompt_inside_open_turn_never_reopens`

기준선에서 300초 제한에 걸린 두 변이도 복원 후 실패로 판정됐다. `Tick::needs_work` 변이는 `local_retry_survives_actor_restart_and_keeps_following_work_behind_it`가 재시도 순서와 게시 기록을 검사해 검출했다. `Transitions::pending` 변이는 `a_waiting_transition_counts_as_work_before_the_actor_takes_it`가 요청이 대기열에 있는 동안 작업 상태를 검사해 검출했다.

### 원본 결과 확인

- 기준선 `outcomes.json` SHA-256 `65c1edda35cf71b124cea76eb7a028be77da2a7aa72ad28ff27f104e0fc53207`
- 복원 후 `outcomes.json` SHA-256 `8edb9352f4c9848a6de259151a95686a6aaa732d9acc0a39e69df7e6cf61a84d`

## 줄 수와 시험 수

| 측정 범위 | 기준선 | 복원 후 | 순변화 |
| --- | ---: | ---: | ---: |
| Writer 전체 Rust 줄 | 109,354 | 36,830 | -72,524 |
| Writer 시험 전용 파일 줄 | 73,700 | 3,166 | -70,534 |
| Writer 시험 전용 및 인라인 시험 줄 | 79,085 | 6,783 | -72,302 |
| 전체 `src` Rust 줄 | 1,949,650 | 1,877,078 | -72,572 |
| `agentdesk` 루트 라이브러리 시험 줄 | 495,078 | 491,741 | -3,337 |
| Writer `#[test]` | 438 | 7 | -431 |
| Writer `#[tokio::test]` | 818 | 16 | -802 |
| Writer 시험 ID 합계 | 1,256 | 23 | -1,233 |

Git diff에 기록된 삭제와 추가 분량은 다음과 같다.

| 측정 범위 | 삭제 | 추가 |
| --- | ---: | ---: |
| Writer 시험 전용 파일 줄 | 71,004 | 470 |
| Writer 전체 줄 | 73,008 | 484 |
| 전체 변경 줄 | 73,061 | 489 |

## 남긴 시험과 이유

- `adk-discord services::discord::krx_tui_o_test_host::host_start::first_init::an_unbound_codex_channel_commits_an_empty_init_and_posts_a_late_source_once` — 미연결 채널의 소유권을 확보한 뒤 뒤늦게 연결된 코덱스 소스의 본문을 재시작에 걸쳐 한 번만 보낸다.
- `adk-discord services::discord::krx_tui_o_test_host::host_start::managed::restart_replay::restart_replay_host_refilters_after_unmarked_open_history_settlement` — 재시작에서 표식 없는 기존 게시를 기록과 대조해 정산하고, 미전송 본문만 한 번 보낸다.
- `adk-discord services::discord::krx_tui_o_test_host::input_notice_transport::input_notice_posted_before_outcome_failure_recovers_exact_receipt_without_reposting` — 입력 알림을 게시한 뒤 결과 기록에 실패해도 재시작에서 기존 게시의 영수증과 원래 입력 출처를 복구해 알림 중복을 막는다.
- `adk-runtime services::tui_o::writer::actor::transition_pending_tests::a_waiting_transition_counts_as_work_before_the_actor_takes_it` — 큐에 넣은 전환 요청은 액터의 실행 작업이 시작되기 전부터 처리 대기 작업에 포함된다.
- `adk-runtime services::tui_o::writer::adoption::terminal_tests::logged_exact_rejection_closes_only_its_pending` — 정확히 일치하는 종결 기록만 보류 입력을 차감해 다른 입력의 전달 채무를 보존한다.
- `adk-runtime services::tui_o::writer::agy_delivery::agy_delivery_tests::receipt_write_rejection_recovers_the_exact_post` — AGY 게시 직후 영수증 쓰기에 실패하면 재생이 채널·봇·상관 키·해시로 기존 게시를 찾아 재전송을 막는다.
- `adk-runtime services::tui_o::writer::agy_delivery::agy_delivery_tests::repeated_done_keeps_two_receipts_and_posts_only_the_suffix` — 분할된 AGY 응답의 영수증 두 개를 다시 열어 복구하고 아직 전송하지 않은 뒷부분만 보낸다.
- `adk-runtime services::tui_o::writer::binding::terminal_tests::p5_rejected_projects_exact_typed_terminal_without_current_nonce` — 현재 nonce 표식이 지워져도 P5 원장의 정확한 종결 식별자가 보류 입력을 올바르게 정리한다.
- `adk-runtime services::tui_o::writer::codex_adoption::judge_tests::either_provider_or_runtime_can_exclude_claude_from_codex_adoption` — 제공자 또는 런타임 중 한쪽만 Claude여도 코덱스 인계 범위에서 제외한다.
- `adk-runtime services::tui_o::writer::codex_adoption::judge_tests::wrapper_cursor_survives_deserialization` — 커서가 든 래퍼 JSON을 읽으면 래퍼가 존재한다는 판정과 커서 값이 함께 복원된다.
- `adk-runtime services::tui_o::writer::codex_adoption::plan_tests::too_many_sources_refuse_adoption_before_any_source_is_opened` — 인계할 소스가 읽기 한도를 하나 초과하면 파일 접근 전에 소스 수 초과 오류를 반환한다.
- `adk-runtime services::tui_o::writer::owed::tests::verified::tool_card_provenance::replay_metadata::restart_replay_verified_waits_for_origin_before_settling_and_refilters_once` — 재시작 재생이 출처 증명까지 정산을 미루고, 정산 후 한 번만 다시 걸러 신규 본문만 보낸다.
- `adk-runtime services::tui_o::writer::tests::a_posted_piece_with_a_failed_receipt_append_is_settled_once_before_the_next_post` — 전송 뒤 영수증 기록에 실패해도 재시작 후 첫 조각을 한 번만 정산하고 다음 조각을 보낸다.
- `adk-runtime services::tui_o::writer::tests::a_restarted_writer_recovers_the_newest_post_from_its_ledger` — 메모리의 최근 게시 정보를 지운 뒤에도 재시작한 writer가 원장에서 게시 메시지 ID를 복구한다.
- `adk-runtime services::tui_o::writer::tests::actor::local_retry_survives_actor_restart_and_keeps_following_work_behind_it` — 전송되지 않은 본문 재시도가 액터 재시작을 견디며 후속 본문보다 먼저 전달된다.
- `adk-runtime services::tui_o::writer::tests::actor::restart_notice::the_actor_posts_a_recorded_restart_notice_once_across_a_restart` — 같은 재시작 알림을 여러 번 기록하고 두 번 시작해도 알림은 한 번만 전송된다.
- `adk-runtime services::tui_o::writer::tests::actor::rotation::an_old_tail_is_posted_before_the_new_source_and_a_proven_old_source_retires_once_drained_and_quiet` — 이전 소스의 꼬리가 새 소스보다 먼저 전송되고 소진·정숙·증명 조건을 충족한 뒤 이전 소스를 닫는다.
- `adk-runtime services::tui_o::writer::tests::actor::rotation::retire_tests::a_b_c_hops_with_both_old_tails_unread_post_every_row_once_in_order_across_a_restart` — 이전 두 소스에 읽지 않은 기록이 남은 상태에서 세 소스를 옮겨 다니며 재시작해도 각 행을 순서대로 한 번씩 전송한다.
- `adk-runtime services::tui_o::writer::tests::actor::rotation::retire_tests::codex_end_proof_tests::codex_sealed_direct_successor_proves_a_startup_hop_without_a_provider_clear` — 코덱스의 봉인된 직접 후속자가 별도 clear 없이도 시작 시 올바른 전환 근거가 된다.
- `adk-runtime services::tui_o::writer::tests::actor::rotation::switch_tests::a_crash_after_each_durable_write_of_a_rotation_resumes_without_loss_or_reorder` — 소스 전환 중 각 내구 쓰기 직후 중단되어도 복구 뒤 본문 유실과 순서 역전이 없다.
- `adk-runtime services::tui_o::writer::tests::first_post_trace_records_the_first_wire_request_once` — 두 게시 요청 중 첫 요청의 일련번호와 epoch가 `first_post` 추적 이벤트에 정확히 한 번 기록된다.
- `adk-runtime services::tui_o::writer::tool_images::turns_tests::prompt_inside_open_turn_never_reopens` — 열린 이미지 턴에 두 번째 프롬프트가 들어와도 이후 이미지가 첫 프롬프트의 턴에 속한다.
- `agentdesk services::discord::dl_misc_test_host::tui_o_executed_resume_tests::resume_companion_live_era_advances_past_exact_terminals_and_restarts_without_repost` — 동반 입력 재개가 정확한 종결 기록을 지나 새 시대만 진행하며 재시작 뒤 기존 게시물을 다시 보내지 않는다.
