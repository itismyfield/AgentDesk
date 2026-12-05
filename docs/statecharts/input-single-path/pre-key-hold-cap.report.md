# 키 전 보류 10분 상한 상태 차트 — #8459 S3

코드 기준: main `84678bfa2d` + #8459 S3 커밋. 지연 안내(30초·2분) 순서는 S2 시험 소관이라 모델에 없다.

- `Tick`·`CapRetain`은 `readiness_hold.rs`의 `front_due`(시작+600초)와 `retain_capped_front`(KnownNotSent, 안내 1회, `revoke_front`)에 대응한다. grant는 기존 보류에도 타이머를 건다.
- `TurnStarts`: `start_clock`·`held_watch.rs` `observe_front`의 `Screen::ActiveTurn` → `end_episode_for_turn`
- `TurnEnds`가 `unproven`으로 갈 때 `observe_front`는 보류가 없는 상태에서 `Unknown` 뒤 `Unknown` 또는 `Gone`을 읽으면 `keep_episode`와 `arm_deadline`을 실행한다. `Blocked`는 시계를 그대로 둔다.
- `HeldFrontLeaves`의 `unproven` 진입점에는 예약 전 `NotSent`도 포함된다. 별도 보류가 없는 현재 선두는 `keep_pre_reserve_episode`로 grant의 시작 시각을 저장하고 drive에서 `arm_deadline`을 다시 건다. observer 재시도와 재시작에도 같은 상한을 사용한다.
- `Restart`는 grant를 잃어도 보류 시작 시각을 유지한다. `boot_tick`은 부팅 시점에 이미 상한에 닿은 보류를 표시하고, 그 보류의 상한 보관은 첫 판독 판단(`FirstRead`)까지 보류한다. `ActiveTurn`은 대기 에피소드를 끝내고, 계속 대기해야 한다는 판독은 저장한 시작 시각으로 상한을 다시 적용한다. pane 판독 전에 끝난 handoff나 다른 기한에서 발생한 tick에도 같은 보류 조건을 적용한다.

TLC 1.7.4에서 5개 cfg 모두 `expected.tsv`와 일치했다. After는 GREEN이다. BootSplit은 `RetainAfterRead`·`RetainNotInTurn`·`RetainOnlyAtCap`, Before(`Cap=FALSE`)는 `HeldFrontLeaves`, TurnRuns(`TurnStops=FALSE`)는 `ClockCountsOnlyAbnormal`·`RetainOnlyAtCap`, NoRevoke(`Revoke=FALSE`)는 `NoSendAfterRetain`이 RED다.
