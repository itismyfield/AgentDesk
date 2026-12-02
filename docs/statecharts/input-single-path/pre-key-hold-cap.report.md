# Pre-key hold cap

기준은 main `0c0139b2e02100422da4763849ce0d3ef81181c1`이다. [PreKeyHoldCap](PreKeyHoldCap.tla)은 staged pre-key hold 정책(`runtime.queue_owner_pre_key_hold_enabled`)에서 키를 보내기 전에 보류된 원본 하나를 투영한다. 정책이 꺼진 노드의 10초 거절은 [HerdrBusyReobserve](HerdrBusyReobserve.tla)가 그대로 맡는다.

## 규칙

- 시계는 비정상 보류 시간만 센다. 세션이 쉬는데 준비 증명이 없는 시간이다(`Tick`).
- 활성 턴을 읽으면 에피소드가 끝난다. 그동안 시계는 멈추고, 턴 뒤의 grant가 새 에피소드를 0부터 연다(`TurnStarts`, `TurnEnds`). 코드는 정지를 보류 기록 삭제로 구현하므로 턴 앞의 비정상 시간은 다음 에피소드로 넘어가지 않는다.
- 정상 실행 중 보류가 이어지면 30초·2분 지연 안내를 각각 한 번 이행한 뒤 다음 기한으로 넘어간다(`Notice`, `Tick`). 단계는 에피소드와 재시작을 넘어 유지된다.
- 전달·취소와 활성 턴 시작은 대기 안내 의무를 끝낸다(`Deliver`, `Cancel`, `TurnStarts`). 보류 상한은 두 지연 안내의 의무를 해제하지 않는다(`CapRetain`).
- 10분이 되면 tick이 원본 묶음을 보관한다. 원문은 그대로 두고 보내지 않은 채 안내를 한 번 걸어 두며, grant와 claim을 회수한다(`CapRetain`, `Tell`).
- 재시작해도 저장된 보류의 시작 시각은 유지된다. 메모리에만 있던 grant만 사라진다(`Restart`).

## 진입점 전수표(시계 정지·재개·상한)

`git grep -n -e end_episode_for_turn -e keep_episode -e open_episode -e '\.hold_readiness(' -e '\.hold_identity(' -e hold_readiness_not_sent -e '\.hold_not_sent(' -e time_first_attempt -e '\.end_episode(' -e refuse_expired_front -e claim_hold_notice -- src`로 찾고 시험 파일은 뺐다.

| 진입점 | 코드 | 모델 행동 |
| --- | --- | --- |
| drive grant가 에피소드 열기(저장된 시작 시각, 없으면 now. 메모리 전용) | `src/services/discord/queue_io/input_owner/drive.rs` → `src/services/turn_orchestrator/queued_head/v2/readiness_hold.rs`의 `open_episode` | `Grant`, `TurnEnds` 뒤 새 에피소드 |
| 첫 reserve가 grant 시작 시각으로 보류 기록 | `src/services/turn_orchestrator/queued_head/v2.rs`의 `reserve` → `readiness_hold.rs`의 `time_first_attempt` | `Tick`(시계 저장) |
| 시작 대기에서 활성 턴이 확인되지 않음 → 보류 유지 | `src/services/discord/queue_io/input_owner/held_watch/readiness.rs`의 `start_clock` → `readiness_hold.rs`의 `keep_episode` | `Tick` |
| 시작 대기에서 활성 턴 확인 → 에피소드 끝(시계 정지) | `held_watch/readiness.rs`의 `start_clock` → `readiness_hold.rs`의 `end_episode_for_turn` | `TurnStarts` |
| 보류 선두 감시에서 활성 턴 확인 → 에피소드 끝(시계 정지) | `src/services/discord/queue_io/input_owner/held_watch.rs`의 `observe_front` → `end_episode_for_turn` | `TurnStarts` |
| Busy 판정이 준비를 증명하지 못함 → 보류 기록 | `held_watch/readiness.rs:61` ← `src/services/discord/router/message_handler/intake_turn/owned_busy.rs:482,502` → `readiness_hold.rs:46` | `Tick` |
| pane identity 재읽기 → 같은 시계로 identity 보류 | `held_watch/readiness.rs:84` ← `owned_busy.rs:478` → `readiness_hold.rs:73` | `Tick` |
| leaf가 키 전 준비 미증명으로 끝남 → 보류 유지 | `src/services/discord/queue_io/input_owner/effect.rs:150` → `src/services/turn_orchestrator/queued_head/v2/retained.rs:196` | `Tick` |
| leaf가 사람 화면·활성 턴으로 끝남 → 에피소드 끝(시계 정지) | `effect.rs:153` → `retained.rs:203` | `TurnStarts` |
| 원본 전달·이탈 → 보류와 안내 기록 삭제 | `src/services/turn_orchestrator/queued_head/v2/commit.rs:22`, `retained.rs:104` | `Deliver` |
| 상한 due 무장, tick이 상한에서 보관 | `drive.rs`의 `settle_at_deadline` → `retained.rs`의 `tick` → `readiness_hold.rs`의 `refuse_expired_front`, `retain_capped_front` | `CapRetain` |
| 부팅 복구 tick에 저장된 시작 시각 적용 | `src/services/discord/queue_io/input_owner/recovery.rs:18` | `Restart` |
| 보관 안내 한 번 게시 | `src/services/discord/queue_io/input_owner/notice.rs:93-102` → `start_failure.rs:136`; 문구 `src/services/discord/queue_io/retained_notice.rs:44` | `Tell` |
| 30초·2분 지연 안내 claim | `drive.rs`의 `settle_at_deadline` → `src/services/turn_orchestrator/queued_head/v2/hold_notice.rs`의 `claim_hold_notice` | `Notice` |

