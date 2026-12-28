<!-- doc-path-refs: removed src/db/auto_queue/claim.rs src/db/auto_queue/entries.rs src/db/auto_queue/phase_gates.rs src/db/automation_candidates.rs -->
<!-- doc-path-refs: removed src/db/dispatch_semaphores.rs src/db/dispatches/delivery_events.rs src/db/idempotency.rs src/db/kanban_cards/crud.rs -->
<!-- doc-path-refs: removed src/db/kanban_cards/transitions.rs src/db/scheduled_messages.rs src/db/scheduled_messages/external_delivery.rs -->
<!-- doc-path-refs: removed src/db/scheduled_messages/writes.rs src/engine/ops/pr_tracking_ops.rs src/engine/transition_executor_pg.rs -->
<!-- doc-path-refs: removed src/kanban/review_tuning.rs src/server/policy_tick_logging.rs src/server/routes/reviews.rs -->
<!-- doc-path-refs: removed src/services/auto_queue/cleanup_tasks.rs src/services/discord/a2ui/projection.rs src/services/discord/a2ui/store.rs -->
<!-- doc-path-refs: removed src/services/discord/tmux_watcher/terminal_token_update.rs src/services/discord/turn_bridge/recovery_text.rs -->
<!-- doc-path-refs: removed src/services/discord/watchers/lifecycle/restore_support.rs src/services/maintenance/jobs/db_retention/queue_and_dispatch.rs -->
<!-- doc-path-refs: removed src/services/retrospectives.rs src/services/scheduled_messages/context_snapshot.rs src/supervisor/orphan_recovery/boot.rs -->
<!-- doc-path-refs: removed policies/lib/auto-queue-dispatch.js policies/lib/auto-queue-phase-gate.js -->
# 삭제 모듈의 표와 보존 경계

Refs #9307 · [#9023 1차 조사](https://github.com/itismyfield/AgentDesk/issues/9023) `0afcd8d40b` → `origin/main 31658ab936` → `8142c55216` 이후 판정 확정

원본 `i9023-survey/table-judgement.tsv`의 헤더 다음부터 1~33번을 매겼다. **삭제 22건은 표 19개와 공유 표의 키 묶음 3개**다. 보존 11개를 합하면 물리 표는 30개와 공유 `kv_meta` 하나다. 아래 번호로 원표 순서를 복원할 수 있다.

| 원판정 | migration에서 삭제됨 | 삭제 후보 | 보존 | 합계 |
|---|---:|---:|---:|---:|
| 표 삭제 | 8 | 11 | 0 | 19 |
| 키 삭제 | 0 | 2 | 1 | 3 |
| 기간 보존 | 0 | 9 | 2 | 11 |
| 합계 | 8 | 22 | 3 | 33 |

삭제 후보는 현행 쓰기·독자가 끊겼거나 남은 의존을 제거할 선행 조건이 확인된 항목이다. 보존 기간과 선행 조건, 운영 데이터 대조를 마치기 전에는 삭제하지 않는다. 모든 컴퓨터에 독자가 제거된 코드부터 배포한 뒤에만 실제 표·키 삭제를 별도 조각으로 진행한다. 이번 조각은 DROP TABLE이나 키 삭제 migration을 추가하지 않는다. **현재 잡이 원표 11개에 적용하는 상한은 0개**다. `944e3bad05`에서 옛 청소를 제거했다. 원표의 일수는 후속 조각의 검증 기준이며 지금도 자동 만료된다는 뜻이 아니다. 인덱스 0187~0189와 과거 잡의 예외 술어도 만료를 보장하지 않는다.

번호는 `migrations/postgres` 정방향 생성 버전과 주요 후속 버전이다. 0059의 down은 제외했다. 키는 기본 키다. 경로는 `src/` 기준이며 ‘옛’은 조사 시점에 확인한 마지막 용도의 근거다. 현재 쓰기·독자 없음은 제품 SQL과 남은 함수·트리거에서 해당 용도를 찾지 못했다는 뜻이다. 모든 행의 실제 마지막 쓰기 시각·외부 독자·배포 버전·전후 건수·최소/최대 시각·고아 수는 **미확인**이다.

