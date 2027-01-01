# #8325 / #8962: 정지·격리·재시도 결정표

<!-- doc-path-refs: removed src/services/discord/outbound/o_delivery_manifest.rs -->
<!-- doc-path-refs: removed src/services/chat/recovery/crash_resume_guard.rs -->
<!-- doc-path-refs: removed src/services/chat/recovery/herdr_before_start_restart.rs -->
<!-- doc-path-refs: removed src/services/chat/recovery/herdr_row_end.rs -->
<!-- doc-path-refs: removed src/services/chat/recovery/restore_inflight.rs -->
<!-- doc-path-refs: removed src/services/chat/recovery/restore_inflight/replay_hold.rs -->
<!-- doc-path-refs: removed src/services/chat/recovery/restore_inflight/runtime_kind_skip.rs -->
<!-- doc-path-refs: removed src/services/chat/recovery/restore_persist_outcome.rs -->
<!-- doc-path-refs: removed src/services/chat/recovery/routing_orphan.rs -->
<!-- doc-path-refs: removed src/services/chat/startup_reclaim.rs -->
<!-- doc-path-refs: removed src/services/chat/finish/guarded_finish_residue.rs -->

## 판정 계약

출력 writer·알람, 입력 인수·보류·임대, 재시작·감시·Herdr 종료에서 영구 보류로 이어지는 판정을 대상으로 했다. 정상 인증 거절, 사용자 정지·종료, 정상 standby, 실행 중·모달·작성 중이라는 양성 증거는 장애가 아니다. 읽기 함수는 결과만 만들고 그 결과로 인수를 막는 호출부가 경보를 책임진다.

- **(a) Halt:** 게시·입력·종료 권위를 증명할 수 없다. 해당 동작을 막고 경보를 남긴다. 원문과 현재 소유권, 적용 여부가 불명인 키·POST는 완료로 바꾸거나 버리지 않는다.
- **(b) SkipAndWarn:** 비본문, 정확히 입력되지 않은 항목, 또는 다른 권위에 대체된 복사본임을 입증할 수 있다. 해당 항목만 제외하고 경보를 남긴다. 이미 정해진 채널의 레코드 검증 오류는 그 채널 custody만 격리한다.
- **(c) RetryWithCap:** 일시 오류를 동일 대상으로 재시도할 수 있다. 횟수·경과 시간 비교를 공통 정책에 맡긴다. 상한에 닿으면 경보와 함께 자동 재시도를 중단한다. 시간만으로 완료·권한·죽음을 추정하지 않는다.

판정의 공통 함수는 `crates/adk-failure-policy/src/lib.rs:35` `resolve`다. Halt·Skip·상한 도달 시 경보 콜백을 동기 호출한다. 호출부가 원자성, 접근 권위, 증거와 전달 범위를 책임진다. 게시 불가·PG 알림 큐 장애에도 구조화 로그가 남는다. writer 중단은 health에도 남고, 입증된 비본문 제외는 경보를 남기되 정상 채널을 degraded로 바꾸지 않는다. 운영에서 무경보 정지 채널 0건이라는 실측 결과가 아니다.

## 현행 대조 방법(2026-12-30, #9307)

기존 34행(O·I·B), #8516의 7행(M), 추가 14행(E)을 유지한다. 12월 26일 대조 이후에는 경보 재발과 게시 재개, 지워지거나 옮겨진 경로를 다시 대조했다. 같은 원인을 가리키는 행이 있어 행 수와 사건 수는 다르다. 아래 시험 이름은 검증 지점을 표시한다. 운영 빈도나 시험 실행 결과를 나타내지 않는다.

| 판정 | 뜻 |
|---|---|
| 삭제 | 정지를 만들던 코드가 없어졌다. 수리의 근거로 쓰지 않는다. |
| 호출 소멸 | 코드 일부는 남았지만 정지를 만들지 않는다. |
| 허용 보류 | 권위를 증명하지 못해 일부러 기다린다. 알림이 있고 해제 조건이 정해져 있다. |
| 수리 | 빠진 경보나 복구 경로를 바로잡았다. 해제 조건과 회귀 시험이 있다. |
| 경보 있음 | 현행 경로가 정지를 경고한다. 표에 경보를 검사하는 시험과 재개 조건을 적었다. |
| 미수리 | 알림이 빠지거나 문서의 계약과 코드가 어긋난 것을 코드로 확인했다. |
| 미확인 | 경보·해제·시험 가운데 근거를 찾지 못한 것이 있다. |

한 행에 여러 지점이 있으면 가장 나쁜 판정을 적는다. 알림 칸의 **L**은 WARN 이상 운영 로그, **H**는 health 사유, **U**는 Discord 통지다. writer는 발송기가 있을 때 별도 경보 채널로 통지한다. 대상이 장애 채널과 같으면 보내지 않는다. `tui_o.alert_channel_id`가 없으면 현재 담당이 출력을 멈추는 사유를 해당 채널에 알린다(`src/services/tui_o/alarm.rs:236` `user_alarm` 및 `src/services/tui_o/alarm.rs:335` `route`). 발송기가 없는 부팅 판정과 별도 경로인 agy POST는 각 행을 따른다. 큐 등록은 도착 증거에서 제외한다.

| 묶음 | 행 | 삭제 | 호출 소멸 | 허용 보류 | 수리 | 경보 있음 | 미수리 | 미확인 |
|---|---|---|---|---|---|---|---|---|
| 출력 O | 13 | 0 | 0 | 6 | 6 | 1 | 0 | 0 |
| 입력 I | 11 | 2 | 0 | 2 | 5 | 2 | 0 | 0 |
| 부팅 B | 10 | 7 | 1 | 1 | 1 | 0 | 0 | 0 |
| #8516 M | 7 | 4 | 0 | 1 | 2 | 0 | 0 | 0 |
| 추가 E | 14 | 0 | 1 | 6 | 4 | 3 | 0 | 0 |
| 합계 | 55 | 13 | 2 | 16 | 18 | 6 | 0 | 0 |

55행에서 미수리·미확인 각 0건은 코드와 대응 시험을 대조한 결과다. 실제로 경보를 받지 못한 채널 수는 아래 방법으로 따로 센다.

## 출력 및 알람

