# #8325 / #8962: 정지·격리·재시도 결정표

<!-- doc-path-refs: removed src/services/discord/outbound/o_delivery_manifest.rs -->
<!-- doc-path-refs: removed src/services/discord/recovery_engine/crash_resume_guard.rs src/services/discord/recovery_engine/herdr_before_start_restart.rs -->
<!-- doc-path-refs: removed src/services/discord/recovery_engine/herdr_row_end.rs src/services/discord/recovery_engine/herdr_row_end/diagnostics.rs -->
<!-- doc-path-refs: removed src/services/discord/recovery_engine/herdr_row_end_live.rs src/services/discord/recovery_engine/herdr_row_end_tests.rs -->
<!-- doc-path-refs: removed src/services/discord/recovery_engine/restore_inflight.rs src/services/discord/recovery_engine/restore_inflight/replay_hold.rs -->
<!-- doc-path-refs: removed src/services/discord/recovery_engine/restore_inflight/runtime_kind_skip.rs src/services/discord/recovery_engine/restore_persist_outcome.rs -->
<!-- doc-path-refs: removed src/services/discord/recovery_engine/routing_orphan.rs src/services/discord/startup_reclaim.rs -->
<!-- doc-path-refs: removed src/services/discord/turn_finalizer/guarded_finish_residue.rs -->

## 판정 계약

출력 writer·알람, 입력 인수·보류·임대, 재시작·감시·Herdr 종료에서 영구 보류로 이어지는 판정을 대상으로 했다. 정상 인증 거절, 사용자 정지·종료, 정상 standby, 실행 중·모달·작성 중이라는 양성 증거는 장애가 아니다. TUI 직접 입력에 정상적으로 anchor ID가 없다면 부차 placeholder 작업만 건너뛴다(`src/services/discord/recovery_engine/restore_inflight.rs:495`). 읽기 함수는 결과만 만들고 그 결과로 인수를 막는 호출부가 경보를 책임진다.

- **(a) Halt:** 게시·입력·종료 권위를 증명할 수 없다. 해당 동작을 막고 경보를 남긴다. 원문과 현재 소유권, 적용 여부가 불명인 키·POST는 완료로 바꾸거나 버리지 않는다.
- **(b) SkipAndWarn:** 비본문, 정확히 입력되지 않은 항목, 또는 다른 권위에 대체된 복사본임을 입증할 수 있다. 해당 항목만 제외하고 경보를 남긴다. 이미 정해진 채널의 레코드 검증 오류는 그 채널 custody만 격리한다.
- **(c) RetryWithCap:** 일시 오류를 동일 대상으로 재시도할 수 있다. 횟수·경과 시간 비교를 공통 정책에 맡긴다. 상한에 닿으면 경보와 함께 자동 재시도를 중단한다. 시간만으로 완료·권한·죽음을 추정하지 않는다.

판정의 공통 함수는 `crates/adk-failure-policy/src/lib.rs:30`다. Halt·Skip·상한 도달 시 경보 콜백을 동기 호출한다. 호출부가 원자성, 접근 권위, 증거와 전달 범위를 책임진다. 게시 불가·PG 알림 큐 장애에도 구조화 로그가 남는다. writer 중단은 health에도 남고, 입증된 비본문 제외는 경보를 남기되 정상 채널을 degraded로 바꾸지 않는다. 운영에서 무경보 정지 채널 0건이라는 실측 결과가 아니다.

## 출력 및 알람