## 이미 지워진 표 8개

현재 제품 쓰기와 독자는 모두 없다. 삭제 migration 적용 여부는 코디가 따로 확인한다. 과거 키를 확인하려고 표를 다시 만들지 않는다.

| 번호 | 표 | 생성 → 삭제 | 키 | 옛 쓰기 → 독자와 삭제 사유 |
|---|---|---|---|---|
| 20 | `dispatch_semaphore_holdings` | 0047 → 0255:5 | semaphore_name, scope, scope_key, slot_index | E2 점유·조회 `db/dispatch_semaphores.rs:171,78` 종료 |
| 24 | `scheduled_messages` | 0083 → 0230:3 | id | #8710 예약 등록 `db/scheduled_messages/writes.rs:31` → 예약 조회·실행 종료 |
| 25 | `scheduled_message_deliveries` | 0083 → 0230:2 | id | 예약 회차 기록·조회 `db/scheduled_messages.rs:408,383` 종료 |
| 26 | `scheduled_message_context_snapshots` | 0097 → 0230:4 | id | `services/scheduled_messages/context_snapshot.rs:366` 저장 → 예약 실행 문맥 복원 종료 |
| 27 | `scheduled_external_delivery_outbox` | 0111 → 0230:1 | id | 외부 발송 등록·점유 `db/scheduled_messages/external_delivery.rs:152,250` 종료 |
| 28 | `discord_a2ui_cards` | 0208 → 20261222183715:2 | unit_key, block_index | X2 카드 저장·조회 `services/discord/a2ui/store.rs:61,81` 종료 |
| 29 | `a2ui_unit_projection` | 0208 → 20261222183715:3 | unit_key | 단위 투영·조회 `services/discord/a2ui/projection.rs:71,87` 종료 |
| 30 | `a2ui_fallback_parts` | 0208 → 20261222183715:1 | unit_key, block_index, part_index | 조사 때도 쓰기·독자 없음. 부모 카드와 함께 폐기 |

## 남은 표 중 삭제 후보 16개

현재 제품 쓰기·업무 독자는 각 행 모두 없다. FK와 연쇄 삭제는 별도로 대조한다. E2는 `i8705-del-e2`다. 즉시 후보는 사후 분석 기간을 새로 두지 않는다. 미처리 의무나 외부 소비자가 발견되면 보류로 바꾼다.