| 번호 | 판정 | 현행 위치 | 계기 → 멈추는 범위 | 알림 | 해제 · 최대 대기 | 시험 | 관측(12-17) |
|---|---|---|---|---|---|---|---|
| O1 (a) | 허용 보류 | `src/services/tui_o/writer/pieces.rs:491` `derive_parsed` · `src/services/tui_o/shadow/identity.rs:96` `claude_blocks` · `src/services/tui_o/writer/deliver.rs:453` `stop_with` | 완결된 행의 JSON 손상, 미지 스키마·본문, ID 불명 블록 → 그 채널 게시(SchemaBlocked) | L·H·U | 해석기나 원본을 고친 뒤 host 재시작. 자동 재기동 0회, 상한 없음. 순서·중복 키를 추측하지 않는다. | `src/services/tui_o/writer/actor_tests.rs:508` `unplaced_resume_chrome_alarms_without_stopping_but_a_body_still_halts` · `src/services/tui_o/writer/park_alias_tests.rs:265` `schema_blocked_quarantine_does_not_emit_a_second_halted_alarm` | 0건 |
| O2 (b) | 수리 | `src/services/tui_o/shadow/identity.rs:96` `claude_blocks` | 비본문임이 입증된 재개 크롬 → 그 행만 제외, 채널은 계속. 본문 위치가 불명이면 O1 | L | 기다리지 않음 | O1의 첫 시험 · `src/services/tui_o/alarm.rs:996` `skipped_resume_chrome_is_reported_without_degrading_a_running_channel` | 0건 |
| O3 (a) | 허용 보류 | `src/services/tui_o/writer/rotation.rs:137` `record_keys` · `src/services/tui_o/writer/rotation/claude_boundary.rs:105` `boundary_proof`. 옛 셋째 위치 `src/services/discord/outbound/o_delivery_manifest.rs`는 삭제(`1d83bf1291`) | 소스 ID·봉인 증거 부족 → 그 채널에서 새 소스의 본문(BoundaryPending) | L·H·U | 경계 증거가 오면 자동, 또는 운영자가 해소. 상한 없음 | `src/services/tui_o/alarm.rs:682` `a_pending_boundary_without_an_operator_channel_sends_a_local_notice` · `src/services/tui_o/writer/boundary_pending_health_tests.rs:189` `resume_only_raises_a_pending_boundary_for_the_current_source` · `src/services/tui_o/writer/reclaim_tests.rs:452` `an_adopted_resume_holds_its_rows_until_an_operator_resolves` | 문자열 없음 |
| O4 (a) | 허용 보류 | `src/services/tui_o/store/mod.rs:452` `open_channel_withdrawing` · `src/services/tui_o/store/spool.rs:521` `recover_sources` · `src/services/tui_o/writer/host/restart.rs:298` `safe_replay` | 저장 세대·스풀·원장 불일치, 결과를 모르는 POST → 그 채널. 미게시가 입증된 Prepared만 철회 | L·H·U | 원본이나 게시 영수증이 필요. 상한 없음 | `src/services/tui_o/writer/renumber_tests.rs:14` `a_renumbered_source_replaced_shrunk_or_rewritten_still_halts_the_restart` · `src/services/discord/answer_host/tests/owner_execution/missing_halt_tests.rs:1422` `a_deleted_claude_source_with_unknown_post_stays_quarantined_pg` · `src/services/discord/answer_host/tests/owner_execution/boot_input_gateway_tests.rs:1101` `writer_boot_startup_custody_refuses_damaged_store_pg` | 0건 |
| O5 (a) | 허용 보류 | `src/services/tui_o/writer/deliver.rs:453` `stop_with` · `src/services/tui_o/writer/host/restart.rs:243` `await_clear` · `src/services/tui_o/writer/host.rs:842` `publish` | 영구 전송 거부, 원장 위반, actor 비정상 종료 → 그 채널. claim은 유지 | L·H·U | 거부는 `/clear`, 나머지는 host 재시작. 상한 없음 | `src/services/tui_o/writer/resume_tests.rs:404` `i9935_failed_clear_append_keeps_the_writer_blocked_until_clear_succeeds` · `src/services/tui_o/writer/host_managed_tests.rs:28` `aborted_writer_reservation_is_terminal_for_intake` | 0건 |
| O6 (a) | 수리 | `src/services/tui_o/writer/actor/publishing.rs:141–165` · `src/services/tui_o/writer/actor/notice_work.rs:101` | 재시작 증거를 읽지 못함 → 그 채널의 새 출력 읽기(G2). 입력 안내 계보 불명 → 그 채널 재개 | L·H·U | 증거를 읽으면 정지 사유를 풀고 진행. 상한 없음 | `src/services/tui_o/writer/native_memo_actor_tests.rs:140` `native_offer_recovers_a_seed_after_an_unreadable_restart_end` · `src/services/tui_o/writer/actor/notice_activation_tests.rs:262` `an_unreadable_binding_log_holds_the_first_freeze_and_resume_without_halting` | 0건 |
| O7 (a) | 허용 보류 | `src/services/tui_o/writer/rotation/readers.rs:62` `resume_readers` · `src/services/tui_o/writer/rotation/retained_capture.rs:394` `replay_boundary` · `src/services/tui_o/writer/rotation/readers.rs:590` `retire_boot_archive` | 소스 계보·캡처·정산 증거 부재 → 그 reader, 의존하면 그 채널 | L·H·U | 해당 소스의 증거가 오면 자동. 다른 소스가 대신 증명하지 않는다. 상한 없음 | `src/services/tui_o/writer/archive_boot_tests.rs:428` `restored_retired_sources_wait_for_a_proven_growing_prefix_in_both_reader_policies` · `src/services/tui_o/writer/retire_tests.rs:233` `cleanup_retirement_keeps_health_and_notifications_clear_but_missing_undrained_halts` | 0건 |
| O8 (c) | 수리 | `src/services/tui_o/writer/host/recover.rs:77` `recover_boot` · `src/services/tui_o/writer/host/restart.rs:321` `retry_io` · `src/services/tui_o/writer/resume.rs:34` `next_wait` | 일시 저장 실패 → 그 채널 | L·H·U | 30/60/120/240/300초로 5회, 최대 750초. 상한 뒤 claim을 유지하고 host 재시작까지 격리 | `src/services/tui_o/writer/resume_tests.rs:217` `persistent_recovery_io_exhausts_five_safe_retries_and_alarms` · `src/services/tui_o/writer/resume_tests.rs:337` `startup_store_recovery_exhausts_five_retries_without_opening_the_writer` | 0건 |
| O9 (c) | 수리 | `src/services/tui_o/writer/host/restart.rs:192` `retry_missing` · `src/services/tui_o/writer/host/missing.rs:502` `wait_for_evidence` · `src/services/tui_o/writer/resume.rs:49` `with_proof_budget` | 원본 파일 누락 → 그 채널 | 즉시 L·H, 상한에서 U | 새 증거로 자동 재개. 증거 대기와 메타데이터 읽기 각각 900초. 상한 뒤 격리 | `src/services/tui_o/writer/resume_tests.rs:389` `source_proof_wait_exhausts_without_synthesizing_a_proof` · `src/services/tui_o/writer/park_alias_tests.rs:210` `missing_active_source_without_successor_alarms_then_keeps_claim_quarantined` · `src/services/discord/answer_host/tests/owner_execution/missing_halt_tests.rs:1432` `missing_halt_gateway_source_reappears_pg` | 1건 · 12-17 18:25 |
| O10 (a) | 허용 보류 | `src/services/turn_host.rs:657` · `src/services/codex/hosted_turn.rs:331` · `src/services/tui_o/writer/host/fresh_input.rs:19` · `src/services/chat/input/start/provider_dispatch/owner_input.rs:254` | Codex 새 실행의 writer 준비 증거 부재 → 그 입력 | 같은 맨 앞 입력이 120초 보류되면 L 한 번. 키 전 보류 정책을 켜면 30초·2분·상한에 U | 준비되면 자동 재개. 소유자가 10초 안에 재판정한다. 정책을 켜면 600초에 미전송으로 보관(E14), 끄면 상한 없음 | `src/services/turn_host_tests.rs:238` `turn_host_writer_judgement_matches_the_writer_for_any_live_entry`는 준비 판정, `src/services/chat/input/start/provider_dispatch/owner_input_tests.rs:175` `a_start_held_behind_a_waiting_writer_is_kept_unsent_at_the_cap`은 Codex 준비 대기 판정과 입력 소유자의 시작 거절·경보·미전송 보관을 검사한다 | 0건 |
| O11 (c) | 수리 | `src/services/tui_o/alarm.rs:335` `route` · `src/services/tui_o/alarm.rs:501` `enqueue_with_retry` | 경보 outbox 오류 → 그 사건의 통지 | L·H. 통지처가 없어도 사건마다 L | 최초 포함 12회, 시도당 10초, 간격 최대 30초 | `src/services/tui_o/alarm.rs:569` `alarm_enqueue_exhaustion_preserves_health_and_does_not_claim_delivery` · `src/services/tui_o/alarm.rs:620` `a_new_gateway_loss_warns_once_even_without_a_notification_sink` · `src/services/tui_o/alarm.rs:1060` `a_pause_ends_on_gateway_return_while_blocked_and_history_stay` | 0건 |
| O12 (a) | 수리 | `src/services/tui_o/writer/restart_end.rs:757` `refresh` | 재시작 종료 증거 미정 → 해당 채널. O6과 같은 G2 | L·H·U | O6과 같음 | 경보와 해제는 O6. 정산은 `src/services/tui_o/writer/codex_end_proof_tests.rs:854` `retired_restart_end_replays_across_a_positive_delivery_start` | 0건 |
| O13 (a) | 경보 있음 | `src/services/tui_o/writer/renumbered.rs:118` `halt_at` · `src/services/tui_o/writer/historical_hops.rs:15` · `src/services/tui_o/writer/rotation.rs:376` BindingGap · `src/services/tui_o/writer/rotation/source_refresh.rs:26` `refresh_binding` · `src/services/tui_o/writer/rotation/scoped.rs:52` `check_scoped_metadata` · `src/services/tui_o/writer/rotation/codex_end.rs:20` · `src/services/tui_o/writer/rotation/clear_end.rs:26` | 원본 변조, 바인딩·커서·경계 불일치 → 그 연결 또는 그 채널 | L·H·U | 같은 실행의 증거를 다시 확인하면 재개, writer가 멈췄으면 host 재시작. 상한 없음 | `src/services/tui_o/writer/source_identity_tests.rs:178` `a_filled_rebind_onto_a_stored_source_whose_bytes_changed_halts_without_attaching` · `src/services/tui_o/writer/codex_end_proof_tests.rs:561` `codex_end_only_and_mismatched_identity_evidence_never_prove_a_hop` · `src/services/tui_o/writer/clear_end_proof_tests.rs:121` `spaced_confirmed_clears_never_exceed_three_readers` · `src/services/tui_o/writer/rotation_tests.rs:53` `a_channel_whose_binding_log_names_no_switched_source_halts_before_capture`(순번 1 다음 3) | 4건 · 12-17 18:10 |