| 분류 | 위치 | 계기 → 정지 범위 · 복구 및 근거 | 운영 관측(12-17 기준) |
|---|---|---|---|
| (a) | `src/services/tui_o/writer/pieces.rs:336` · `src/services/tui_o/shadow/identity.rs:97` · `src/services/tui_o/writer/deliver.rs:450` | 완결된 비공백 행의 JSON 손상, 미지 스키마·본문 또는 ID가 확인되지 않는 블록 → 채널 게시 중단과 SchemaBlocked. 해석기·검증 가능한 원본을 복구해야 한다. 순서나 중복 키를 추측하지 않는다. | 0건 |
| (b) | `src/services/tui_o/shadow/identity.rs:154` · `src/services/tui_o/writer/deliver.rs:470` | assistant, 비오류 합성 다중 블록, 비어 있지 않은 UUID 문자열, 인덱스 누락/null, 기존 비본문 표시가 일치 → 그 크롬만 경보 후 계속. 혼합 행의 실제 본문/오류 위치가 불명이면 (a). | 0건 |
| (a) | `src/services/tui_o/writer/rotation.rs:173` · `src/services/tui_o/writer/rotation/claude_boundary.rs:227` · `src/services/discord/outbound/o_delivery_manifest.rs`의 `derive_lines` | 크롬이 비본문임을 입증해도 소스 ID·봉인 증거는 아님 → 해당 경계/증명은 보류. 다른 증거를 기다린다. | 로그 문자열 없음 |
| (a) | `src/services/tui_o/store/mod.rs:468` · `src/services/tui_o/store/spool.rs:406` · `src/services/tui_o/store/ledger.rs:806` · `src/services/tui_o/writer/host/restart.rs:157` | 저장 세대·원본·스풀·원장 불일치, 재개 후 미결 Prepared POST → 채널. 미게시가 입증된 Prepared만 철회. 이중 게시·유실을 막기 위해 상태를 보존하고 경보. 원본/게시 영수증이 필요하다. | 0건 |
| (a) | `src/services/tui_o/writer/deliver.rs:405` · `src/services/tui_o/writer/host.rs:871` | 영구 전송 거부·원장 위반·actor 비정상 종료 → 채널. 복구 전 새 actor/POST 금지, typed 경보와 claim 보존. 정상 lease 대기와 retry 가능 REST 응답은 별개. | 0건 |
| (a) | `src/services/tui_o/writer/actor/publishing.rs:189` · `src/services/tui_o/writer/actor/notice_work.rs:128` · `src/services/tui_o/writer/input_facts.rs:476` | 재시작 증거, 입력 안내 계보, 현재 입력 원본/경계 불명 → 게시·인수만 보류하며 판정 책임자에서 경보. 현 실행·바인딩을 확인했을 때 재개. | 0건 |
| (a) | `src/services/tui_o/writer/rotation/readers.rs:51` · `src/services/tui_o/writer/rotation/retained_capture.rs:281` · `src/services/tui_o/writer/rotation/readers.rs:538` | 미확인 소스 계보, 연속 LF·캡처/정산 증거 부재 → 해당 reader·스풀 또는 의존하는 채널 게시. 다른 소스가 미전달을 대신 증명하지 않는다. | 0건 |
| (c) | `src/services/tui_o/writer/host/recover.rs:84` · `src/services/tui_o/writer/host/restart.rs:171` · `src/services/tui_o/writer/resume.rs:38` | 분류된 일시 저장 실패만 기존 30/60/120/240/300초 간격으로 5회. 시작의 첫 읽기는 별도. 성공·원장이 읽히고 미결 POST가 없으면 같은 claim 아래 actor 한 번 재개, 상한에서는 기존 claim을 호스트 정지까지 유지해 refresh 재인수를 막고, 상한 경보 한 번과 writer 불가 상태를 남긴다. | 0건 |
| (c) | `src/services/tui_o/writer/host/restart.rs:9` · `src/services/tui_o/writer/host/missing.rs:74` · `src/services/tui_o/writer/host/missing.rs:31` · `src/services/tui_o/writer/resume.rs:53` | 누락 원본 변경 증거 및 이후 메타데이터 읽기 각각 900초. 기존 신호·폴링 반응은 유지. 상한에서는 원 claim을 보존하고 경보; 운영 복구 전에는 권한을 만들어 내지 않는다. | 1건 · 마지막 12-17 18:25 |
| (a) | `src/services/tui_o/writer/host/fresh_input.rs`의 `initial_fresh_refusal` | 검증된 Codex 신규 실행의 writer·권위 준비 증거 부재 → 해당 입력만 보류. 기존 증거 wake와 진단 이벤트 유지. 입력이 비었거나 실행이 종료된 것으로 간주하지 않는다. | 0건 |
| (c) | `src/services/tui_o/alarm.rs:281` · `src/services/tui_o/alarm.rs:399` | 경보 outbox 오류·10초 timeout. 기존 1/2/4/8/16/30초 backoff와 최초 포함 12회. 수락 확인/기존 활성 중복만 완료, 상한은 Exhausted 및 오류 로그. health와 사건 키는 보존, 새 장애 또는 실제 재시작 때 재통지 가능. | 0건 |