| 번호 | 표 | migration | 키 | 옛 쓰기 → 독자 | 판정과 이유 |
|---|---|---|---|---|---|
| 5 | `pr_tracking` | 0001·0010 | card_id | `engine/ops/pr_tracking_ops.rs:188` → PR 추적 정책 | E2 삭제. 진행 포인터이고 PR 이력은 GitHub에 있음 |
| 6 | `card_review_state` | 0001·0010 | card_id | `db/kanban_cards/transitions.rs:308` → 리뷰 자동화 | E2 삭제. 카드 리뷰 상태 사본 |
| 10 | `card_retrospectives` | 0001·0010 | id | `services/retrospectives.rs:118` → 독자 없음 | E2 삭제. 회고 기록 소비 경로 종료 |
| 14 | `auto_queue_slots` | 0001·0008 | agent_id, slot_index | `db/auto_queue/claim.rs:127,169` 점유·조회 | E2 삭제. 슬롯 해제와 스레드 매핑 대조 후 |
| 17 | `auto_queue_phase_gates` | 0001·0025 | id | `db/auto_queue/phase_gates.rs:903` → 단계 진행 정책 | E2 삭제. 실행 중 게이트가 없어야 함 |
| 18 | `task_dispatches_monthly_aggregate` | 0016 | month | 옛 `db_retention/queue_and_dispatch.rs:86` 월 집계 → 업무 독자 없음 | E2 삭제. 집계 원천 청소 종료 |
| 21 | `automation_candidate_iterations` | 0053 | id | `db/automation_candidates.rs:159,313` 기록·조회 | E2 삭제. 반복 제어 종료, 결과 카드·배정 연결 먼저 확인 |
| 22 | `idempotency_keys` | 0059 up | scope, key | `db/idempotency.rs:96,125` → auto_queue 제어 | E2 삭제. 옛 24시간 재시도 계약과 expires_at 경과 확인 |
| 23 | `auto_queue_run_cleanup_tasks` | 0104·0110 | id | `services/auto_queue/cleanup_tasks.rs:290,367` 등록·회수 | E2 삭제. 미완료·실패 작업 인계 확인 |
| 4 | `review_decisions` | 0001·0189 | id | `server/routes/reviews.rs:485` → 카드 목록 | P6 삭제 후보. 판정 근거 decided_at 90일 |
| 8 | `kanban_audit_logs` | 0001·0187 | id | `engine/transition_executor_pg.rs:106` → 카드 목록 | 전이 감사 created_at 180일. 원표 P6, 이슈 조각 표에서는 P8b로 이관 |
| 9 | `review_tuning_outcomes` | 0001·0188 | id | `kanban/review_tuning.rs:83,136` 집계·조회 | P6 삭제 후보. 판정 오차 분석 created_at 90일 |
| 11 | `dispatch_events` | 0001·0010 | id | `db/dispatched_sessions.rs:552` → 배정 상세 | P6 삭제 후보. 전이 분석 created_at 90일 |
| 12 | `auto_queue_runs` | 0001·0225 | id | 옛 `policies/lib/auto-queue-phase-gate.js:228` → 큐 정책 | P6 삭제 후보. 실행 분석 completed_at 30일, 13번 FK 해소 전 부모 삭제 불가 |
| 15 | `auto_queue_entry_transitions` | 0001 | id | `db/auto_queue/entries.rs:1492,1583` 기록·조회 | P6 삭제 후보. 전이 분석 created_at 90일, entry_id FK 없음 |
| 19 | `dispatch_delivery_events` | 0046 | id | `db/dispatches/delivery_events.rs:78` → 세션 목록 | P6 삭제 후보. 중복 게시 분석 created_at 90일, 최신 시도·전달 결과 대조 |

## 보존 2개와 삭제 후보 4개 표의 확정

삭제 후보에도 아래 선행 조건은 적용한다. 운영 데이터 수는 미확인이다.

