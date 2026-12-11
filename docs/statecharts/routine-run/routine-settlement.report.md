# 루틴 전달 기한과 lease 복구 (#8216 E0)

\`RoutineSettlement.tla\`는 \`RoutineRun.Submit\`을 claim, first-key 승인, payload commit으로 나누고 \`RecoverWithdraw\`에 owner commit 전후를 추가한다. Herdr 채널 idle 대기는 \`RoutineHerdrStart.JudgeBuilt\`에 들어가기 전 untried 상태다. \`HerdrBusyReobserve.RHArm/RHWrite\`와 같이 승인 뒤에는 실제 첫 key가 늦게 도달할 수 있다.

| 표본 | Before에서 깨지는 규칙 | Fixed |
|---|---|---|
| untried | \`EveryRunCloses\` | 철회 commit 뒤 failed, key 0 |
| first key 전 claim | \`WithdrawsBeforeKey\`, \`EveryRunCloses\` | 기한이 승인에 앞서며 key 0 |
| 승인 뒤 기한 | \`EveryRunCloses\` | unconfirmed로 종결하고 같은 payload commit을 허용 |
| 채널 key Herdr idle 대기 | \`EveryRunCloses\` | untried를 철회하고 failed |
| lease 복구 | \`CloseAfterOwner\`, \`WithdrawsBeforeKey\` | 네 시작 상태 모두 같은 owner 판정 뒤 interrupted |

Before의 복구 반례는 기한 만료 뒤 queued 원문을 남겨 둔 채 row를 닫는다. 별도 반례에서는 pre-key claim이 기한 뒤 첫 key 승인을 얻고 payload를 쓴다. Fixed에서는 두 행동이 모두 차단된다.

한 run과 한 원문을 모델링한다. 동일한 actor가 판정하며 디스크·DB 장애 시 다음 tick이 성공할 수 있다고 가정한다. 여러 owner의 takeover, provider 완료 결과, DB 동시성은 이 모델 범위 밖이다.

다시 실행할 때는 지정된 statechart 명령에 \`RoutineSettlement.tla --config RoutineSettlementRecoveryBefore.cfg --out <새 디렉터리>\`를 넘긴다. 나머지 cfg는 같은 이름 규칙의 \`Before\`와 \`Fixed\` 쌍이다.

## 예약 fire의 미전송 정산 (#8526)

`ScheduledSpec`은 한 fire의 owner 증거와 DB claim을 따로 추적한다. 상한 보관, 시도 있는 영구 미전송 보관, 10초 준비 거절의 원본 단위와 시도를 대조한다. 미확인 판독, 제출된 시도, 다른 namespace·원본·ticket·context·fire·시도, 이전 claim을 각각 탐색한다. Owner 증거가 남아 있고 DB와 owner 판독이 다시 가능해지는 실행에서 공정한 poll과 정산을 가정한다.

TLC 1.7.4에서 `RoutineSettlement` cfg 12개가 `expected.tsv`와 일치했다. `ScheduledBefore`는 양성 미전송 행이 계속 `running`인 `EveryExactUnsentFireCloses` 반례를 찾았다. `ScheduledFixed`는 `EveryExactUnsentFireCloses`, `ScheduledCloseProven`, `ScheduledClaimFenced`를 모두 통과했다.

| 모델 전이 | 코드 경계 |
|---|---|
| `OwnerObservation` | 상한 보관 `src/services/turn_orchestrator/queued_head/v2/readiness_hold.rs:314`, 10초 front 거절 `src/services/turn_orchestrator/queued_head/v2/readiness_hold.rs:246`, leaf 거절 `src/services/turn_orchestrator/queued_head/v2/refused.rs:12`, 시도 있는 영구 보관 `src/services/turn_orchestrator/queued_head/v2/retained.rs:248`. 제출·미확인 판독은 `src/services/turn_orchestrator/queued_head/v2/source_admission.rs:372`. |
| `PollScheduled` | `src/services/scheduled_messages/owner_input.rs:101`에서 delivery/turn과 시작 기록을 읽고 `src/services/turn_orchestrator/queued_head/v2/scheduled_settlement.rs:50`에서 owner를 대조한다. 보관은 원본과 현재 bind를 대조한다. 거절은 원본 지문, 거절된 시도와 보존한 ticket/context 지문을 대조한다. 옛 거절은 당시 영구 기록에 남은 원본 지문과 커밋된 ticket을 DB의 예약 turn이 가진 고유 원본과 대조한다. |
| `ReplaceClaim` | `src/db/scheduled_messages/agent.rs:34`에서 lease 만료 뒤 새 poller에게 claim token을 발급한다. |
| `RestartPoller` | 워커 재진입 `src/server/worker_registry/registry.rs:262`, 새 claim owner `src/services/scheduled_messages.rs:58`, owner 재채택 `src/services/discord/health/runtime_registry.rs:93` → `src/services/discord/queue_io/input_owner/ingress.rs:372` → `src/services/turn_orchestrator/queued_head/v2/actor.rs:28`. |
| `CancelParent` | `src/db/scheduled_messages.rs:357`에서 취소하고 `src/db/scheduled_messages.rs:700`에서 현재 active parent를 검사한다. |
| `AcknowledgeStart` | `src/services/scheduled_messages/owner_input.rs:334`에서 정확한 시도의 observer를 연결하며 `turn_started_at`을 기록한다. 런타임 시작 ACK는 `src/db/scheduled_messages/agent.rs:156`. |
| `CloseScheduled` | `src/services/scheduled_messages/owner_input.rs:379`에서 parent와 claim을 잠그고 turn·시작 기록·owner 증거를 재판정한다. `src/db/scheduled_messages.rs:749`에서 실패와 parent의 다음 일정을 한 트랜잭션으로 반영한다. |
| `Wait` | `src/services/scheduled_messages.rs:78`에서 다음 tick을 기다린다. `src/services/scheduled_messages/owner_input.rs:101`은 증거가 부족한 동안 완료 판독을 보류한다. |

| 실제 진입점 | 정산 경로 |
|---|---|
| 정규 poll | `src/services/scheduled_messages.rs:90` → `src/services/scheduled_messages/evidence.rs:148` → `src/services/scheduled_messages.rs:477` → `src/services/scheduled_messages/owner_input.rs:101`. 미전송 증거가 있으면 시작 거절 종료 트랜잭션을 예약한다. |
| 완료 증거 또는 timeout의 트랜잭션 | `src/services/scheduled_messages.rs:589`에서 active parent와 delivery를 잠근 뒤 `src/services/scheduled_messages/owner_input.rs:101`을 다시 호출한다. 미전송 증거가 보이면 잠금을 반환한 뒤 별도 트랜잭션에서 `close_start_rejected`가 같은 행을 재판정한다. |
| 시작 거절 종료 트랜잭션 | `src/services/scheduled_messages/owner_input.rs:379` → `src/db/scheduled_messages.rs:724` → `src/services/scheduled_messages/owner_input.rs:160` → `src/services/turn_orchestrator/queued_head/v2/scheduled_settlement.rs:50` → `src/db/scheduled_messages.rs:749`. DB 쓰기는 실패 상태와 parent 처리에 국한된다. |
| 재시작 뒤 lease 복구와 새 poll | `src/services/scheduled_messages.rs:97` → `src/db/scheduled_messages/agent.rs:258`에서 launch commit 이전의 lease만 되돌린다. 이미 launch를 확정한 fire는 `src/db/scheduled_messages/agent.rs:34`의 새 claim과 owner 파일 재채택을 거쳐 정규 poll로 돌아간다. |
