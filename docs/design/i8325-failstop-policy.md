# #8325 / #8962: 정지·격리·재시도 결정표

<!-- doc-path-refs: removed src/services/discord/outbound/o_delivery_manifest.rs -->
<!-- doc-path-refs: removed src/services/discord/recovery_engine/crash_resume_guard.rs -->
<!-- doc-path-refs: removed src/services/discord/recovery_engine/herdr_before_start_restart.rs -->
<!-- doc-path-refs: removed src/services/discord/recovery_engine/herdr_row_end.rs -->
<!-- doc-path-refs: removed src/services/discord/recovery_engine/restore_inflight.rs -->
<!-- doc-path-refs: removed src/services/discord/recovery_engine/restore_inflight/replay_hold.rs -->
<!-- doc-path-refs: removed src/services/discord/recovery_engine/restore_inflight/runtime_kind_skip.rs -->
<!-- doc-path-refs: removed src/services/discord/recovery_engine/restore_persist_outcome.rs -->
<!-- doc-path-refs: removed src/services/discord/recovery_engine/routing_orphan.rs -->
<!-- doc-path-refs: removed src/services/discord/startup_reclaim.rs -->
<!-- doc-path-refs: removed src/services/discord/turn_finalizer/guarded_finish_residue.rs -->

## 판정 계약

출력 writer·알람, 입력 인수·보류·임대, 재시작·감시·Herdr 종료에서 영구 보류로 이어지는 판정을 대상으로 했다. 정상 인증 거절, 사용자 정지·종료, 정상 standby, 실행 중·모달·작성 중이라는 양성 증거는 장애가 아니다. 읽기 함수는 결과만 만들고 그 결과로 인수를 막는 호출부가 경보를 책임진다.

- **(a) Halt:** 게시·입력·종료 권위를 증명할 수 없다. 해당 동작을 막고 경보를 남긴다. 원문과 현재 소유권, 적용 여부가 불명인 키·POST는 완료로 바꾸거나 버리지 않는다.
- **(b) SkipAndWarn:** 비본문, 정확히 입력되지 않은 항목, 또는 다른 권위에 대체된 복사본임을 입증할 수 있다. 해당 항목만 제외하고 경보를 남긴다. 이미 정해진 채널의 레코드 검증 오류는 그 채널 custody만 격리한다.
- **(c) RetryWithCap:** 일시 오류를 동일 대상으로 재시도할 수 있다. 횟수·경과 시간 비교를 공통 정책에 맡긴다. 상한에 닿으면 경보와 함께 자동 재시도를 중단한다. 시간만으로 완료·권한·죽음을 추정하지 않는다.

판정의 공통 함수는 `crates/adk-failure-policy/src/lib.rs:35` `resolve`다. Halt·Skip·상한 도달 시 경보 콜백을 동기 호출한다. 호출부가 원자성, 접근 권위, 증거와 전달 범위를 책임진다. 게시 불가·PG 알림 큐 장애에도 구조화 로그가 남는다. writer 중단은 health에도 남고, 입증된 비본문 제외는 경보를 남기되 정상 채널을 degraded로 바꾸지 않는다. 운영에서 무경보 정지 채널 0건이라는 실측 결과가 아니다.

## 현행 대조 방법(2026-12-26, #9307)

기존 34행(출력 O, 입력 I, 부팅 B)과 #8516에서 넘어온 7항목(M)을 `31658ab936`의 코드와 한 행씩 대조하고, 표에 없던 정지 원인 14개(E)를 더했다. E14는 처음 대조할 때 빠뜨렸다가 #9307 리뷰에서 찾은 것이고, 이 행만 제품 코드를 함께 고쳤다. 코드·호출자·시험 이름을 읽은 정적 대조다. 시험은 있다는 것만 확인했고 이 작업에서 실행하지 않았다. 운영 로그도 다시 재지 않았다.

| 판정 | 뜻 |
|---|---|
| 삭제 | 정지를 만들던 코드가 없어졌다. 수리의 근거로 쓰지 않는다. |
| 호출 소멸 | 코드 일부는 남았지만 정지를 만들지 않는다. |
| 허용 보류 | 권위를 증명하지 못해 일부러 기다린다. 알림이 있고 해제 조건이 정해져 있다. |
| 수리 | 알림이 있고, 자동 해제나 상한이 있으며, 현행 시험이 있다. |
| 미수리 | 알림이 빠지거나 문서의 계약과 코드가 어긋난 것을 코드로 확인했다. |
| 미확인 | 알림·해제·시험 가운데 근거를 찾지 못한 것이 있다. 미수리 0건으로 세지 않는다. |

한 행에 여러 지점이 있으면 가장 나쁜 판정을 적는다. 알림 칸의 **L**은 WARN 이상 운영 로그, **H**는 health 사유, **U**는 Discord 통지다. writer 경보의 U는 `tui_o.alert_channel_id`가 있으면 그 채널로, 없으면 출력을 멈추는 사유에 한해 해당 채널로 간다(`src/services/tui_o/alarm.rs:252` `stalls_output`).

| 묶음 | 행 | 삭제 | 호출 소멸 | 허용 보류 | 수리 | 미수리 | 미확인 |
|---|---|---|---|---|---|---|---|
| 출력 O | 13 | 0 | 0 | 6 | 3 | 3 | 1 |
| 입력 I | 11 | 2 | 0 | 3 | 5 | 0 | 1 |
| 부팅 B | 10 | 5 | 1 | 1 | 2 | 0 | 1 |
| #8516 M | 7 | 3 | 0 | 1 | 3 | 0 | 0 |
| 추가 E | 14 | 0 | 0 | 6 | 3 | 0 | 5 |
| 합계 | 55 | 10 | 1 | 17 | 16 | 3 | 8 |

## 출력 및 알람