| 번호 | 표 | migration | 키 | 마지막 쓰기 | 판정과 현재 근거 |
|---|---|---|---|---|---|
| 1 | `kanban_cards` | 0001·0175 | id | 신규 등록은 옛 `db/kanban_cards/crud.rs:75`. 현재 `db/postgres/agent_sync.rs:74–76` 참조 해제 | **보존, 상한 없음.** [영구 이력 정책](../storage-retention.md) 87행. `db/agent_read.rs:10` 완료 수, `db/campaigns.rs:673`, `services/analytics.rs:76` 독자 유지 |
| 2 | `task_dispatches` | 0001·0136·0213·20261224160138 | id | 0136:221–234 intake 재실행 상태 투영 | **보존.** 20261224160138:1–18의 `replay_dispatch_blocked` 및 세션 갱신 재실행 방지, `services/transcript_view.rs:236` 조회 유지. 이 의존을 끊은 뒤에만 completed_at 90일 원안을 다시 검토 |
| 3 | `pipeline_stages` | 0001·0076 | id | 옛 `db/postgres/agent_sync.rs` 참조 해제 종료 | **삭제 후보.** `db/postgres/agent_sync.rs:71–81`은 현행 참조만 해제. 제품 표 참조 0. 모든 컴퓨터에 이 코드 배포 후 삭제 검토 |
| 7 | `dispatch_outbox` | 0001·0136·0225 | id | 옛 `db/dispatched_sessions.rs:572`. 현재 발행 없음, 0136:328–352 재실행 검사 보존 | **삭제 후보.** `services/cluster/node_registry.rs:467–495`는 worker_nodes만 조회. 제품 표 참조 0. 모든 컴퓨터에 이 코드 배포하고 종료되지 않은 옛 발송 행 수 0을 확인하기 전에는 삭제하지 않음 |
| 13 | `auto_queue_entries` | 0001·0136·0225 | id | 옛 `policies/lib/auto-queue-dispatch.js:52`. 현재 신규 쓰기 없음 | **삭제 후보.** 0136:250–252·284–294의 task_dispatches 트리거 의존 제거 및 보류 항목 0 확인 후 16번과 함께 삭제. completed_at 30일 원안의 이력 검증 유지 |
| 16 | `auto_queue_entry_dispatch_history` | 0001·0136 | id, 별도 유일쌍 entry_id·dispatch_id | 옛 `db/auto_queue/entries.rs:1202`. 현재 부모 양쪽 삭제 시 CASCADE | **삭제 후보.** 0136:109,300,359,374 이력 검사 및 13번과 쌍을 이루는 관계 보존. task_dispatches 트리거 의존 제거·보류 항목 0 확인 뒤 13번과 함께 삭제 |

0136의 세션 트리거(419)까지 의존을 유지한다. 20261224160138:1–18은 NULL 입력을 건너뛰지만 유효한 dispatch_id에서는 여전히 조회한다. 표가 비어도 함수 호출이 안전한지 별도로 확인해야 한다. 이번 조각에서 이 트리거와 조회를 변경하지 않는다.

## 공유 표의 행 판정

31~33번 모두 `kv_meta`(0001:1, PK `key`)다. 표 자체는 삭제하지 않는다. 아래의 별표는 리터럴 접두사 이후를 뜻한다. 밑줄을 패턴의 한 글자로 해석하지 않는다.

| 번호·조각 | 대상 | 마지막 쓰기·독자와 판정 |
|---|---|---|
| 31 E2 삭제 후보 | 원표 17종 중 아래 14종 | 옛 배정·리뷰·정책 표식. 기존 `services/queue.rs:238`, `supervisor/orphan_recovery/boot.rs:110` 청소 및 상태 보고 독자 종료. 현행 전용 쓰기·독자 없음. 해당 키만 삭제 후보 |
| 31 E2 삭제 후보 | `deadlock_check:*`, `deadlock_history:*` | 현행 쓰기·독자 없음. 옛 세 청소 질의 제거. `services/stale_turn_reconciler/policy_maintenance.rs:25–52`의 오래 멈춘 세션 경고 조회 두 개는 유지. 모든 컴퓨터 배포 뒤 해당 키만 삭제 후보 |
| 31 E2 삭제 후보 | `last_tick_<label>_<suffix>` | `e7cd90cf22^`의 `server/policy_tick.rs:37,45,70,86–87`에서 label은 `30s`, `1min`, `5min`, `legacy`로 확정. 같은 커밋의 `server/policy_tick_logging.rs:95–98`에서 suffix는 `ms`, `status`, `duration_ms`, `skip_ms`. 이 조합만 삭제 후보. 현행 `server/mod.rs:238–240`의 `last_tick_github_sync_*` 세 키는 보존 |
| 32 L12-2 삭제 후보 | `recovery_handled_channel:*`, `auto_compact_cooldown:*` | 옛 `watchers/lifecycle/restore_support.rs:206` 복구 표식과 `tmux_watcher/terminal_token_update.rs:70,128` 압축 억제 상태. 현행 전용 쓰기·독자 없음 |
| 33 TB-2 삭제 후보 | `session_retry_context:*` | 옛 `turn_bridge/recovery_text.rs:27,641` → 재시도 문맥. 현행 해당 접두사 쓰기·독자 없음. 분리 삭제 후보 |
| 33 TB-2 보존 | `turn_end_wip_warning:*` | **유지**. provider·channel당 1행. `discord/turn_finalizer/writer_completion.rs:435,444` → `discord/turn_end_wip_warning.rs:9–38` 덮어쓰기·값 일치 시 소비. `intake_turn/retry_prompt.rs:27–28`가 재시도 때 읽는다. expires_at은 NULL |

