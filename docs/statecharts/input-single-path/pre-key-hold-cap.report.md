# 키 전 보류 10분 상한 상태 차트 — #8459 S3

코드 기준: main `84678bfa2d` + #8459 S3 커밋. 지연 안내(30초·2분) 순서는 S2 시험 소관이라 모델에 없다.

- `Tick`·`CapRetain`은 `readiness_hold.rs`의 `front_due`(시작+600초)와 `retain_capped_front`(KnownNotSent, `revoke_front`)에 대응한다. 사람 입력은 `Tell`에서 재전송 안내를 한 번 등록한다. 자동 HTTP start는 원본의 출처와 실패 영수증을 보존하고 재전송 안내를 생략한다.
- `TurnStarts`: `start_clock`·`held_watch.rs` `observe_front`의 `Screen::ActiveTurn` → `end_episode_for_turn`
- `TurnEnds`가 `unproven`으로 갈 때 `observe_front`는 보류가 없는 상태에서 `Unknown` 뒤 `Unknown` 또는 `Gone`을 읽으면 `keep_episode`와 `arm_deadline`을 실행한다. `Blocked`는 시계를 그대로 둔다.
- `HeldFrontLeaves`의 `unproven` 진입점에는 예약 전 `NotSent`도 포함된다. 별도 보류가 없는 현재 선두는 `keep_pre_reserve_episode`로 grant의 시작 시각을 저장하고 drive에서 `arm_deadline`을 다시 건다. observer 재시도와 재시작에도 같은 상한을 사용한다.
- `Restart`는 grant를 잃어도 보류 시작 시각을 유지한다. `boot_tick`은 부팅 시점에 이미 상한에 닿은 보류를 표시하고, 그 보류의 상한 보관은 첫 판독 판단(`FirstRead`)까지 보류한다. `ActiveTurn`은 대기 에피소드를 끝내고, 계속 대기해야 한다는 판독은 저장한 시작 시각으로 상한을 다시 적용한다. pane 판독 전에 끝난 handoff나 다른 기한에서 발생한 tick에도 같은 보류 조건을 적용한다.
- [부팅 분류 차트](restart-held-readiness.chart.mmd)의 `BootIdle`은 입장 영수증이 같은 원본의 미시도 KnownNotSent 보관을 가리키고 안내와 영수증 의무가 끝난 경우다. 이 판정은 원장을 그대로 읽는다. 미확정 Opaque, 결과 불명 시도 또는 남은 의무가 있으면 복구 큐에 계속 포함한다.

TLC 1.7.4에서 5개 cfg 모두 `expected.tsv`와 일치했다. After는 GREEN이다. BootSplit은 `RetainAfterRead`·`RetainNotInTurn`·`RetainOnlyAtCap`, Before(`Cap=FALSE`)는 `HeldFrontLeaves`, TurnRuns(`TurnStops=FALSE`)는 `ClockCountsOnlyAbnormal`·`RetainOnlyAtCap`, NoRevoke(`Revoke=FALSE`)는 `NoSendAfterRetain`이 RED다.

## Claude 콜드 첫 입력 (#8652)

Claude의 tmux 첫 입력은 키를 보내기 전에 pane 식별을 관측할 수 없으면 원본과 첫 기한을 유지한다. `readiness_holds[].cold_pane`은 실행과 응답 소스, 이미 관측한 경우의 물리 pane epoch를 보존한다. watch가 같은 실행의 pane을 확인한 뒤 원본이 다시 예약된다. V2의 `place`와 `bind_target`이 재예약 시 실행·응답 소스와 물리 pane을 각각 대조한다.

`Deliver`는 키를 시도한 뒤 결과가 불명인 `write-uncertain` 상태도 모델링한다. `UncertainWasKeyed`와 `OneDelivery`는 이 경로의 키 시도가 한 번이고 후속 grant가 같은 원본을 다시 보낼 수 없음을 확인한다. `cold_claude_first_input_waits_for_the_same_execution`은 tmux 판독 장애, 이전 pane의 회복, 기한 만료, 실행 교체, Enter 응답 유실을 큐 소유자 경계에서 재현한다.