| 번호 | 판정 | 현행 위치 | 계기 → 멈추는 범위 | 알림 | 해제 · 최대 대기 | 시험 | 관측(12-17) |
|---|---|---|---|---|---|---|---|
| O1 (a) | 허용 보류 | `src/services/tui_o/writer/pieces.rs:509` `derive_parsed` · `src/services/tui_o/shadow/identity.rs:113` `claude_blocks` · `src/services/tui_o/writer/deliver.rs:454` `stop_with` | 완결된 행의 JSON 손상, 미지 스키마·본문, ID 불명 블록 → 그 채널 게시(SchemaBlocked) | L·H·U | 해석기나 원본을 고친 뒤 host 재시작. 자동 재기동 0회, 상한 없음. 순서·중복 키를 추측하지 않는다. | `src/services/tui_o/writer/actor_tests.rs:500` `unplaced_resume_chrome_alarms_without_stopping_but_a_body_still_halts` · `src/services/tui_o/writer/park_alias_tests.rs:307` `schema_blocked_quarantine_does_not_emit_a_second_halted_alarm` | 0건 |
| O2 (b) | 수리 | `src/services/tui_o/shadow/identity.rs:113` `claude_blocks` | 비본문임이 입증된 재개 크롬 → 그 행만 제외, 채널은 계속. 본문 위치가 불명이면 O1 | L | 기다리지 않음 | O1의 첫 시험 · `src/services/tui_o/alarm.rs:889` `skipped_resume_chrome_is_reported_without_degrading_a_running_channel` | 0건 |
| O3 (a) | 허용 보류 | `src/services/tui_o/writer/rotation.rs:162` `record_keys` · `src/services/tui_o/writer/rotation/claude_boundary.rs:120` `boundary_proof`. 옛 셋째 위치 `src/services/discord/outbound/o_delivery_manifest.rs`는 삭제(`1d83bf1291`) | 소스 ID·봉인 증거 부족 → 그 채널에서 새 소스의 본문(BoundaryPending) | L·H·U | 경계 증거가 오면 자동, 또는 운영자가 해소. 상한 없음 | `src/services/tui_o/alarm.rs:717` `a_pending_boundary_without_an_operator_channel_sends_a_local_notice` · `src/services/tui_o/writer/boundary_pending_health_tests.rs:189` `resume_only_raises_a_pending_boundary_for_the_current_source` · `src/services/tui_o/writer/reclaim_tests.rs:462` `an_adopted_resume_holds_its_rows_until_an_operator_resolves` | 문자열 없음 |
| O4 (a) | 허용 보류 | `src/services/tui_o/store/mod.rs:486` `open_channel_withdrawing` · `src/services/tui_o/store/spool.rs:555` `recover_sources` · `src/services/tui_o/writer/host/restart.rs:285` `safe_replay` | 저장 세대·스풀·원장 불일치, 결과를 모르는 POST → 그 채널. 미게시가 입증된 Prepared만 철회 | L·H·U | 원본이나 게시 영수증이 필요. 상한 없음 | `src/services/tui_o/writer/renumber_tests.rs:36` `a_renumbered_source_replaced_shrunk_or_rewritten_still_halts_the_restart` · `src/services/discord/runtime_bootstrap/o_writer_host/tests/owner_execution/missing_halt_tests.rs:1672` `a_deleted_claude_source_with_unknown_post_stays_quarantined_pg` · `src/services/discord/runtime_bootstrap/o_writer_host/tests/owner_execution/boot_input_gateway_tests.rs:1206` `writer_boot_startup_custody_refuses_damaged_store_pg` | 0건 |
| O5 (a) | 허용 보류 | `src/services/tui_o/writer/deliver.rs:454` `stop_with` · `src/services/tui_o/writer/host/restart.rs:228` `await_clear` · `src/services/tui_o/writer/host.rs:862` `publish` | 영구 전송 거부, 원장 위반, actor 비정상 종료 → 그 채널. claim은 유지 | L·H·U | 거부는 `/clear`, 나머지는 host 재시작. 상한 없음 | `src/services/tui_o/writer/resume_tests.rs:419` `i9935_failed_clear_append_keeps_the_writer_blocked_until_clear_succeeds` · `src/services/tui_o/writer/host_managed_tests.rs:31` `aborted_writer_reservation_is_terminal_for_intake` | 0건 |
| O6 (a) | **미수리** | `src/services/tui_o/writer/restart_end.rs:760` `refresh`(호출 `src/services/tui_o/writer/actor/publishing.rs:147`) · `src/services/tui_o/writer/actor/notice_work.rs:112` `start_notice_migration` · `src/services/tui_o/writer/input_facts.rs:570` `poll_inner` | 재시작 증거를 읽지 못함 → 그 채널의 새 출력 읽기 전체(G2). 입력 안내 계보 불명 → 그 채널 재개 | 재시작 증거: 채널 번호 없는 L만. 안내 계보: L·H·U | 매 poll 자동 재검사. 상한 없음 | `src/services/tui_o/writer/native_memo_actor_tests.rs:213` `native_offer_recovers_a_seed_after_an_unreadable_restart_end`은 회복과 함께 writer 경보가 **없음**을 단언한다. `src/services/tui_o/writer/actor/notice_activation_tests.rs:270` `an_unreadable_binding_log_holds_the_first_freeze_and_resume_without_halting` | 0건 |
| O7 (a) | 허용 보류 | `src/services/tui_o/writer/rotation/readers.rs:65` `resume_readers` · `src/services/tui_o/writer/rotation/retained_capture.rs:390` `replay_boundary` · `src/services/tui_o/writer/rotation/readers.rs:608` `retire_boot_archive` | 소스 계보·캡처·정산 증거 부재 → 그 reader, 의존하면 그 채널 | L·H·U | 해당 소스의 증거가 오면 자동. 다른 소스가 대신 증명하지 않는다. 상한 없음 | `src/services/tui_o/writer/archive_boot_tests.rs:383` `restored_retired_sources_wait_for_a_proven_growing_prefix_in_both_reader_policies` · `src/services/tui_o/writer/retire_tests.rs:239` `cleanup_retirement_keeps_health_and_notifications_clear_but_missing_undrained_halts` | 0건 |
| O8 (c) | 수리 | `src/services/tui_o/writer/host/recover.rs:84` `recover_boot` · `src/services/tui_o/writer/host/restart.rs:299` `retry_io` · `src/services/tui_o/writer/resume.rs:38` `next_wait` | 일시 저장 실패 → 그 채널 | L·H·U | 30/60/120/240/300초로 5회, 최대 750초. 상한 뒤 claim을 유지하고 host 재시작까지 격리 | `src/services/tui_o/writer/resume_tests.rs:231` `persistent_recovery_io_exhausts_five_safe_retries_and_alarms` · `src/services/tui_o/writer/resume_tests.rs:351` `startup_store_recovery_exhausts_five_retries_without_opening_the_writer` | 0건 |
| O9 (c) | 수리 | `src/services/tui_o/writer/host/restart.rs:177` `retry_missing` · `src/services/tui_o/writer/host/missing.rs:506` `wait_for_evidence` · `src/services/tui_o/writer/resume.rs:53` `with_proof_budget` | 원본 파일 누락 → 그 채널 | 즉시 L·H, 상한에서 U | 새 증거로 자동 재개. 증거 대기와 메타데이터 읽기 각각 900초. 상한 뒤 격리 | `src/services/tui_o/writer/resume_tests.rs:404` `source_proof_wait_exhausts_without_synthesizing_a_proof` · `src/services/tui_o/writer/park_alias_tests.rs:250` `missing_active_source_without_successor_alarms_then_keeps_claim_quarantined` · `src/services/discord/runtime_bootstrap/o_writer_host/tests/owner_execution/missing_halt_tests.rs:1682` `missing_halt_gateway_source_reappears_pg` | 1건 · 12-17 18:25 |
| O10 (a) | 미확인 | `src/services/tui_o/writer/host/fresh_input.rs:5` `initial_fresh_refusal`(호출 `src/services/tui_o/cutover/intake_route/input.rs:214`) | Codex 새 실행의 writer 준비 증거 부재 → 그 입력 | 이 지점은 경보 없음. 입력 보류 경보(I2)에 기댄다 | 다음 증거 wake. 이 지점의 상한 없음 | 보류에서 경보까지 잇는 시험을 찾지 못함. `src/services/turn_host_tests.rs:194` `turn_host_writer_judgement_matches_the_writer_for_any_live_entry`는 판정 일치만 본다 | 0건 |
| O11 (c) | **미수리** | `src/services/tui_o/alarm.rs:296` `raise_at` · `src/services/tui_o/alarm.rs:431` `enqueue_with_retry` | 경보 outbox 오류 → 그 사건의 통지. 큐 재시도 상한은 지켜진다. 정지와 차단은 풀렸다가 다시 멈추면 사건마다 통지되지만, 다른 사유는 빠진다(G1) | 큐 상한: L·H | 최초 포함 12회, 시도당 10초, 간격 최대 30초 | `src/services/tui_o/alarm.rs:596` `alarm_enqueue_exhaustion_preserves_health_and_does_not_claim_delivery` · `src/services/tui_o/alarm.rs:645` `output_stalls_without_an_operator_channel_send_one_local_notice_per_incident` · `src/services/tui_o/alarm.rs:730` `a_recovered_halt_leaves_the_next_isolation_its_own_notice` | 0건 |
| O12 (a) | **미수리** | `src/services/tui_o/writer/restart_end.rs:760` `refresh`. [이전 Codex 제출 커밋](https://github.com/itismyfield/AgentDesk/blob/3ff3cd9e3c346ed1bbde46b285a226433c966f71/src/services/tui_o/writer/actor/codex_submission.rs#L316)과 [이전 새 root 전환](https://github.com/itismyfield/AgentDesk/blob/320e04cd90b307004370cb5cddd3df4fa30ab009/src/services/tui_o/writer/actor/fresh_resume.rs#L85)은 삭제(#9307, #7651) | 재시작 종료 증거가 정산되지 않음 → 그 채널. O6과 같은 원인(G2) | O6과 같음 | O6과 같음 | 정산은 `src/services/tui_o/writer/codex_end_proof_tests.rs:853` `retired_restart_end_replays_across_a_positive_delivery_start`. 경보 시험 없음 | 0건 |
| O13 (a) | 허용 보류 | `src/services/tui_o/writer/renumbered.rs:129` `halt_at` · `src/services/tui_o/writer/historical_hops.rs:17` · `src/services/tui_o/writer/rotation/source_refresh.rs:26` `refresh_binding` · `src/services/tui_o/writer/rotation/scoped.rs:62` `check_scoped_metadata` · `src/services/tui_o/writer/rotation/codex_end.rs:20` · `src/services/tui_o/writer/rotation/codex_fresh.rs:183` · `src/services/tui_o/writer/rotation/clear_end.rs:26` | 원본 변조, 바인딩·커서·경계 불일치 → 그 연결 또는 그 채널 | L·H·U | 같은 실행의 증거를 다시 확인하면 재개, writer가 멈췄으면 host 재시작. 상한 없음 | `src/services/tui_o/writer/source_identity_tests.rs:199` `a_filled_rebind_onto_a_stored_source_whose_bytes_changed_halts_without_attaching` · `src/services/tui_o/writer/codex_end_proof_tests.rs:564` `codex_end_only_and_mismatched_identity_evidence_never_prove_a_hop` · `src/services/tui_o/writer/clear_end_proof_tests.rs:132` `spaced_confirmed_clears_never_exceed_three_readers`. BindingGap 시험 없음 | 4건 · 12-17 18:10 |

사유별 자동 재기동은 `src/services/tui_o/writer/host/restart.rs:26` `serve`에 있다. SchemaBlocked·LedgerViolation·비일시 Halted의 재기동 0회를 바꾸는 일은 #8325의 별도 조각이며 이 표에서는 현재 동작만 적는다. 누락 원본의 상태 전이는 `docs/statecharts/tui-o-writer/WriterMissingHalt.tla`를 따른다.

## 입력 보류와 임대

| 번호 | 판정 | 현행 위치 | 계기 → 멈추는 범위 | 알림 | 해제 · 최대 대기 | 시험 | 관측(12-17) |
|---|---|---|---|---|---|---|---|
| I1 (a) | 미확인 | `src/services/turn_orchestrator/queued_head/v2/commit.rs:154` `alarm_unproved_snapshot` · `src/services/turn_orchestrator/native_settlement/store.rs:334` `resume_publication` · `src/services/turn_orchestrator/native_settlement/store.rs:714` `load_existing` | 디스크가 원본도 후보도 아님 → 그 채널 인수·종료 | 스냅샷 불일치: L. 종료 기록 게시 지연: `src/services/discord/turn_finalizer/active_supply.rs:975` `progress`에서 DEBUG만 | 디렉터리 sync 실패는 다음 작업에서 재확인. 불일치는 수동. 상한 없음 | `src/services/turn_orchestrator/queued_head/v2/owner_tests/conservation_tests.rs:133` `directory_sync_failure_issues_no_permit_and_recovery_requires_sync` · `src/services/turn_orchestrator/native_settlement/settlement_tests.rs:999` `a_corrupt_envelope_is_refused_and_left_in_place` · `src/services/turn_orchestrator/native_settlement/settlement_tests.rs:1260` `an_unconfirmed_rename_is_not_committed_by_a_reopen`. 원본·후보 불일치 경보의 시험은 찾지 못함 | 0건 |
| I2 (a) | 허용 보류 | `src/services/discord/queue_io/input_owner/restart_gate.rs:113` `held` · `src/services/discord/queue_io/input_owner/drive.rs:227` `warn_at` · `src/services/discord/queue_io/input_owner/held_watch.rs:323` `run_watch` | 키 입력 여부 불명, 모달·작업 중이라는 양성 판독, 재시작 진행 중 → 그 채널의 맨 앞 입력. 판독 불명은 E14 | 120초에 L 한 번 | 화면이 준비되면 2초 간격 관측이 앞당기고, 화면이 그대로여도 소유자가 10초 안에 다시 판정한다. 모달·작업 중은 정상 보류라 상한 없음. 재시작 gate는 그 재시작이 끝날 때이고, 키 전 보류 정책이 켜져 있으면 600초 | `src/services/discord/queue_io/input_owner/drive_tests.rs:597` `held_watch_warns_once_and_reports_probe_totals` · `src/services/discord/queue_io/input_owner/effect/codex_herdr_tests.rs:393` `a_codex_modal_is_retried_by_the_drive_on_its_next_wake`. gate의 WARN 시험 없음 | 61건 · 12-17 23:27 |
| I3 (c) | 수리 | `src/services/discord/queue_io/input_owner/drive.rs:635` `settle_due` | 만기 정산 쓰기·메일박스 오류 → 그 채널의 맨 앞 입력 | 상한에서 L | 5초 간격 12회. 새 만기·재시작에서 새 예산 | `src/services/discord/queue_io/input_owner/drive_tests.rs:22` `deadline_settlement_retry_cap_alarms_and_does_not_poison_another_deadline` | 0건 |
| I4 (b) | 수리 | `src/services/turn_orchestrator/queued_head/v2/retained.rs:481` `retain_not_sent` | 키가 나가지 않은 영구 거부 → 그 입력만 | L·U(입력 안내) | 기다리지 않음. 다음 입력 진행 | `src/services/discord/queue_io/input_owner/notice_tests.rs:57` `owed_notices_post_once_by_kind_and_a_local_submit_owes_none_pg` | 0건 |
| I5 (c) | 수리 | `src/services/turn_orchestrator/queued_head/v2/retry_wait.rs:64` `retry_idle_observer` · `src/services/turn_orchestrator/queued_head/v2/retry_wait.rs:139` `enter_retry_wait` · `src/services/turn_orchestrator/queued_head/v2/readiness_hold.rs:412` `retain_host_retry_front` | idle 증거·호스트 준비 대기 → 그 채널의 맨 앞 입력 | 보류 안내 U, 상한에서 보관 안내 | idle 2회, 호스트 5회(같은 실행이 300초를 소진하면 한 번 더), 준비 보류 600초. 상한에서 그 입력만 보관하고 다음 입력 진행 | `src/services/turn_orchestrator/queued_head/v2/retry_wait_tests.rs:109` `a_host_retry_cap_survives_restart_and_changed_nonce_without_losing_the_next_input` · `src/services/turn_orchestrator/queued_head/v2/retry_wait_tests.rs:207` `a_pending_unproven_front_gets_one_follow_up_after_a_same_execution_max_delay` · `src/services/turn_orchestrator/queued_head/v2/readiness_hold_tests.rs:266` `a_staged_hold_retains_its_front_at_the_ten_minute_cap` | 0건 |
| I6 (c) | 삭제 | [이전 임대 보류 상한](https://github.com/itismyfield/AgentDesk/blob/f7730305c88e98c3e8879ed352bd9e93346e7056/src/services/discord/queue_io/input_owner/hold_bound.rs#L24-L27) (#8705) | — | — | — | [삭제된 시험](https://github.com/itismyfield/AgentDesk/blob/f7730305c88e98c3e8879ed352bd9e93346e7056/src/services/discord/queue_io/input_owner/admission_tests.rs#L1365-L1369) | 0건 |
| I7 (a) | 허용 보류 | `src/services/tui_o/ownership.rs:311` `admit` · `src/services/discord/runtime_bootstrap/gateway_lease/self_fence_marker.rs:48` `missing_pool` · `src/services/discord/runtime_bootstrap/gateway_lease/self_fence_marker.rs:58` `held_by_peer` | 임대 상실·불명 → 그 공급자의 송신 전체 | L | self-fence 뒤 프로세스 재시작. 정상 양도·standby는 제외 | `src/services/discord/runtime_bootstrap/gateway_handback_integration_tests.rs:924` `idle_expired_holder_loses_the_lease_to_a_peer_and_self_fences_pg` · `src/services/discord/runtime_bootstrap/gateway_lease_tests.rs:850` `saturated_pool_still_self_fences_when_a_peer_takes_the_lease_pg`. PG 풀 상실 시험 없음 | 0건 |
| I8 (c) | 수리 | `src/services/discord/runtime_bootstrap/gateway_lease.rs:657` `run_bot_spawn_gateway_lease_keepalive` · `src/services/discord/runtime_bootstrap/gateway_lease.rs:574` `self_fence_gateway` · `src/services/discord/runtime_bootstrap/gateway_lease_expiry.rs:62` | 임대 확인 실패 → 그 공급자의 송신 | 상한에서 L | 120초 안에 다시 획득하면 자동, 넘으면 self-fence. 늦은 증거는 쓰지 않는다 | `src/services/discord/runtime_bootstrap/gateway_lease_tests.rs:1327` `gateway_reacquire_deadline_rejects_stuck_and_late_authority_with_alarm` · `src/services/discord/runtime_bootstrap/gateway_lease_tests.rs:296` `gateway_self_fence_publishes_process_restart_marker` | 첫 실패 3건 · 12-17 12:20 (상한 0건) |
| I9 (a) | 삭제 | `src/services/discord/turn_finalizer/guarded_finish_residue.rs`(`1e0d0c6211`, #7651). `src/services/discord/health/mailbox.rs:62` `purge_idle_channel_mailbox_registry_entry`는 수동 API용이라 보류 지점이 아니다 | — | — | — | — | 문자열 없음 |
| I10 (a) | 허용 보류 | `src/services/discord/runtime_bootstrap/gateway_lease_recovery.rs:112` `try_create_restart_marker` | 인증되지 않은 nonce·재사용·디스크 오류 → 그 전환의 marker 발행 | 호출자의 오류 로그 | 현재 nonce의 새 전환 요청. 기존 권한은 유지 | `src/services/discord/runtime_bootstrap/gateway_lease_recovery_tests.rs:669` `nonce_reuse_is_refused_without_publishing_an_index_only_marker` · `src/services/discord/runtime_bootstrap/gateway_lease_recovery_tests.rs:600` `nonce_free_existing_marker_fails_closed_instead_of_claiming_promotion` | 문자열 없음 |
| I11 (c) | 수리 | `src/services/discord/runtime_bootstrap/gateway_lease_recovery.rs:240` `follow_promotion_handoff_chain` · `src/services/discord/runtime_bootstrap/gateway_lease_recovery.rs:484` `standby_until_fenced` | 전환 확정·취소 증거가 없음 → 그 노드의 승계 전체 | 상한에서 L | 100ms 폴링, 전체 300초. 넘으면 fence를 유지하고 운영 복구 | `src/services/discord/runtime_bootstrap/gateway_lease_recovery_tests.rs:144` `proven_standby_promotion_survives_the_exact_follow_deadline` · `src/services/discord/runtime_bootstrap/gateway_lease_recovery_tests.rs:167` `fenced_standby_promotion_wakes_both_provider_retries_without_acquisition` · `src/services/discord/runtime_bootstrap/gateway_lease_recovery_tests.rs:221` `unresolved_standby_promotion_stops_following_without_clearing_the_marker` | 0건 |

키를 보내기 전 보류의 상한은 `docs/statecharts/input-single-path/PreKeyHoldCap.tla`를 따른다.

## 부팅 및 세션 수명

| 번호 | 판정 | 현행 위치 | 계기 → 멈추는 범위 | 알림 | 해제 · 최대 대기 | 시험 | 관측(12-17) |
|---|---|---|---|---|---|---|---|
| B1 (a) | 허용 보류 | `src/services/discord/recovery_engine/host_reconcile.rs:33` `reconcile_hosted` · `src/services/discord/recovery_engine/herdr_reader.rs:829` `first_input_hold` | 이전 실행·호스트 증거 불명 → 그 채널의 첫 입력 | health 보류 수, 입력 보류 안내(I5) | 재연결 증거로 자동. 입력은 I5의 상한을 따른다 | `src/services/discord/recovery_engine/herdr_reader_missing_tests.rs:97` `an_unreadable_bound_pane_is_kept_by_the_restart_reader_pg` · `src/services/discord/recovery_engine/herdr_reader_missing_tests.rs:92` `a_missing_bound_pane_is_retired_by_the_restart_reader_pg` | 0건 |
| B2 (c) | 수리 | `src/services/discord/runtime_bootstrap/native_input.rs:105` `await_native_boot` | RestoreHeld 반복 → 그 공급자의 부팅 | L·H | 5초 간격, 최대 300초. 상한에서 슬롯 반납, 다음 부팅에서 재시도 | `src/services/discord/runtime_bootstrap/native_input_tests.rs:185` `persistent_restore_hold_exhausts_budget_and_releases_only_its_boot_slot` · `src/services/discord/runtime_bootstrap/native_input_tests.rs:152` `refused_preparation_stops_is_visible_and_gives_up_its_slot` | 33건 · 12-17 08:32 (상한 0건) |
| B3 (c) | 미확인 | `src/services/session_host/herdr/autostart/spawn.rs:89` `ensure_at` · `src/services/session_host/herdr/autostart/spawn.rs:232` `lock_dir`. 옛 종료 전이 lock은 삭제(`16efa725c5`) | Herdr 소켓 lock 경합 → 그 endpoint의 시작 요청 | 서버 준비 경로는 L. 수요 경로의 lock 시간 초과는 진단 상태에만 남고 로그 없음 | 15초 뒤 자기 요청만 끝냄. 새 요청 가능 | `src/services/session_host/herdr/autostart_tests.rs:106` `held_in_process_socket_gate_times_out_without_starting_or_unlocking`은 macOS에서만 컴파일된다 | 0건 |
| B4 (a) | 삭제 | `src/services/discord/recovery_engine/herdr_row_end.rs`와 하위 파일(`16efa725c5`, #8705) | — | — | — | — | 209건 · 12-17 08:54 |
| B5 (b) | 삭제 | 위와 같은 파일, `src/services/discord/recovery_engine/restore_persist_outcome.rs`(`16efa725c5`) | — | — | — | — | 0건 |
| B6 (c) | 수리 | `src/services/discord/recovery_engine/herdr_server_replaced.rs:203` `recovery_failed` | 서버 교체 뒤 확인 실패 → 그 채널의 복구 | L | 연속 5회. 성공 확인이나 재시작에서 초기화 | `src/services/discord/recovery_engine/herdr_server_replaced_tests.rs:154` `herdr_server_replacement_stops_after_five_failures_until_a_success_pg` · `src/services/discord/recovery_engine/herdr_server_replaced_tests.rs:219` `a_fifth_failure_ending_before_the_claim_stops_the_request_pg` | 0건 |
| B7 (a) | 삭제 | `restore_persist_outcome.rs`, `src/services/discord/recovery_engine/routing_orphan.rs`, `src/services/discord/recovery_engine/herdr_before_start_restart.rs`, `src/services/discord/recovery_engine/crash_resume_guard.rs`(`16efa725c5`) | — | — | — | — | 0건 |
| B8 (b) | 삭제 | `src/services/discord/recovery_engine/restore_inflight.rs`, `src/services/discord/recovery_engine/restore_inflight/runtime_kind_skip.rs`(`16efa725c5`) | — | — | — | — | 0건 |
| B9 (a) | 호출 소멸 | `src/services/session_host/resolve.rs`에는 타입 선언만 남았다. 판정은 B1 | — | — | — | — | 문자열 없음 |
| B10 (a) | 삭제 | `src/services/discord/recovery_engine/restore_inflight/replay_hold.rs`, `src/services/discord/startup_reclaim.rs`(`16efa725c5`) | — | — | — | — | 문자열 없음 |

관측 열은 `~/.adk/release/logs`의 dcserver 운영 로그(2026-12-10 10:08 ~ 12-17 23:59 KST)에서 해당 문자열이 나온 줄 수와 마지막 시각이다. **그 뒤의 삭제·수정은 반영되지 않았고 다시 재지 않았다.** (c) 행은 따로 적지 않았으면 상한 도달 문자열 기준이다. `문자열 없음`은 INFO 이상의 고유 문자열이 없다는 뜻이다. writer 경보는 같은 사유를 프로세스마다 한 번만 로그에 남기므로 건수는 발생 횟수의 하한이다.

## #8516에서 넘어온 항목

| 번호 | 판정 | 현행 위치 | 계기 → 멈추는 범위 | 알림 | 해제 · 최대 대기 | 시험 |
|---|---|---|---|---|---|---|
| M1 | 수리 | `src/services/discord/recovery_engine/herdr_server_replaced.rs:203` `recovery_failed`(B6과 같은 지점) | 서버 교체 뒤 복구 오류 → 그 채널 | L | 연속 5회 | `src/services/discord/recovery_engine/herdr_server_replaced_tests.rs:109` `herdr_server_replacement_failure_is_warned_pg` |
| M2 | 삭제 | `restore_inflight.rs`의 실행 형식 건너뛰기(B8) | — | — | — | — |
| M3 | 삭제 | Claude 인계의 재예약 기계(`39a96b35a7`, #9307) | — | — | — | — |
| M4 | 삭제 | 종료 재시도 안내의 큐 등록(같은 커밋) | — | — | — | — |
| M5 | 수리 | `src/services/tui_o/repost/dispatch.rs:308` | 다시 올리기의 거절·제한·시간 초과·철회 → 그 조각 | L. 결과 불명·보류·미전송은 INFO | 그 시도에서 끝남 | `src/services/tui_o/writer/repost_turn_tests.rs:323` `repost_failed_dispatch_outcomes_warn_pg` |
| M6 | 수리 | `src/services/discord/router/message_handler/busy_retry.rs:17` `note_busy_result` | 바쁜 턴의 큐 조회 실패·결과 미전달 → 그 입력의 표시 | L | 기다리지 않음 | `src/services/discord/router/message_handler/intake_turn/race_loss/mailbox_reaction_tests.rs:34` `busy_result_warns_without_claiming_queue_reaction` |
| M7 | 허용 보류 | 📬 표시의 구분 | 정지가 아니라 표시 문제 → 없음 | — | 12-03 결정으로 바꾸지 않음 | 해당 없음 |

## 옛 표에 없던 정지 원인

| 번호 | 판정 | 현행 위치 | 계기 → 멈추는 범위 | 알림 | 해제 · 최대 대기 | 시험 |
|---|---|---|---|---|---|---|
| E1 | 허용 보류 | `src/services/tui_o/writer/deliver.rs:701` PausedNoGateway | 이 노드에 게이트웨이 권한이 없음 → 그 채널 게시 | L·H·U | 권한이 돌아오면 자동, health도 해제. 상한 없음 | `src/services/tui_o/alarm.rs:952` `a_pause_ends_on_gateway_return_while_blocked_and_history_stay` |
| E2 | 허용 보류 | `src/services/tui_o/writer/deliver/prepared.rs:292` Unresolved | POST 결과를 모름 → 그 채널 게시 | L·H·U | 영수증 확인 뒤 host 재시작. 상한 없음 | `src/services/discord/outbound/o_writer_repost_io_tests/owner_tests.rs:133` `owner_repost_real_http_revocation_preserves_unresolved_and_stops_pg` · `src/services/tui_o/alarm.rs:919` `next_confirmed_post_clears_unresolved_but_keeps_history` |
| E3 | 허용 보류 | `src/services/tui_o/writer/rotation/retained_capture.rs:153` SpoolFull | 스풀이 가득 참 → 그 채널의 새 출력 읽기 | L·H·U | 정산된 조각을 치우면 자동. 상한 없음 | `src/services/tui_o/writer/retire_tests.rs:1223` `a_full_single_segment_can_be_collected_to_accept_a_pending_active_batch` · `src/services/tui_o/writer/native_memo_actor_tests.rs:507` `a_full_spool_collects_the_ended_source_so_the_next_answer_posts` |
| E4 | 미확인 | `src/services/tui_o/writer/rotation.rs:503` BindingPending | 바인딩 증거가 60초 넘게 미정 → 그 채널의 다음 소스 | L·H·U | 증거가 오면 자동. 상한 없음 | 경보가 나는 쪽의 시험을 찾지 못함 |
| E5 | 미확인 | `src/services/tui_o/writer/actor.rs:622` RotationStalled | 물러난 소스가 스풀을 막음 → 그 채널 게시 | L·H·U | host 재시작. 상한 없음 | 없음 |
| E6 | 수리 | `src/services/tui_o/writer/actor.rs:400` WaitingTooLong | 게시할 조각이 5분 넘게 대기 → 그 채널. 다른 원인을 덮는 감시 | L·H·U, 사건마다 다시 통지 | 대기열이 비면 자동 해제 | `src/services/tui_o/alarm.rs:1170` `waiting_incidents_repeat_once_recur_and_replay_independently_pg` · `src/services/tui_o/writer/actor/notice_missing_tests.rs:179` `proven_floor_replay_without_a_live_session_closes_and_clears_health` |
| E7 | 미확인 | `src/services/tui_o/channel_policy.rs:411` SelectionMissing | 인계된 채널이 writer 선택에서 빠짐 → 그 채널의 writer | L·H. 통지 없음(발송기 없이 올린다) | 설정을 고치고 재시작. 상한 없음 | 없음 |
| E8 | 미확인 | `src/services/tui_o/channel_policy.rs:413` BindingMissing | 인계된 채널에 바인딩이 없음 → 그 채널의 writer | L·H. 통지 없음(발송기 없이 올린다) | 위와 같음 | 없음 |
| E9 | 미확인 | `src/services/tui_o/writer/agy_delivery/mod.rs:66` `post_held` · `src/services/tui_o/alarm/sink.rs:17` `agy_post` | agy POST의 결과를 모름 → 그 턴의 남은 출력 | L·H. U는 별도 경보 채널이 설정된 때만(G3) | 정확한 영수증이나 부재 증명이 오면 자동. 다시 보내지 않음. 상한 없음 | `src/services/tui_o/writer/agy_delivery/agy_delivery_tests.rs:3295` `recorded_post_alarm_stays_until_exact_evidence_without_any_repost` · `src/services/tui_o/alarm.rs:748` `agy_post_alarm_is_incident_scoped_with_or_without_an_operator_channel` |
| E10 | 수리 | `src/services/claude/herdr_turn/hold_resolve.rs:93` `judge_with` | Herdr에 보낸 입력의 수신 확인 없음 → 그 실행의 입력 | 60초에 L, 15초 뒤 U(보류 안내) | 수신 확인, 또는 안내를 남긴 뒤 해제. 옛 V1 기록의 안내 실패는 로그 없이 유지된다(미확인) | `src/services/claude/herdr_turn/hold_resolve_tests.rs:133` `claude_hold_receipt_expiry_requires_one_retention_notice` · `src/services/claude/herdr_turn/hold_resolve_tests.rs:219` `claude_hold_scan_after_a_releasing_pass_warns_once` |
| E11 | 허용 보류 | `src/services/tui_o/cutover/channel_gate.rs:63` `child_alarm_due` | 스레드의 부모·인계 상태 미확정 → 그 자식 채널만. 부모와 형제는 계속 | 5초 뒤 L·H. 통지 없음 | 부모 정책이 확인되면 자동. 상한 없음 | `src/services/tui_o/channel_policy/children/tests.rs:66` `thread_children_gate_never_hands_an_unresolved_or_undecided_child_to_legacy` · `src/services/tui_o/channel_policy/children/tests.rs:500` `thread_child_refused_first_init_is_held_visibly_and_never_handed_to_legacy` |
| E12 | 허용 보류 | `src/services/tui_o/alarm/sink.rs:95` `provider_conflict` | agy 선택과 옛 pane writer 저장소가 충돌 → 그 채널 | L·H. 통지 없음 | 저장소나 선택을 정리하고 재시작. 상한 없음 | `src/services/tui_o/channel_policy/children/tests.rs:414` `provider_switch_isolates_only_conflicting_writer_store` |
| E13 | 허용 보류 | `src/services/tui_o/channel_policy.rs:428` `foreign_store_alarm` | 담당이 아닌 노드에 미전달 출력이 남음 → 이 노드의 그 채널 | L·H. 통지 없음 | 담당 노드에서 정리. 상한 없음 | E11의 첫 시험이 다른 노드 담당 채널의 health 사유를 단언 |
| E14 | 수리 | `src/services/discord/queue_io/input_owner/drive.rs:296` `run_actor` · `src/services/turn_orchestrator/queued_head/v2/readiness_hold.rs:255` `hold_refused_start` · `src/services/turn_orchestrator/queued_head/v2/readiness_hold.rs:324` `cap_due` | 보류한 입력의 화면·준비 상태를 읽지 못함(`Screen::Unknown`) → 그 채널의 맨 앞 입력 | 120초에 L 한 번. 키 전 보류 정책이 켜져 있으면 30초·2분과 상한에서 U(입력 안내) | 화면 판독은 보류를 만들지도 붙잡지도 않는다. 소유자가 10초 안에 다시 넘겨 판정하고, 보류의 시작과 끝은 소유자의 거절 기록과 만기로 정한다. 정책이 켜져 있으면 600초. 재시작 때 이미 상한을 넘긴 보류는 세션을 처음 판독할 때까지 상한을 미루되, 판독이 없어도 부팅 600초 뒤에는 보관한다 | `src/services/discord/queue_io/input_owner/drive_tests/retry_wait_tests.rs:517` `a_front_behind_an_unreadable_screen_is_handed_on_again` · `src/services/discord/router/message_handler/provider_dispatch/owner_input_tests.rs:178` `a_start_held_behind_a_waiting_writer_is_kept_unsent_at_the_cap` · `src/services/discord/queue_io/input_owner/drive_tests.rs:494` `owner_front_not_delivered_warns_once_through_an_identity_hold` · `src/services/turn_orchestrator/queued_head/v2/readiness_hold_tests.rs:356` `an_overdue_input_outlasts_the_writer_boot_after_a_restart_and_is_delivered` · `src/services/turn_orchestrator/queued_head/v2/readiness_hold_tests.rs:369` `an_overdue_input_whose_start_stays_refused_after_a_restart_is_retained` |

Ambiguous는 기록을 남기고 게시를 계속하므로 정지 원인에서 뺐다.

## 확인된 미수리

- **G1 — 다시 멈춘 채널의 통지 누락(O11).** 정지(`halted`)와 차단(`blocked`)은 고쳤다. `src/services/tui_o/alarm.rs:119` `activate`가 health 사유와 함께 사건 번호를 보관하고, `src/services/tui_o/alarm.rs:155` `clear_halted`가 사유를 지우면 사건도 끝난다. 다음 정지는 새 번호를 받아 프로세스 안의 통지 키와 outbox 중복 제거 키가 모두 달라진다. 남은 것은 세 가지다. 첫째, `writer alarm` WARN은 종류와 채널마다 프로세스에서 한 번만 남는다. 둘째, PausedNoGateway·Unresolved·BoundaryPending은 health가 풀려도 같은 프로세스에서 다시 통지되지 않는다. 셋째, SpoolFull·BindingPending·BindingLogUnavailable은 풀려도 health 사유가 재시작까지 남는다. 기준: 해제된 사유는 health에서 사라지고, 새 사건은 다시 한 번 통지된다. 같은 사건의 반복 통지는 없다.
- **G2 — 재시작 증거를 읽지 못할 때 무경보(O6·O12).** `src/services/tui_o/writer/actor/publishing.rs:147`에서 확인이 실패하면 그 poll의 출력 읽기를 건너뛴다. 남는 것은 채널 번호가 없는 WARN뿐이고 writer 경보, health 사유, 통지, 상한이 없다. 읽지 못한 출력은 밀린 조각으로도 세지 않아 E6도 울리지 않을 수 있다. 기준: 일정 시간 넘게 이어지면 채널을 밝힌 경보와 health가 남고, 증거를 읽으면 함께 풀린다.

## 미확인

| 항목 | 부족한 근거 |
|---|---|
| G3 · E9 agy POST 결과 불명 | 별도 경보 채널이 없으면 U가 없다. 운영 설정값은 확인하지 않았다. 없다면 상한 없는 보류에 U가 빠진 미수리다. |
| O10 새 Codex 실행 보류 | 입력 보류 경보까지 이어지는 시험 |
| I1 종료 기록 게시 지연 | 계속 실패할 때 DEBUG 말고 드러나는 곳, 원본·후보 불일치 경보의 시험 |
| B3 Herdr 시작 lock | 수요 경로의 시간 초과 로그, Linux에서 도는 시험 |
| E4·E5·E7·E8, O13의 BindingGap | 경보가 실제로 나는 시험 |
| I2 재시작 gate, I7 PG 풀 상실, E10의 V1 기록 | 해당 가지의 알림 시험 |

## 누락 건수 전후

| 단위 | 이전 | 이후 | 세는 법 |
|---|---|---|---|
| 원인 | 21 | 0 | 대조한 55행 가운데 옛 문서에 없던 행(M 7, E 14). 이번에 찾은 원인 기준이며 다른 원인이 없다는 증명은 아니다. |
| 시험 | 42 | 5 | 대응 시험이 적히지 않은 행. 이전은 옛 34행 중 21행과 새 21행, 이후는 살아 있는 행 중 O10·E4·E5·E7·E8. 일부 가지만 빠진 행은 미확인 표에 있다. |
| 정지 채널 | 24 | 0 | 무엇이 멈추는지 적히지 않은 행. 이전은 O3·O9·I8과 새 21행. |

## 검증 경계

| 대상 | 시나리오 | 근거 | 이 작업에서 확인하지 않은 것 |
|---|---|---|---|
| Claude | writer 소스 손상 | O1·O4·O9: 경보와 복원 조건, 시험 있음 | 실제 게이트웨이 재현 |
| Codex | 승인창 장기 대기 | I2: 정상 보류로 두고 120초 경보, 준비되면 자동 입력 | 실제 승인창 |
| agy | ACP 영수증 불명 | E9: 증거가 올 때까지 L·H 유지, 재전송 없음 | 운영 통지 설정(G3) |
| 스레드 | 자식만 정지 | E11: 자식만 보류하고 부모·형제는 계속 | 실제 스레드 |

E14를 뺀 나머지 행은 문서만 고쳤다. 그 대조에서는 Rust 빌드·시험·clippy와 상시 E2E는 실행하지 않았고, 시험 결과는 PR의 원격 검증에 맡긴다. 두 노드 전환, 터미널 직접 입력 비추기, Windows, `/model`은 코드가 바뀌지 않아 따로 재현하지 않았다.