31번의 14종은 `dispatch_notified:*`, `dispatch_reserving:*`, `reconcile_dispatch:*`, `review_tuning_guidance`, `review_tuning_last_aggregated_rowid`, `pm_pending:*`, `pm_decision_sent:*`, `runtime_supervisor:orphan_confirm:*`, `loop_guard:*`, `ci:*`, `phase_gate_failure:*`, `phase_gate_verdict_alert:*`, `pipeline_override_health_report`, `server_boot_at`이다. 31번은 지정 키 전부를 삭제 후보 한 건으로, 33번은 경고 키의 보존이 필요하므로 원표 합계에서 보존 한 건으로 센다. 문맥 키만 분리 삭제 후보이며 경고 키와 섞지 않는다.

## 현재 유지하는 기록과 시험 범위

`src/services/maintenance/jobs/db_retention.rs:50–105,148–163`과 하위 `record_caps.rs:3–68` 기준이다. 잡 실행 시 기준 시각보다 **엄격히 오래된** 행을 지운다. 경계와 NULL은 남는다. 주간 실행 지연을 포함한 물리적 최대 체류 시간은 미확인이다. 아래 10개와 원표의 교집합은 공집합이다.

| 표 | 생성·키 | 쓰기 → 독자 또는 목적 | 적용 기준 | 대표 시험 직접 포함 |
|---|---|---|---|---|
| `session_transcripts_archive` | 0016 id | 잡 122행 → `agents/input_result.rs:280` | 원래 created_at부터 총 180일 | 예 |
| `turns_archive` | 0075 turn_id | 잡 170행 → 위임 결과·agy 중복 방지 | finished_at 365일 | 예 |
| `audit_logs` | 0001 id | `agents/delegation.rs:690,166` 위임 감사 기록·조회 | timestamp 180일 | 예 |
| `recovery_audit_records` | 0039 id | 복구 감사 잔여분, 잡 외 제품 쓰기·독자 미발견 | created_at 180일 | 예 |
| `session_termination_events` | 0001·0008 id | 종료 사유 이력, 잡 외 제품 쓰기·독자 미발견 | created_at 180일 | 예 |
| `slo_aggregates` | 0015 id | 지표 잔여분, 잡 외 제품 쓰기·독자 미발견. 기존 정책 유지 | created_at 90일 | 예 |
| `api_friction_events` | 0001 id | `api_friction/mod.rs:268` → 반복 패턴 분석 | created_at 90일 | 예 |
| `memento_feedback_turn_stats` | 0001 turn_id | `db/session_transcripts.rs:684` 피드백 통계, 잡 외 독자 미발견 | stat_date 기준 90일 | 예 |
| `agent_recovery_checkpoint_events` | 0117 id | 신규 쓰기 미발견, 잡이 채널별 순위 판독 | at 90일 초과분 중 channel_id별 seq 내림차순 최신 8행 보호 | 별도 |
| `api_friction_issues` | 0001 fingerprint | `api_friction/issues.rs:63,132` 중복 이슈 방지 | COALESCE(last_event_at, updated_at, created_at) 365일 초과이며 같은 fingerprint 이벤트가 없을 때만 | 별도 |

