# Pre-key hold cap

기준은 main `0c0139b2e02100422da4763849ce0d3ef81181c1`이다. [PreKeyHoldCap](PreKeyHoldCap.tla)은 staged pre-key hold 정책(`runtime.queue_owner_pre_key_hold_enabled`)에서 키를 보내기 전에 보류된 원본 하나를 투영한다. 정책이 꺼진 노드의 10초 거절은 [HerdrBusyReobserve](HerdrBusyReobserve.tla)가 그대로 맡는다.

## 규칙

- 시계는 비정상 보류 시간만 센다. 세션이 쉬는데 준비 증명이 없는 시간이다(`Tick`).
- 활성 턴을 읽으면 에피소드가 끝난다. 그동안 시계는 멈추고, 턴 뒤의 grant가 새 에피소드를 0부터 연다(`TurnStarts`, `TurnEnds`). 코드는 정지를 보류 기록 삭제로 구현하므로 턴 앞의 비정상 시간은 다음 에피소드로 넘어가지 않는다.
- 30초·2분 지연 안내는 각각 한 번만 나간다. 단계는 에피소드와 재시작을 넘어 유지된다(`Notice`).
- 10분이 되면 tick이 원본 묶음을 보관한다. 원문은 그대로 두고 보내지 않은 채 안내를 한 번 걸어 두며, grant와 claim을 회수한다(`CapRetain`, `Tell`).
- 재시작해도 저장된 보류의 시작 시각은 유지된다. 메모리에만 있던 grant만 사라진다(`Restart`).

## 진입점 전수표(시계 정지·재개·상한)

`git grep -n -e end_episode_for_turn -e keep_episode -e open_episode -e '\.hold_readiness(' -e '\.hold_identity(' -e hold_readiness_not_sent -e '\.hold_not_sent(' -e time_first_attempt -e '\.end_episode(' -e refuse_expired_front -e claim_hold_notice -- src`로 찾고 시험 파일은 뺐다.

| 진입점 | 코드 | 모델 행동 |
| --- | --- | --- |
| drive grant가 에피소드 열기(저장된 시작 시각, 없으면 now. 메모리 전용) | `src/services/discord/queue_io/input_owner/drive.rs:254` → `src/services/turn_orchestrator/queued_head/v2/readiness_hold.rs:136` | `Grant`, `TurnEnds` 뒤 새 에피소드 |
| 첫 reserve가 grant 시작 시각으로 보류 기록 | `src/services/turn_orchestrator/queued_head/v2.rs:325` → `readiness_hold.rs:150` | `Tick`(시계 저장) |
| 시작 대기가 활성 턴이 아닌 읽기로 설명됨 → 보류 유지 | `src/services/discord/queue_io/input_owner/held_watch/readiness.rs:30` → `readiness_hold.rs:165` | `Tick` |
| 시작 대기가 활성 턴(`Screen::Blocked`, `synthetic_waits_idle`) → 에피소드 끝(시계 정지) | `held_watch/readiness.rs:29` → `readiness_hold.rs:174`. 호출부: `src/services/discord/router/message_handler/provider_dispatch/owner_input.rs:267,981,1255` | `TurnStarts` |
| Busy 판정이 준비를 증명하지 못함 → 보류 기록 | `held_watch/readiness.rs:61` ← `src/services/discord/router/message_handler/intake_turn/owned_busy.rs:482,502` → `readiness_hold.rs:46` | `Tick` |
| pane identity 재읽기 → 같은 시계로 identity 보류 | `held_watch/readiness.rs:84` ← `owned_busy.rs:478` → `readiness_hold.rs:73` | `Tick` |
| leaf가 키 전 준비 미증명으로 끝남 → 보류 유지 | `src/services/discord/queue_io/input_owner/effect.rs:150` → `src/services/turn_orchestrator/queued_head/v2/retained.rs:196` | `Tick` |
| leaf가 사람 화면·활성 턴으로 끝남 → 에피소드 끝(시계 정지) | `effect.rs:153` → `retained.rs:203` | `TurnStarts` |
| 원본 전달·이탈 → 보류와 안내 기록 삭제 | `src/services/turn_orchestrator/queued_head/v2/commit.rs:22`, `retained.rs:104` | `Deliver` |
| 상한 due 무장, tick이 상한에서 보관 | `drive.rs:193` → `retained.rs:52,73` → `readiness_hold.rs:264,241` → `src/services/turn_orchestrator/queued_head/v2/start_failure.rs:154` | `CapRetain` |
| 부팅 복구 tick(재시작 뒤 지난 상한) | `src/services/discord/queue_io/input_owner/recovery.rs:18` | `Restart`, `CapRetain` |
| 보관 안내 한 번 게시 | `src/services/discord/queue_io/input_owner/notice.rs:93-102` → `start_failure.rs:136`; 문구 `src/services/discord/queue_io/retained_notice.rs:44` | `Tell` |
| 30초·2분 지연 안내 claim | `drive.rs:195` → `src/services/turn_orchestrator/queued_head/v2/hold_notice.rs:115` | `Notice` |

## TLC

`TLA2TOOLS=tla2tools-1.7.4.jar python3 scripts/ci/statecharts_tlc.py`, 5 cfg 모두 기대와 일치, 합계 15.9초.

| cfg | 바꾼 상수 | 깨진 규칙 |
| --- | --- | --- |
| [After](PreKeyHoldCapAfter.cfg) | — | 없음 |
| [Before](PreKeyHoldCapBefore.cfg) | `Cap = FALSE`(main) | `HeldFrontLeaves` |
| [TurnRuns](PreKeyHoldCapTurnRuns.cfg) | 턴 중에도 시계가 감 | `ClockCountsOnlyAbnormal`, `RetainOnlyAtCap` |
| [RestartResets](PreKeyHoldCapRestartResets.cfg) | 재시작이 시계를 0으로 | `HeldFrontLeaves` |
| [NoRevoke](PreKeyHoldCapNoRevoke.cfg) | 보관이 grant를 회수하지 않음 | `NoSendAfterRetain` |

INVARIANT: `TypeOK OneDelivery NoSendAfterRetain OneNoticeEach ClockCountsOnlyAbnormal RetainOnlyAtCap`. PROPERTY: `HeldFrontLeaves RetainedIsTold ReadyDelivers`.

## 모델 밖

- 이미 키 단계에 들어간 head(`head_injection`)는 상한으로 꺼내지 않는다. 그 leaf가 키 없이 끝나 다시 보류되면 다음 tick에서 보관된다.
- held watch가 보류된 선두의 화면을 `Blocked`로 읽어도 에피소드를 끝내지 않는다. 그 읽기는 활성 턴의 증명이 아니라 화면이 키를 거절한다는 뜻이기 때문이다. 사람이 pane에 직접 쳐서 시작한 턴 뒤에서는 시계가 계속 간다.