| (a) | [이전 Codex 제출 커밋](https://github.com/itismyfield/AgentDesk/blob/3ff3cd9e3c346ed1bbde46b285a226433c966f71/src/services/tui_o/writer/actor/codex_submission.rs#L316) (#9307에서 제거) · [이전 새 root 전환](https://github.com/itismyfield/AgentDesk/blob/320e04cd90b307004370cb5cddd3df4fa30ab009/src/services/tui_o/writer/actor/fresh_resume.rs#L85) (#7651에서 제거) · `src/services/tui_o/writer/restart_end.rs:635` | 제출 커밋·새 root 전환·재시작 종료 증거가 안전하게 정산되지 않음 → 해당 채널과 정확한 source. 임의 문자 입력, 원장 seal, 출력 replay 금지. 검증된 경계·권위로 재개. | 0건 |
| (a) | `src/services/tui_o/writer/renumbered.rs:119` · `src/services/tui_o/writer/historical_hops.rs:10` · `src/services/tui_o/writer/rotation/source_refresh.rs:25` · `src/services/tui_o/writer/rotation/scoped.rs:72` · `src/services/tui_o/writer/rotation/codex_end.rs:21` · `src/services/tui_o/writer/rotation/codex_fresh.rs:183` · `src/services/tui_o/writer/rotation/clear_end.rs:26` | 원본 바이트 변조·복원 실패, 바인딩 정본·커서·경계 불일치 → 해당 연결 또는 채널. 손실 위험인 증거를 다시 관측하고 동일 실행 확인 후만 재개, writer 중단 시 같은 경보 경로. | 4건 · 마지막 12-17 18:10 |

## 입력 보류와 임대

| 분류 | 위치 | 계기 → 정지 범위 · 복구 및 근거 | 운영 관측(12-17 기준) |
|---|---|---|---|
| (a) | `src/services/turn_orchestrator/queued_head/v2/commit.rs:99` · `src/services/turn_orchestrator/native_settlement/store.rs:256` · `src/services/turn_orchestrator/native_settlement/store.rs:449` | 스냅샷·키 불명 또는 디스크가 원본도 후보도 아님 → 해당 채널 인수·종료 보류. 원본과 후보를 남기고 불일치 경보, 권위 있는 재인수만 허용. | 0건 |
| (a) | `src/services/discord/queue_io/input_owner/restart_gate.rs:98` · `src/services/discord/queue_io/input_owner/drive.rs:229` · `src/services/discord/queue_io/input_owner/held_watch.rs:352` | 기존 키 입력 여부를 증명하지 못한 채널 → 해당 front, 120초 장기 보류 경보와 입력 의무 유지. 화면 읽기 실패를 입력/미입력 증거로 쓰지 않는다. 모달·작업 중 관측은 정상 wake 계약 유지. | 61건 · 마지막 12-17 23:27 |
| (c) | `src/services/discord/queue_io/input_owner/drive.rs:251` · `src/services/discord/queue_io/input_owner/drive.rs:583` | 만기 정산 쓰기·메일박스 오류 → 같은 front/만기에서 5초 간격을 최초 포함 12회, 최종 경보. custody 보존, 새 front·실제 만기 변화·owner 재시작에서 새 예산. | 0건 |
| (b) | `src/services/turn_orchestrator/queued_head/v2/retained.rs:271` | 정확한 시도·구성원에 대해 키가 나가지 않았고 영구 거부임이 입증 → 그 입력만 자동 재전송하지 않음, 원문과 사용자 안내 의무 유지. 다음 입력 진행. | 0건 |
| (c) | `src/services/turn_orchestrator/queued_head/v2/retry_wait.rs:52` · `src/services/turn_orchestrator/queued_head/v2/retry_wait.rs:129` · `src/services/turn_orchestrator/queued_head/v2/readiness_hold.rs:414` | idle 증거 기존 2회와 호스트 대기 기본 상한 5회. 기존 30/60/120/240/300초를 유지하고, 같은 실행의 PendingUnproven 대기가 300초 만기를 소비한 경우에만 이어지는 300초 대기 1회를 허용한다. nonce 종료·변경, 조기 해제 및 재시작에도 같은 원본/티켓의 호스트 발행 횟수는 유지하며, idle 관측은 이 횟수를 쓰지 않는다. 상한에서는 키가 없는 정확한 front만 보관; 실제 실행 행·뒤 입력 보존. 새 입력은 정상 진행. | 0건 |
| (c) | [이전 임대 보류 상한](https://github.com/itismyfield/AgentDesk/blob/f7730305c88e98c3e8879ed352bd9e93346e7056/src/services/discord/queue_io/input_owner/hold_bound.rs#L24-L27) (#8705에서 제거) | 기존 staged 첫 키 시한과 별개로, 남은 임대 180초 최초/30초 재확인, 최대 600초. 상한은 자동 검사만 멈추고 경보. 같은 front 재-wake로 리셋하지 않는다. 권위 있는 종료/전환이면 정상 해제. | 0건 |
| (a) | `src/services/tui_o/ownership.rs:167` · `src/services/discord/runtime_bootstrap/gateway_lease.rs`의 `self_fence_marker::missing_pool` · `self_fence_marker::held_by_peer` | 임대 불명 중에는 송신 금지. 임대를 가지고 있던 transport의 PG 풀 상실 또는 다른 소유자 입증 → 공급자에 경보, Lost와 self-fence. 정상 운영자 양도·standby 제외. | 0건 |
| (c) | `src/services/discord/runtime_bootstrap/gateway_lease.rs:795` · `src/services/discord/runtime_bootstrap/gateway_lease_expiry.rs:83` · `src/services/discord/runtime_bootstrap/gateway_lease.rs:673` | 15초 ping/관측 간격 유지. 첫 실패에서 admission Unknown, 이후 120초 이내 임대 획득과 홀더 확인만 채택. 오래된 임대·에러·상한 뒤 결과로 재개하지 않음. 상한에서 경보·self-fence/restart_pending. 원래 queue 보존. | 첫 실패 3건 · 마지막 12-17 12:20 (상한 0건) |

| (a) | `src/services/discord/turn_finalizer/guarded_finish_residue.rs:137` · `src/services/discord/turn_finalizer/guarded_finish_residue.rs:150` · `src/services/discord/health/mailbox.rs:118` | 종료가 묶인 mailbox nonce/세대가 불명 → 그 턴의 해제만 보류, 잔여 소유권은 health에 표시. 원래 종료·취소 증거가 생기면 정확한 행만 해제. | 로그 문자열 없음 |
| (a) | `src/services/discord/runtime_bootstrap/gateway_lease_recovery.rs:283` | 인증되지 않은 nonce·재사용·디스크 오류 → 그 전환의 marker 발행 거절, 호출자의 오류 및 기존 권한 유지. 현재 nonce에 속한 영수증만 채택. | 로그 문자열 없음 |
| (c) | `src/services/discord/runtime_bootstrap/gateway_lease_recovery.rs`의 `follow_promotion_handoff_chain` · `standby_until_fenced` | standby가 전환에 들어간 뒤 확정/cancel 증거가 끝내 안 나타남 → 전체 전환, 기존 증거 폴링 100ms와 nonce 승계 유지, 전체 300초 예산. 확인된 성공·취소 결과는 마감 시에도 보존한다. 실제 시간 초과만 Unproved 경보, fence·마커 보존 및 두 공급자의 후보 광고 해제를 일으키며 운영 복구가 필요하다. 단순 임대 대기 중인 정상 standby에는 이 예산을 물리지 않는다. | 0건 |

## 부팅 및 세션 수명

| 분류 | 위치 | 계기 → 정지 범위 · 복구 및 근거 | 운영 관측(12-17 기준) |
|---|---|---|---|
| (a) | `src/services/discord/recovery_engine/host_reconcile.rs`의 `reconcile_hosted` | 인벤토리 불명·채널 미확인·채택 트랜잭션/키 증명 충돌 → 공급자 부팅 인수 중단. 채널의 이전 실행·부채가 미증명이면 해당 채널 보류 및 경보. 호스트·원장·영수증이 확인되어야 진행; 실제 활성 실행은 경보 아님. | 0건 |
| (c) | `src/services/discord/runtime_bootstrap/native_input.rs:118` | 반복 RestoreHeld → 공급자 부팅, 기존 5초 재호출·60초 경고 유지, 300초 예산. 완료되지 않은 durable write를 취소하거나 정산된 것으로 표시하지 않는다. 상한에 health/최종 경보 및 슬롯 반납, 실제 다음 부팅에서 재시도. | 33건 · 마지막 12-17 08:32 (상한 0건) |
| (c) | `src/services/discord/recovery_engine/herdr_row_end.rs:194` · `src/services/session_host/herdr/autostart/spawn.rs:89` · `src/services/session_host/herdr/autostart/spawn.rs:232` | 종료 전이 lock 또는 Herdr 소켓 락 경합. 전이 15초, in-process 락은 기존 디렉터리 락과 같은 15초. 자기 요청만 끝내고 경보, 타 작업의 lock·행·실행 미변경. 새 관측 후 새 요청 가능. | 0건 |
| (a) | `src/services/discord/recovery_engine/herdr_row_end.rs:260` · `src/services/discord/recovery_engine/herdr_row_end.rs:650` · `src/services/discord/recovery_engine/herdr_row_end/diagnostics.rs:162` · `src/services/discord/recovery_engine/herdr_row_end_live.rs:131` | 채널 행, 종료·nonce, 호스트 경계, 프로세스, 원본·바인딩 로그 또는 CAS/정산 불명 → 그 행의 종료 금지, 이유별 경보. 다음 권위 있는 관측에서만 정산. | 209건 · 마지막 12-17 08:54 |
| (b) | `src/services/discord/recovery_engine/herdr_row_end.rs:232` · `src/services/discord/recovery_engine/herdr_row_end/diagnostics.rs:179` · `src/services/discord/recovery_engine/restore_persist_outcome.rs:100` | 현재 행이 없거나 교체되어 명백히 낡은 스캔 복사본 → 복구 시도만 경보와 함께 건너뛰고 새 행·정산 의무 미변경. | 0건 |
| (c) | `src/services/discord/recovery_engine/herdr_server_replaced.rs:210` | 서버 대체 뒤 사후 조건을 확인하지 못함 → 채널별 기존 연속 실패 5회. 성공 확인만 리셋, 상한에서 경보와 복구 격리. | 0건 |
| (a) | `src/services/discord/recovery_engine/restore_persist_outcome.rs:15` · `src/services/discord/recovery_engine/routing_orphan.rs:156` · `src/services/discord/recovery_engine/herdr_before_start_restart.rs:191` · `src/services/discord/recovery_engine/crash_resume_guard.rs:157` | canary·원본 증명·pane·종료 영수증 및 재생 마커 불명 → 해당 행/감시자 실패를 드러내고 부적절한 원본을 붙이지 않는다. 기존 행과 증거 보존, 명명 가능한 실패만 다루는 기존 dead-letter 유지. | 0건 |
| (b) | `src/services/discord/recovery_engine/restore_inflight.rs:198` · `src/services/discord/recovery_engine/restore_inflight/runtime_kind_skip.rs:21` | 저장된 실행 형식이 구동 가능한 형식이 아님 → 정확한 행의 기존 실패 정산·재요청 안내만 수행, 다른 채널이나 형식을 추측해 재시작하지 않는다. 형제 노드가 이미 담당하거나 운영자가 rebind한 경우는 오류로 바꾸지 않는다. | 0건 |

| (a) | `src/services/session_host/resolve.rs` · `src/services/session_host/resolve.rs` · `src/services/discord/recovery_engine/host_reconcile.rs:50` | source/host 증거가 충돌하거나 정확한 로컬 Herdr endpoint가 없음 → 그 엔드포인트의 입력·전환 불허. 권위 판정은 읽기 전용으로 유지하며 별도 기본 소켓·레코드로 폴백하지 않는다. 위 실행 증명 호출부에서 경보. | 로그 문자열 없음 |
| (a) | `src/services/discord/recovery_engine/restore_inflight/replay_hold.rs:37` · `src/services/discord/recovery_engine/restore_inflight.rs:1413` · `src/services/discord/startup_reclaim.rs:307` | projection·입수의 신원 또는 재시작 cleanup anchor 불명 → 해당 replay/cleanup만 차단. 진짜 busy/다른 정본의 anchor는 보존이 정상, 미완료 재생을 완료로 바꾸지 않는다. | 로그 문자열 없음 |

운영 관측 열은 `~/.adk/release/logs`의 dcserver 운영 로그(`dcserver.stdout.log`와 순환본 `.1`~`.10`, 2026-12-10 10:08 ~ 12-17 23:59 KST)에서 해당 계기의 로그 문자열이 나온 줄 수와 마지막 시각(KST)이다. (c) 행에 상한을 따로 적지 않았으면 상한 도달 문자열 기준이다. 행별 검색 문자열은 문서가 아니라 PR 본문에 있다. `로그 문자열 없음`은 그 계기가 운영 로그 수준(INFO 이상)의 고유 문자열을 남기지 않는다는 뜻이다. writer 경보는 같은 사유가 해제될 때까지 한 번만 로그에 남으므로 건수는 발생 횟수의 하한이다.

## 회귀 시험 및 검증 경계

| 계약 | 이전 상태(RED) → 새 단언(GREEN 설계) |
|---|---|
| 출력 (a)/(b) | `src/services/tui_o/writer/actor_tests.rs:496`: 크롬 행에서 정지 → 비본문만 경보 및 정상 다음 본문, 미확인 본문은 동일하게 정지. `src/services/tui_o/alarm.rs:697`: 정상 health. `src/services/tui_o/writer/host.rs:878`: 비정상 join 뒤 typed 경보 및 이중 인수 금지. |
| 출력 (c) | `src/services/tui_o/writer/resume_tests.rs:226` 및 `src/services/tui_o/writer/resume_tests.rs:260`: 영구 I/O 오류에서 원장 보존, 상한 경보 1회, refresh 및 저장소 복구 뒤에도 같은 claim 유지. `src/services/tui_o/writer/resume_tests.rs:313`: 가짜 원본 증명 없이 상한 경보. `src/services/tui_o/alarm.rs:563`: 무한 enqueue·완료 오판 방지. |
| 입력 (c) | `src/services/turn_orchestrator/queued_head/v2/retry_wait_tests.rs:120`: 실행별 wait 종료·재시작·idle 재시도와 무관한 호스트 상한, 원문·미시도·안내 유지 및 후속 front grant. [이전 임대 상한 시험](https://github.com/itismyfield/AgentDesk/blob/f7730305c88e98c3e8879ed352bd9e93346e7056/src/services/discord/queue_io/input_owner/admission_tests.rs#L1365-L1369)은 임대 미해제와 동일 front 경보 1회를 확인했다. #8705에서 상한과 함께 제거됐다. `src/services/discord/queue_io/input_owner/drive_tests.rs:20`: 동일 만기 재예약 중단 및 다음 만기 유지. |
| 세션 (a)/(b)/(c) | `src/services/discord/runtime_bootstrap/native_input_tests.rs:133`: 자기 슬롯만 반납. `src/services/discord/recovery_engine/herdr_row_end_tests.rs:247`: 타 작업 lock 미해제. `src/services/session_host/herdr/autostart_tests.rs:106`: 프로세스 시작/타 lock 해제 없음. `src/services/discord/runtime_bootstrap/gateway_lease_tests.rs:1093`: 멈추거나 늦은 증거 미채택 및 상한 경보. `src/services/discord/runtime_bootstrap/gateway_lease_recovery_tests.rs:159`·`src/services/discord/runtime_bootstrap/gateway_lease_recovery_tests.rs:182`·`src/services/discord/runtime_bootstrap/gateway_lease_recovery_tests.rs:236`: 마감 경계 확정 증거 보존, 실제 미확증만 marker·fence 유지 및 두 standby 후보 해제. |

이 작업에서 Rust 빌드·시험·clippy 및 로컬 전수 정적 관문은 실행하지 않았다. RED/GREEN의 실제 실행 결과는 push된 head의 원격 검증에 남겨 두었다.