`db_retention_caps_record_tables_to_their_windows`(`record_caps.rs:155`)는 일반 7개와 전사 archive 1개에서 기한 ±1일을 넣고 표마다 삭제 1건과 생존 키를 확인한다. 100일 된 원본 전사도 archive에 남는다. 정확한 경계·NULL·원표 33건은 단언하지 않는다. 나머지는 `db_retention_keeps_rows_the_resume_and_recovery_readers_use`와 `retention_keeps_the_issue_of_a_recurring_friction`이 각각 확인한다.

별도 WINDOWS는 message_outbox(sent_at 7일, 만료 없는 dedupe 키 제외), turn_lifecycle_events(created_at 30일), skill_usage(used_at 90일)다. 원본 전사와 종료 턴은 90일 후 이관한다. 이들 기간을 배정 outbox나 intake에 적용하지 않는다.

### 장부와 입력 정산의 경계

`delivery_journal_events`(0103 event_id, 0109 인덱스)는 원표 밖 **판단 불가**다. 제품 기록·재조정 독자와 나이 상한을 확인하지 못했다. `db/intake_outbox.rs:645`는 인덱스 시험이다. `services/discord/runtime_bootstrap/intake_delivery_sweep.rs:94–118`은 `intake_outbox`(0052 id)의 dispatched·spawned 시각을 보고 트랜잭션에서 phase.settle과 commit을 수행한다. 이 경로는 journal 증거를 요구하지 않는다. 정산 성공으로 원장 폐기 가능성을 추론하지 않는다. 저장 정책 문서의 intake 7/30일 후보 집계도 현재 잡 호출 목록에 없으므로 삭제 기한으로 쓰지 않는다. journal과 slo_aggregates 모두 이번 조각의 삭제 대상에서 제외한다.

## 코디의 조각별 전후 대조

코디가 같은 배포 경계와 기준 시각 T로 읽기 전용 증거를 확보한다. 이 문서 조각의 기대 데이터 변화는 없다. 아래는 후속 검증표이며 **전·후 모두 미확인**이다. 이미 적용한 삭제는 적용 전 기록이 없으면 미확인을 유지한다.

| 조각 | 대상 번호와 기간 | 전 → 후 기대값 및 고아 대조 |
|---|---|---|
| i8710-s1 | 24–27, 기능 종료 | 예약·회차·외부 발송·문맥 키 수 → 0230 이후 표 부재. scheduled_delivery_id → 회차, scheduled_message_id → 예약, context_snapshot_id → 문맥 누락과 미발송 수 확인 |
| i8705-del-x2 | 28–30, 기능 종료 | 단위·블록·조각 수 → 20261222183715 이후 구표 부재. unit_key와 복합 부모 키 누락 확인. 새 discord_chat_cards와 자동 일대일 대응 가정 금지 |
| i8705-del-e2 | 3,5–7,10,14,17,18,20–23,31 | 20만 0255 이후 부재. 나머지는 위 확정 판정대로 분리해 키별 증감 대조. 22의 24시간 계약 확인. 3·7·31은 전 컴퓨터 코드 배포 후에만 삭제 검토. 점유·실패·미발송, 슬롯 assigned_run_id와 정리 배열 run_ids·dispatch_ids 확인 |
| i8705-del-l12-2 | 32, 기능 종료 | 접두사별 키 수 → 승인된 폐기분만 감소. 채널별 다른 키와 값 불변 |
| i8705-del-tb-2 | 33, 경고 1행/제공자·채널 | 두 접두사 별도 집계. 문맥 폐기분과 경고 소비·교체를 분리하고 재시도에서 같은 경고가 선택되는지 확인 |
| E2 → P6 | 12,13,16 30일 및 4,9,11,15,19 90일; 1,2 보존 | 기한 내 키와 보존 키 유실 0. 13·16은 task_dispatches 트리거 의존 해소 및 보류 항목 0을 확인한 뒤 함께 삭제 검토. 1은 영구 보존, 2는 재실행 및 전사 조회 의존 제거 전 보존 |
| P8b | 8 180일 | 카드별 전이 키와 시각 대조. 카드가 먼저 사라진 감사 이력은 별도 집계, 기한 전 유실 0 |
| 현행 잡 | 위 10개 | 실행 전 만료 키 집합과 보고서 delete 수·실제 소실 키 일치. archive 유입과 이벤트 청소 뒤 이슈 재판정을 반영 |