## TLC

TLC 1.7.4로 `PreKeyHoldCap` cfg 6개를 실행했다. 저장소의 `scripts/ci/statecharts_tlc.py`가 6개 모두 기대와 일치하는 것을 확인했다.

`eee0b4584b`의 모델에 두 검증 규칙만 추가한 수정 전 실행은 RED였다. 두 번의 `Tick` 뒤 30초 안내가 0건이어서 `NoticesBeforeNextDeadline`이 깨졌다. `Tick` 세 번 뒤 `CapRetain`과 `Tell`을 거쳐 지연 안내 0건·보관 안내 1건인 상태에 머무르는 실행은 `DueNoticeSettles`를 위반했다. 같은 두 규칙이 `SkipNotices`에서도 RED이고 수정 모델의 `After`는 GREEN이다.

| cfg | 바꾼 상수 | 깨진 규칙 |
| --- | --- | --- |
| [After](PreKeyHoldCapAfter.cfg) | — | 없음 |
| [Before](PreKeyHoldCapBefore.cfg) | `Cap = FALSE`(main) | `HeldFrontLeaves` |
| [TurnRuns](PreKeyHoldCapTurnRuns.cfg) | 턴 중에도 시계가 감 | `ClockCountsOnlyAbnormal`, `RetainOnlyAtCap` |
| [RestartResets](PreKeyHoldCapRestartResets.cfg) | 재시작이 시계를 0으로 | `DueNoticeSettles`, `HeldFrontLeaves` |
| [NoRevoke](PreKeyHoldCapNoRevoke.cfg) | 보관이 grant를 회수하지 않음 | `NoSendAfterRetain` |
| [SkipNotices](PreKeyHoldCapSkipNotices.cfg) | 안내가 밀려도 다음 기한과 상한 처리 진행 | `NoticesBeforeNextDeadline`, `DueNoticeSettles` |

INVARIANT `NoticesBeforeNextDeadline`은 2분과 상한을 각각 넘기기 전에 이전 지연 안내가 이행되었는지 확인한다. PROPERTY `DueNoticeSettles`는 기한에 도달한 안내의 이행이나 보류 종료를 요구한다. 기존 규칙도 모든 cfg에서 계속 검사한다.

## 모델 밖

- 이미 키 단계에 들어간 head(`head_injection`)는 상한으로 꺼내지 않는다. 그 leaf가 키 없이 끝나 다시 보류되면 다음 tick에서 보관된다.
- provider에서 활성 턴의 증거를 읽는 과정은 모델 밖이다. 보류 선두를 감시하던 중 활성 턴을 확인하면 pane 직접 입력으로 시작한 턴도 시계를 멈춘다. 일반 `Blocked` 화면에서는 기존 에피소드가 계속된다.
- 장애 복구 중 지나간 기한과 안내 전송 재시도는 모델 밖이다. `Restart`는 기한을 지나지 않는 재시작에서 시계와 단계의 보존을 검사한다. 여러 기한을 놓친 뒤 새 안내를 청구할 때 런타임의 `claim_hold_notice`는 가장 최근 안내 기한을 적용한다. 상한을 넘겼으면 보관과 보관 안내 경로가 먼저 실행된다.