사유별 자동 재기동은 `src/services/tui_o/writer/host/restart.rs:44` `serve`에 있다. SchemaBlocked·LedgerViolation·비일시 Halted의 재기동 0회를 바꾸는 일은 #8325의 별도 조각이며 이 표에서는 현재 동작만 적는다.

## 입력 보류와 임대

| 번호 | 판정 | 현행 위치 | 계기 → 멈추는 범위 | 알림 | 해제 · 최대 대기 | 시험 | 관측(12-17) |
|---|---|---|---|---|---|---|---|
| I1 (a) | 경보 있음 | `src/services/turn_orchestrator/queued_head/v2/commit.rs:149` · `src/services/turn_orchestrator/native_settlement/store.rs:315` `resume_publication` · `src/services/chat/finish/active_supply.rs:1093` `progress` | 저장 증거 미확정 → 그 채널 인수·종료 | 큐 원본·후보 불일치는 ERROR. 종료 기록은 디렉터리 동기화 실패와 이전 파일이 보이는 경우 모두 재개 시 채널·개정 번호별 WARN 한 번 | 같은 파일을 재확인한다. 일치와 동기화가 확인되어야 승인한다. 상한 없음 | `src/services/turn_orchestrator/native_settlement/store.rs:945` `resuming_an_unconfirmed_publication_warns_once_until_recovery` · `src/services/turn_orchestrator/native_settlement/settlement_tests.rs:1370` `an_unconfirmed_rename_is_not_committed_by_a_reopen` · `src/services/turn_orchestrator/queued_head/v2/control_tests.rs:400` `a_reservation_whose_save_was_unconfirmed_returns_to_the_queue`(제3의 파일을 덮어쓰지 않고 ERROR) | 0건 |
| I2 (a) | 허용 보류 | `src/services/chat/queue/input_owner/restart_gate.rs:213` `held` · `src/services/chat/queue/input_owner/drive.rs:258` `warn_at` · `src/services/chat/queue/input_owner/held_watch.rs:327` `run_look` | 키 입력 여부 불명, 모달·작업 중이라는 양성 판독, 재시작 진행 중 → 그 채널의 맨 앞 입력. 판독 불명은 E14 | 맨 앞 입력의 거절이 이어지면 120초에 L 한 번. 키 전 보류 정책을 켜면 E14의 U. 재시작 잠금은 120초 초과 후 조회·해제 시 L | 준비 판독은 2초 간격, 소유자는 10초 이내 재판정. 재시작이 끝나면 잠금을 풀고 소유자를 깨운다. 실행 중·선택 대기는 정상 대기로 경보 시계를 초기화한다. 키 전 보류 상한은 E14 | `src/services/chat/queue/input_owner/drive_tests.rs:744` `held_watch_warns_once_and_reports_probe_totals` · `src/services/chat/queue/input_owner/restart_gate_tests.rs:17` `a_restart_waiter_finishes_when_its_observed_gate_is_replaced` | 61건 · 12-17 23:27 |
| I3 (c) | 수리 | `src/services/chat/queue/input_owner/drive.rs:710` `settle_due` | 만기 정산 쓰기·메일박스 오류 → 그 채널의 맨 앞 입력 | 상한에서 L | 5초 간격 12회. 새 만기·재시작에서 새 예산 | `src/services/chat/queue/input_owner/drive_tests.rs:20` `deadline_settlement_retry_cap_alarms_and_does_not_poison_another_deadline` | 0건 |
| I4 (b) | 수리 | `src/services/turn_orchestrator/queued_head/v2/retained.rs:406` `retain_not_sent` | 키가 나가지 않은 영구 거부 → 그 입력만 | L·U(입력 안내) | 기다리지 않음. 다음 입력 진행 | `src/services/chat/queue/input_owner/notice_tests.rs:57` `owed_notices_post_once_by_kind_and_a_local_submit_owes_none_pg` | 0건 |
| I5 (c) | 수리 | `src/services/turn_orchestrator/queued_head/v2/retry_wait.rs:79` `retry_idle_observer` · `src/services/turn_orchestrator/queued_head/v2/retry_wait.rs:146` `enter_retry_wait` · `src/services/turn_orchestrator/queued_head/v2/readiness_hold.rs:412` `retain_host_retry_front` | idle 증거·호스트 준비 대기 → 그 채널의 맨 앞 입력 | 보류 안내 U, 상한에서 보관 안내 | idle 2회, 호스트 5회(같은 실행이 300초를 소진하면 한 번 더), 준비 보류 600초. 상한에서 그 입력만 보관하고 다음 입력 진행 | `src/services/turn_orchestrator/queued_head/v2/retry_wait_tests.rs:101` `a_host_retry_cap_survives_restart_and_changed_nonce_without_losing_the_next_input` · `src/services/turn_orchestrator/queued_head/v2/retry_wait_tests.rs:198` `a_pending_unproven_front_gets_one_follow_up_after_a_same_execution_max_delay` · `src/services/turn_orchestrator/queued_head/v2/readiness_hold_tests.rs:259` `a_staged_hold_retains_its_front_at_the_ten_minute_cap` | 0건 |
| I6 (c) | 삭제 | [이전 임대 보류 상한](https://github.com/itismyfield/AgentDesk/blob/f7730305c88e98c3e8879ed352bd9e93346e7056/src/services/discord/queue_io/input_owner/hold_bound.rs#L24-L27) (#8705) | — | — | — | [삭제된 시험](https://github.com/itismyfield/AgentDesk/blob/f7730305c88e98c3e8879ed352bd9e93346e7056/src/services/discord/queue_io/input_owner/admission_tests.rs#L1365-L1369) | 0건 |
| I7 (a) | 경보 있음 | `src/services/tui_o/ownership.rs:309` `admit` · `src/services/discord/connect/gateway_lease/self_fence_marker.rs:48` `missing_pool` · `src/services/discord/connect/gateway_lease/self_fence_marker.rs:58` `held_by_peer` | 임대 상실·불명 → 그 공급자의 송신 전체 | 회복 중 풀 부재·다른 소유자 확인·재취득 기한 초과 시 ERROR | 연결 단절 시 송신을 막고 120초 이내 재취득을 시도한다. 회복 중 풀이 없거나 다른 소유자가 확인되거나 기한을 넘기면 스스로 격리하고 재시작한다. 처음부터 풀이 없으면 이 감시를 시작하지 않는다 | `src/services/discord/connect/gateway_handback_integration_tests.rs:710` `idle_expired_holder_loses_the_lease_to_a_peer_and_self_fences_pg` · `src/services/discord/connect/gateway_lease_tests.rs:562` `saturated_pool_still_self_fences_when_a_peer_takes_the_lease_pg`(연결을 끊고 풀 포화·부재를 각각 검사) | 0건 |
| I8 (c) | 수리 | `src/services/discord/connect/gateway_lease.rs:553` `run_bot_spawn_gateway_lease_keepalive` · `src/services/discord/connect/gateway_lease.rs:504` `self_fence_gateway` · `src/services/discord/connect/gateway_lease_expiry.rs:62` | 임대 확인 실패 → 그 공급자의 송신 | 상한에서 L | 120초 안에 다시 획득하면 자동, 넘으면 self-fence. 늦은 증거는 쓰지 않는다 | `src/services/discord/connect/gateway_lease_tests.rs:933` `gateway_reacquire_deadline_rejects_stuck_and_late_authority_with_alarm` | 첫 실패 3건 · 12-17 12:20 (상한 0건) |
| I9 (a) | 삭제 | `src/services/chat/finish/guarded_finish_residue.rs`(`1e0d0c6211`, #7651). `src/services/chat/status/mailbox.rs:97` `purge_idle_channel_mailbox_registry_entry`는 수동 API용이라 보류 지점이 아니다 | — | — | — | — | 문자열 없음 |
| I10 (a) | 허용 보류 | `src/services/discord/connect/gateway_lease_recovery.rs:85` `try_create_restart_marker` | 인증되지 않은 nonce·재사용·디스크 오류 → 그 전환의 marker 발행 | 호출자의 오류 로그 | 현재 nonce의 새 전환 요청. 기존 권한은 유지 | `src/services/discord/connect/gateway_lease_recovery_tests.rs:345` `nonce_charset_gate_refuses_smuggled_newlines_and_builds_no_path` | 문자열 없음 |
| I11 (c) | 수리 | `src/services/discord/connect/gateway_lease_recovery.rs:181` `follow_promotion_handoff_chain` · `src/services/discord/connect/gateway_lease_recovery.rs:428` `standby_until_fenced` | 전환 확정·취소 증거가 없음 → 그 노드의 승계 전체 | 상한에서 L | 100ms 폴링, 전체 300초. 넘으면 fence를 유지하고 운영 복구 | `src/services/discord/connect/gateway_lease_recovery_tests.rs:139` `proven_standby_promotion_survives_the_exact_follow_deadline` · `src/services/discord/connect/gateway_lease_recovery_tests.rs:162` `fenced_standby_promotion_wakes_both_provider_retries_without_acquisition` · `src/services/discord/connect/gateway_lease_recovery_tests.rs:216` `unresolved_standby_promotion_stops_following_without_clearing_the_marker` | 0건 |

## 부팅 및 세션 수명

| 번호 | 판정 | 현행 위치 | 계기 → 멈추는 범위 | 알림 | 해제 · 최대 대기 | 시험 | 관측(12-17) |
|---|---|---|---|---|---|---|---|
| B1 (a) | 허용 보류 | `src/services/chat/recovery/host_reconcile.rs:31` `reconcile_hosted` · `src/services/chat/recovery/session_reader.rs:659` `first_input_hold` | 이전 실행·호스트 증거 불명 → 그 채널의 첫 입력 | health 보류 수, 입력 보류 안내(I5) | 재연결 증거로 자동. 입력은 I5의 상한을 따른다 | `src/services/chat/recovery/session_reader_missing_tests.rs:81` `an_unreadable_bound_pane_is_kept_by_the_restart_reader_pg` · `src/services/chat/recovery/session_reader_missing_tests.rs:76` `a_missing_bound_pane_is_retired_by_the_restart_reader_pg` | 0건 |
| B2 (c) | 수리 | `src/services/chat/input/boot_native.rs:135` `await_native_boot` | RestoreHeld 반복 → 그 공급자의 부팅 | L·H | 5초 간격, 최대 300초. 상한에서 슬롯 반납, 다음 부팅에서 재시도 | `src/services/discord/connect/boot_native_tests.rs:152` `persistent_restore_hold_exhausts_budget_and_releases_only_its_boot_slot` | 33건 · 12-17 08:32 (상한 0건) |
| B3 (c) | 삭제 | 옛 Herdr 시작 잠금과 자동 실행 경로 및 시험 삭제(`7a722fd939`, #11899) | — | — | — | — | 0건 |
| B4 (a) | 삭제 | `src/services/chat/recovery/herdr_row_end.rs`와 하위 파일(`16efa725c5`, #8705) | — | — | — | — | 209건 · 12-17 08:54 |
| B5 (b) | 삭제 | 위와 같은 파일, `src/services/chat/recovery/restore_persist_outcome.rs`(`16efa725c5`) | — | — | — | — | 0건 |
| B6 (c) | 삭제 | 옛 Herdr 서버 교체 전용 복구 경로 및 시험 삭제(`7a722fd939`, #11899) | — | — | — | — | 0건 |
| B7 (a) | 삭제 | `restore_persist_outcome.rs`, `src/services/chat/recovery/routing_orphan.rs`, `src/services/chat/recovery/herdr_before_start_restart.rs`, `src/services/chat/recovery/crash_resume_guard.rs`(`16efa725c5`) | — | — | — | — | 0건 |
| B8 (b) | 삭제 | `src/services/chat/recovery/restore_inflight.rs`, `src/services/chat/recovery/restore_inflight/runtime_kind_skip.rs`(`16efa725c5`) | — | — | — | — | 0건 |
| B9 (a) | 호출 소멸 | 옛 호스트 판정 호출은 사라졌다. 현행 판정은 B1 | — | — | — | — | 문자열 없음 |
| B10 (a) | 삭제 | `src/services/chat/recovery/restore_inflight/replay_hold.rs`, `src/services/chat/startup_reclaim.rs`(`16efa725c5`) | — | — | — | — | 문자열 없음 |

관측 열은 `~/.adk/release/logs`의 dcserver 운영 로그(2026-12-10 10:08 ~ 12-17 23:59 KST)에서 해당 문자열이 나온 줄 수와 마지막 시각이다. **그 뒤의 삭제·수정은 반영되지 않았고 다시 재지 않았다.** (c) 행은 따로 적지 않았으면 상한 도달 문자열 기준이다. `문자열 없음`은 INFO 이상의 고유 문자열이 없다는 뜻이다. 이 관측 기간에는 같은 사유의 writer 경보 로그가 억제됐으므로 건수는 발생 횟수의 하한이다.

## #8516에서 넘어온 항목

| 번호 | 판정 | 현행 위치 | 계기 → 멈추는 범위 | 알림 | 해제 · 최대 대기 | 시험 |
|---|---|---|---|---|---|---|
| M1 | 삭제 | B6과 같은 옛 서버 교체 복구 경로(`7a722fd939`) | — | — | — | — |
| M2 | 삭제 | `restore_inflight.rs`의 실행 형식 건너뛰기(B8) | — | — | — | — |
| M3 | 삭제 | Claude 인계의 재예약 기계(`39a96b35a7`, #9307) | — | — | — | — |
| M4 | 삭제 | 종료 재시도 안내의 큐 등록(같은 커밋) | — | — | — | — |
| M5 | 수리 | `src/services/tui_o/repost/dispatch.rs:268` · `src/services/tui_o/repost/dispatch.rs:296` | 다시 올리기의 거절·제한·시간 초과·철회 → 그 조각 | L. 결과 불명·보류·미전송은 INFO | 그 시도에서 끝남 | `src/services/tui_o/writer/repost_turn_tests.rs:308` `repost_failed_dispatch_outcomes_warn_pg` |
| M6 | 수리 | `src/services/chat/input/start/busy_retry.rs:17` `note_busy_result` | 바쁜 턴의 큐 조회 실패·결과 미전달 → 그 입력의 표시 | L | 기다리지 않음 | `src/services/chat/input/start/intake_turn/race_loss/mailbox_reaction_tests.rs:5` `busy_result_warns_without_claiming_queue_reaction` |
| M7 | 허용 보류 | 📬 표시의 구분 | 정지가 아니라 표시 문제 → 없음 | — | 12-03 결정으로 바꾸지 않음 | 해당 없음 |

## 옛 표에 없던 정지 원인

| 번호 | 판정 | 현행 위치 | 계기 → 멈추는 범위 | 알림 | 해제 · 최대 대기 | 시험 |
|---|---|---|---|---|---|---|
| E1 | 허용 보류 | `src/services/tui_o/writer/deliver.rs:726` PausedNoGateway · `src/services/tui_o/channel_policy.rs:593` `execution_is_remote` | 게시 권한 상실·불명 → 그 채널 게시. 다른 노드로의 인계가 확인되면 옛 담당의 퇴장은 정상 | L·H·U, 정상 인계 제외 | 권한이 돌아오면 자동, health도 해제. 상한 없음 | `src/services/tui_o/alarm.rs:1060` `a_pause_ends_on_gateway_return_while_blocked_and_history_stay` · `src/services/tui_o/alarm.rs:1183` `transferred_writer_does_not_announce_a_stall_but_the_new_owner_can_pg` |
| E2 | 허용 보류 | `src/services/tui_o/writer/deliver/prepared.rs:289` Unresolved | POST 결과를 모름 → 그 채널 게시 | L·H·U | 영수증 확인 뒤 host 재시작. 상한 없음 | `src/services/discord/answer_port/repost_tests/owner_tests.rs:224` `owner_repost_real_http_revocation_preserves_unresolved_and_stops_pg` · `src/services/tui_o/alarm.rs:1026` `next_confirmed_post_clears_unresolved_but_keeps_history` |
| E3 | 허용 보류 | `src/services/tui_o/writer/rotation/retained_capture.rs:153` SpoolFull | 스풀이 가득 참 → 그 채널의 새 출력 읽기 | L·H·U | 정산된 조각을 치우면 자동. 상한 없음 | `src/services/tui_o/writer/retire_tests.rs:1220` `a_full_single_segment_can_be_collected_to_accept_a_pending_active_batch` · `src/services/tui_o/writer/native_memo_actor_tests.rs:394` `a_full_spool_collects_the_ended_source_so_the_next_answer_posts` |
| E4 | 수리 | `src/services/tui_o/writer/rotation.rs:470` `wait_resolution` · `src/services/tui_o/alarm.rs:335` `route` | 바인딩 증거가 60초 넘게 미정 → 그 채널의 다음 소스 | L·H·U. 같은 이벤트를 다시 읽으면 재시작 뒤에도 같은 통지로 처리 | 해결·대체 시 자동 해제. 다음 대기는 별도 사건. 상한 없음 | `src/services/tui_o/alarm.rs:1253` `live_pending_restarts_then_delivers_once_and_announces_the_next_source_pg` |
| E5 | 경보 있음 | `src/services/tui_o/writer/actor.rs:576` RotationStalled · `src/services/tui_o/writer/rotation.rs:734` `stalled` | 회수한 공간이 없고 봉인되지 않은 옛 소스의 처리가 막힌 채 후속 소스를 읽음 → 그 채널 게시 | L·H·U | 원인 해소 후 host 재시작. 자동 재시도 없음 | `src/services/tui_o/writer/retire_tests.rs:550` `a_codex_channel_full_in_mid_sentence_frees_only_settled_ended_sources`(스풀 포화·이전 소스 미봉인·후속 소스가 겹치면 중지, 공간 복구 후 한 번 게시) |
| E6 | 수리 | `src/services/tui_o/writer/actor.rs:365` WaitingTooLong | 게시할 조각이 5분 넘게 대기 → 그 채널. 다른 원인을 덮는 감시 | L·H·U, 사건마다 다시 통지 | 대기열이 비면 자동 해제 | `src/services/tui_o/alarm.rs:1583` `waiting_incidents_repeat_once_recur_and_replay_independently_pg` · `src/services/tui_o/writer/actor/notice_missing_tests.rs:179` `proven_floor_replay_without_a_live_session_closes_and_clears_health` |
| E7 | 호출 소멸 | `src/services/tui_o/channel_policy.rs:200` SelectionMissing · `src/services/tui_o/channel_policy.rs:217` | 선택에서 빠져도 등록된 TUI 종류를 복원하고 그 채널의 writer를 시작 | L·H, 발송기 없음 | 선택 누락 자체로는 게시를 멈추지 않음 | `src/services/tui_o/writer/host_tests.rs:171` `an_unregistered_member_starts_no_writer_and_rebinding_resumes_its_store`의 등록 분기에서 시작과 준비를 검사 |
| E8 | 수리 | `src/services/tui_o/channel_policy.rs:193` · `src/services/tui_o/alarm.rs:365` · `src/services/tui_o/store/spool/collection.rs:112–243` · `src/services/tui_o/store/ledger/exclusions.rs:524` | 등록을 잃은 채널은 저장소를 보존하고 writer를 시작하지 않는다. 정상 인계 기록만으로 미전달 출력이 없다고 볼 수 없다 | 정산 확인 시 집계 INFO. 미전달·확인 불가는 BindingMissing L, 부팅 시 발송기 없음 | 재등록 뒤 재시작. 임의 게시·폐기 없음 | `src/services/tui_o/writer/host_tests.rs:171` `an_unregistered_member_starts_no_writer_and_rebinding_resumes_its_store`(게시 후 상태 기록만 추가되면 무경보, 미전달 시 반복 판정에도 WARN 한 번만 남고 서버 상태 유지, 재등록 시 한 번 게시) · `src/services/tui_o/store/spool.rs:1207` `foreign_store_requires_a_complete_settlement_proof_for_raw_spool`(원본 누락·증가) |
| E9 | 경보 있음 | `src/services/chat/answer/agy/replay.rs:71` `post_held` · `src/services/tui_o/alarm/sink.rs:18` `agy_post` | agy POST의 결과를 모름 → 그 턴의 남은 출력 | L·H와 품질 사건. U는 별도 경보 채널이 설정된 때만(G3) | 정확한 영수증이나 부재 증명이 있어야 재개. 불명인 동안 재게시하지 않음. 상한 없음 | `src/services/chat/answer/agy/agy_delivery_tests.rs:3607` `recorded_post_alarm_stays_until_exact_evidence_without_any_repost` · `src/services/tui_o/alarm.rs:797` `agy_post_alarm_is_incident_scoped_with_or_without_an_operator_channel` · `src/services/tui_o/alarm.rs:1547` `agy_post_notification_does_not_repeat_after_a_router_restart_pg` |
| E10 | 경보 있음 | `src/services/claude/hosted_turn.rs:302` `release_hold` · `src/services/chat/finish/provider_exit.rs:131` | 종료된 실행의 입력 보류 해제 실패 → 해당 실행 | L(`src/services/chat/finish/active_supply.rs:494`, `src/services/chat/finish/active_supply.rs:1265`). DEBUG는 종료 대상이 없는 시작 대기에만 해당 | 보류 증거가 남으면 복구 대상으로 유지한다. 종료 통지는 중복하지 않는다 | `src/services/chat/finish/native_terminal_tests.rs:474` `a_claude_exit_whose_row_the_next_input_replaced_posts_one_notice_pg`(해제 실패와 상위 WARN) |
| E11 | 허용 보류 | `src/services/tui_o/cutover/channel_gate.rs:63` `child_alarm_due` | 스레드의 부모·인계 상태 미확정 → 그 자식 채널만. 부모와 형제는 계속 | 5초 뒤 L·H. 통지 없음 | 부모 정책이 확인되면 자동. 상한 없음 | `src/services/tui_o/channel_policy/children/tests.rs:47` `thread_children_gate_never_hands_an_unresolved_or_undecided_child_to_legacy` · `src/services/tui_o/channel_policy/children/tests.rs:424` `thread_child_refused_first_init_is_held_visibly_and_never_handed_to_legacy` |
| E12 | 허용 보류 | `src/services/tui_o/alarm/sink.rs:118` `provider_conflict` | agy 선택과 옛 pane writer 저장소가 충돌 → 그 채널 | L·H. 통지 없음 | 저장소나 선택을 정리하고 재시작. 상한 없음 | `src/services/tui_o/channel_policy/children/tests.rs:341` `provider_switch_isolates_only_conflicting_writer_store` |
| E13 | 허용 보류 | `src/services/tui_o/channel_policy.rs:225` `foreign_store_alarm` | 담당이 아닌 노드에 미전달 출력이 남음 → 이 노드의 그 채널 | L·H. 통지 없음 | 담당 노드에서 정리. 상한 없음 | E11의 첫 시험이 다른 노드 담당 채널의 health 사유를 단언 |
| E14 | 수리 | `src/services/chat/queue/input_owner/drive.rs:329` `run_actor` · `src/services/turn_orchestrator/queued_head/v2/readiness_hold.rs:225` `hold_refused_start` · `src/services/turn_orchestrator/queued_head/v2/readiness_hold.rs:287` `cap_due` | 보류한 입력의 화면·준비 상태를 읽지 못함(`Screen::Unknown`) → 그 채널의 맨 앞 입력 | 120초에 L 한 번. 키 전 보류 정책이 켜져 있으면 30초·2분과 상한에서 U(입력 안내) | 화면 판독은 보류를 만들지도 붙잡지도 않는다. 소유자가 10초 안에 다시 넘겨 판정하고, 보류의 시작과 끝은 소유자의 거절 기록과 만기로 정한다. 정책이 켜져 있으면 600초. 재시작 때 이미 상한을 넘긴 보류는 세션을 처음 판독할 때까지 상한을 미루되, 판독이 없어도 부팅 600초 뒤에는 보관한다 | `src/services/chat/queue/input_owner/drive_tests/retry_wait_tests.rs:523` `a_front_behind_an_unreadable_screen_is_handed_on_again` · `src/services/chat/input/start/provider_dispatch/owner_input_tests.rs:175` `a_start_held_behind_a_waiting_writer_is_kept_unsent_at_the_cap` · `src/services/chat/queue/input_owner/drive_tests.rs:641` `owner_front_not_delivered_warns_once_through_an_identity_hold` · `src/services/turn_orchestrator/queued_head/v2/readiness_hold_tests.rs:348` `an_overdue_input_outlasts_the_writer_boot_after_a_restart_and_is_delivered` · `src/services/turn_orchestrator/queued_head/v2/readiness_hold_tests.rs:360` `an_overdue_input_whose_start_stays_refused_after_a_restart_is_retained` |

pane writer의 Ambiguous는 기록을 남기고 게시를 계속하므로 정지 원인에서 뺐다. 결과를 확인할 때까지 보류하는 agy POST는 E9에 포함한다.

## 재발과 회복

- **G1(O11)** 운영자 통지는 같은 사건에 한 번 보낸다. 일반 경보는 해제 후 다시 발생하면 새 사건으로 경고한다. 같은 원장 위치의 같은 정지는 회복 뒤 WARN을 다시 남기고 통지의 중복 방지 키는 유지한다. 정지 중 재시도 상한에 도달하면 바뀐 사유를 한 번씩 경고한다. `src/services/tui_o/alarm.rs:722`의 `halt_warnings_follow_escalation_and_recovery_at_the_same_position`이 이 경로를 다룬다. 게이트웨이 복귀와 미확정 게시의 해제는 `src/services/tui_o/alarm.rs:1060` `a_pause_ends_on_gateway_return_while_blocked_and_history_stay`, `src/services/tui_o/alarm.rs:1026` `next_confirmed_post_clears_unresolved_but_keeps_history`가 다룬다. 바인딩과 스풀의 해제 지점은 `src/services/tui_o/writer/rotation.rs:395`, `src/services/tui_o/writer/rotation.rs:478`, `src/services/tui_o/writer/rotation/retained_capture.rs:160`이다.
- **G2(O6·O12)** 재시작 증거를 읽지 못하면 채널 writer가 경보를 올린다. 같은 증거가 회복되면 정지 사유를 해제한다. O6 시험에서 채널을 밝힌 통지 한 번, health 해제, 출력 읽기 재개를 검사한다.
- **E1 담당 이전** 게시 담당은 `src/services/discord/answer_host.rs:426`에서 실행 권한 판정을 경보에 연결한다. `src/services/tui_o/ownership/execution.rs:320`에서 다른 실행 담당이 확인되면 옛 담당이 채널의 답변 중단을 공지하지 않는다. 일시적인 조회 실패, 권한 불명, 단순한 설정 변경에는 이 판정을 적용하지 않는다. 그 밖의 실제 오류는 로그와 상태에 남고 별도 운영자 통지도 유지한다.
- **E4 바인딩 대기** 채널과 경보 종류 안에서 저장된 순번과 기록 시각으로 사건을 구별한다. 다른 실행 환경에서 순번을 다시 써도 기록 시각이 다르면 새 사건이다. WARN은 프로세스 안에서, 통지는 같은 목적지의 발송 기록으로 중복을 막는다.
- **G3(E9)** 별도 경보 채널을 설정하지 않거나 장애 채널과 같으면 U가 없다. L·H와 품질 사건은 통지처와 무관하다. 운영 통지 설정과 도착은 별도로 확인한다.
- **E8 미등록 채널의 정산** 마지막 정산 증명 뒤에 스풀 기록이 더 있으면 기존 판독기로 확인한다. 등록 정보가 없을 때는 게시가 확정된 적이 있고 원장의 제공자가 한 종류일 때만 그 종류를 쓴다. 답변을 모두 보낸 뒤 추가된 파일 이력만으로는 경고하지 않는다. 아직 종료 처리되지 않은 원본이 사라지면 마지막 수집 뒤의 출력을 확인할 수 없으므로 경고한다.

## 운영에서 무경보 정지 채널 세기

확정된 영구 정지 사건 중 같은 사건의 WARN·ERROR(L), 당시 `degraded_reasons[]`(H), 도착한 알림 글(U)이 모두 없는 사건만 남겨 채널·스레드 ID를 중복 없이 센다.

1. 같은 기간의 모든 미응답 입력과 남은 출력에서 시작한다. 답글과 `GET /api/health/detail`, `GET /api/channels/{id}/queued-inputs`, `GET /api/channels/{id}/watcher-state`의 전후 표본을 대조한다. `queue_blocked`, 유휴 상태의 남은 큐, `[tui_o] writer actor stopped`, 수집·전달 위치가 멈춘 미전달분은 후보이다. 정상 작업·사용자 선택 대기·중단·담당 이전은 제외한다. 격리나 재시도 소진 뒤에도 같은 작업이 남고 복구 조치 없이 재개할 수 없을 때 확정한다. 시간 경과만으로 확정하지 않는다.
2. 각 담당 노드의 로그 폴더에서 아래 명령으로 이번 9행의 관련 줄을 찾는다. 정지 시점부터 해제까지 대조하되 재시작을 넘긴 사건은 첫 경보까지 거슬러 올라간다. 종료 사실과 사유별 경보를 구별한다.

```bash
rg -n --with-filename 'writer actor stopped|writer alarm|no binding; writer not started|queued input custody preserved without commit authority|native publication pending|owner front held for 120 seconds|restart gate held long|restart gate released after a long hold|gateway lease recovery has no PG pool|singleton lease taken by another instance|gateway lease re-acquire cap reached|agy output POST held|native execution recovery pending' -- dcserver.stdout.log*
```

3. 제공자·채널·사유에 입력 ID와 세대, 게시 번호, 개정 또는 실행 ID를 맞춘다. 큐 오류는 `owner_incarnation`과 `path_sha256`, 임대 오류는 당시 담당 범위를 대조한다. H는 `tui_o:<kind>:<channel>` 등 당시 표본을 쓴다. U는 목적지·글 ID·시각으로 확인하며 발송 대기 등록은 제외한다. 회복 뒤 재발은 새 사건으로 구분한다.
4. 기존 자료에서 확인한 사건을 같은 형식의 두 목록으로 대조한다. `stops.tsv`는 확정 정지, `alarms.tsv`는 L·H·U 중 하나라도 확인된 사건이다. 두 파일 모두 머리글 없이 한 줄에 채널 ID와 사건 키를 탭으로 구분한다. 예를 들어 한 채널에서 두 번 멈추고 첫 번째만 알렸다면 두 번째가 남아 1개로 센다.

```bash
awk -F '\t' 'NF!=2 || $1!~/^[0-9]+$/ || $2=="" {bad=1;exit 2} FILENAME==ARGV[1]{seen[$0]=1;next} !($0 in seen) && !silent["#" $1]++{n++} END{if(!bad)print n+0}' alarms.tsv stops.tsv
```

경보 로그만으로는 기록이 전혀 없는 정지를 찾을 수 없다. 로그 유실·관측 공백·사건 대응 불명은 별도로 적고 0건 판정을 보류한다.

## 12월 26일 당시 문서 누락 건수

| 단위 | 이전 | 이후 | 세는 법 |
|---|---|---|---|
| 원인 | 21 | 0 | 대조한 55행 가운데 옛 문서에 없던 행(M 7, E 14). 이번에 찾은 원인 기준이며 다른 원인이 없다는 증명은 아니다. |
| 시험 | 42 | 5 | 대응 시험이 적히지 않은 행. 이전은 옛 34행 중 21행과 새 21행, 이후는 살아 있는 행 중 O10·E4·E5·E7·E8. |
| 정지 채널 | 24 | 0 | 무엇이 멈추는지 적히지 않은 행. 이전은 O3·O9·I8과 새 21행. |

## 검증 경계

| 대상 | 시나리오 | 근거 | 이 작업에서 확인하지 않은 것 |
|---|---|---|---|
| Claude | writer 소스 손상 | O1·O4·O9: 경보와 복원 조건, 시험 있음 | 실제 게이트웨이 재현 |
| Codex | writer 준비 대기·재시작 | O10·I2의 거절 지속 시 경보와 재개 조건. 사용자 선택을 기다리는 동안에는 장기 보류 시간을 세지 않는다 | 실제 실행·승인창 |
| agy | ACP 영수증 불명 | E9: 증거가 올 때까지 L·H 유지, 재전송 없음 | 운영 통지 설정(G3) |
| 스레드 | 자식만 정지 | E11: 자식만 보류하고 부모·형제는 계속 | 실제 스레드 |

실제 제공자와 재시작·스레드를 함께 확인하는 검증은 별도로 수행한다.