1. 각 표의 존재 여부와 적용 버전, 전체·상태별 건수, 고유 키 수, 기준 열 범위와 NULL 수를 남긴다. 표 부재와 빈 표를 구분한다. 전후 키 양방향 차집합과 공통 키의 값 변경을 확인한다. 전 건수 + 유입 − 승인된 소실 = 후 건수여야 한다. 동시 쓰기와 연쇄 삭제는 별도 귀속하고 본문·비밀값은 보고하지 않는다.
2. T에서 일수를 뺀 경계의 이전·동일·이후·NULL을 분리한다. 미종료·시각 불명·재실행 차단·살아 있는 의무는 자동 만료로 세지 않는다. 16번은 항목 완료 시각과 두 부모의 삭제 영향을 함께 본다. 11·19번도 배정 삭제로 기한 내 행이 사라지면 중단한다.
3. NULL이 아닌 자식 키에서 부모 키를 뺀 집합을 전후 비교한다. card_id·kanban_card_id → 1, dispatch_id → 2, run_id → 12, entry_id → 13, replay_receipt_id → intake.id를 확인한다. 15번의 30~90일 차이처럼 의도된 이력과 새 고아를 구분한다. journal O의 canonical_payload.intake_outbox_id가 있는 경우만 intake.id와 비교하고 결측·형식 오류를 따로 센다.
4. 스레드는 카드 active_thread_id·channel_thread_map, 배정 thread_id, 실행 unified_thread_id·unified_thread_channel_id, 슬롯 thread_id_map과 발송 target_thread_id를 채널·스레드 쌍으로 펼친다. sessions.thread_channel_id·channel_id 및 확인 가능한 스레드 목록과 대조해 종료 이력, 중복 소유, 활성 참조 누락을 구분한다. 새 고아·설명 없는 소실·독자 잔존 시 삭제 판정을 보류한다.

## 인수 시나리오

| 대상 | 시나리오 | 기대 결과와 기존 시험 |
|---|---|---|
| Claude | 종료 이력 | session_key별 종료 사유와 created_at 180일 경계 대조. 대표 상한 시험은 제공자 공통 |
| Codex | 세션 식별 행 | 0101 session_key_aliases는 키당 1행, session_id → sessions.id. session_locator_namespace도 키당 소유자 1개. `db/dispatched_sessions/canonical_identity.rs:347,423,728`의 별칭 등록·재개와 0101 소유권 트리거 유지. `canonical_identity_namespace_primary_alias_race_has_one_owner_pg` |
| agy | ACP steering | 0234 agy_acp_steering은 (channel_id, message_id)당 1행. `services/agy_acp/steering.rs:59,124,139,181`의 합류·조회와 철회 또는 영수증 기록 후 정리 유지. turn_id·turn_nonce·execution_nonce 대조. `registered_bot_steers_active_acp_turn_without_queue_or_duplicate_delivery_pg` |
| 스레드 | 스레드 참조 | 위 쌍과 별칭 고아 증가 0. `db/dispatched_sessions/thread_gc.rs:25–67`의 호스트·채널 확인 유지. `hosted_execution_thread_gc_resolves_the_host_before_the_tmux_probe_pg` |

각 조각에서 같은 기준을 사용한다. 이번 대조는 시험 소스 정적 확인까지다. 운영 수치와 시험 실행 결과는 미확인이다. 두 노드 전환, Herdr·tmux 터미널 직접 입력 비추기, Windows, /model과 TUI 유지는 착지 단계의 상시 E2E·DEV_VERIFY에서 별도 확인한다.
