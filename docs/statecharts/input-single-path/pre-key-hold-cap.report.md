# 키 전 보류 10분 상한 상태 차트 — #8459 S3

코드 기준: main `84678bfa2d` + #8459 S3 커밋. 지연 안내(30초·2분) 순서는 S2 시험 소관이라 모델에 없다.

- `Tick`·`CapRetain`: `readiness_hold.rs` `front_due`(시작+600s) → `retain_capped_front`(KnownNotSent, 안내 1회, `revoke_front`)
- `TurnStarts`: `start_clock`·`held_watch.rs` `observe_front`의 `Screen::ActiveTurn` → `end_episode_for_turn`
- `TurnEnds`→unproven: `observe_front` 보류 없음+`Unknown` → `keep_episode`+`arm_deadline` (`Blocked`는 시계 불변)
- `Restart`: grant만 사라지고 보류 시작 시각은 큐 파일에 남음. 꺼진 동안 상한을 넘긴 보류는 `boot_tick`이 에피소드를 끝내 drive의 첫 읽기가 다시 잰다. 뮤턴트 `BootRetain`·`SplitRetain`: 부팅 즉시 보관, 한 tick이 OFF 10초 기한으로 ON 보관

TLC 1.7.4 5/5 기대 일치: After GREEN, BootSplit `RetainOnlyAtCap`·`RetainNotInTurn` RED, Before(`Cap=FALSE`) `HeldFrontLeaves` RED, TurnRuns(`TurnStops=FALSE`) `ClockCountsOnlyAbnormal`·`RetainOnlyAtCap` RED, NoRevoke(`Revoke=FALSE`) `NoSendAfterRetain` RED.
