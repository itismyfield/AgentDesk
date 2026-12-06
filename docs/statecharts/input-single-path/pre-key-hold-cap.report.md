# 키 전 보류 10분 상한 상태 차트 — #8459 S3

코드 기준: main `84678bfa2d` + #8459 S3 커밋. 지연 안내(30초·2분) 순서는 S2 시험 소관이라 모델에 없다.

- `Tick`·`CapRetain`은 `readiness_hold.rs`의 `front_due`(시작+600초)와 `retain_capped_front`(KnownNotSent, 안내 1회, `revoke_front`)에 대응한다. grant는 기존 보류에도 타이머를 건다.
- `TurnStarts`: `start_clock`·`held_watch.rs` `observe_front`의 `Screen::ActiveTurn` → `end_episode_for_turn`
- `TurnEnds`가 `unproven`으로 갈 때 `observe_front`는 보류가 없는 상태에서 `Unknown` 뒤 `Unknown` 또는 `Gone`을 읽으면 `keep_episode`와 `arm_deadline`을 실행한다. `Blocked`는 시계를 그대로 둔다.
- `HeldFrontLeaves`의 `unproven` 진입점에는 예약 전 `NotSent`도 포함된다. 별도 보류가 없는 현재 선두는 `keep_pre_reserve_episode`로 grant의 시작 시각을 저장하고 drive에서 `arm_deadline`을 다시 건다. observer 재시도와 재시작에도 같은 상한을 사용한다.
- `Restart`는 grant를 잃어도 보류 시작 시각을 유지한다. `boot_tick`은 부팅 시점에 이미 상한에 닿은 보류를 표시하고, 그 보류의 상한 보관은 첫 판독 판단(`FirstRead`)까지 보류한다. `ActiveTurn`은 대기 에피소드를 끝내고, 계속 대기해야 한다는 판독은 저장한 시작 시각으로 상한을 다시 적용한다. pane 판독 전에 끝난 handoff나 다른 기한에서 발생한 tick에도 같은 보류 조건을 적용한다.

TLC 1.7.4에서 5개 cfg 모두 `expected.tsv`와 일치했다. After는 GREEN이다. BootSplit은 `RetainAfterRead`·`RetainNotInTurn`·`RetainOnlyAtCap`, Before(`Cap=FALSE`)는 `HeldFrontLeaves`, TurnRuns(`TurnStops=FALSE`)는 `ClockCountsOnlyAbnormal`·`RetainOnlyAtCap`, NoRevoke(`Revoke=FALSE`)는 `NoSendAfterRetain`이 RED다.

## Claude 콜드 첫 입력 (#8652)

`PreKeyHoldCap`의 시간은 논리 틱이다. 콜드 입력은 큐 정책에 따라 기존 readiness 기한 또는 기존 staged cap을 사용한다. 아래 코드 좌표는 #8652 구현 기준이다.

| 모델 전이 | 코드 좌표와 콜드 입력에서의 의미 |
| --- | --- |
| `Init` / `Tick` | `src/services/turn_orchestrator/queued_head/v2/retained.rs:202`의 증명 있는 보류가 원본과 기한을 보존한다. `src/services/turn_orchestrator/queued_head/v2/readiness_hold.rs:477`이 최초 기한을 기록하고 `src/services/discord/queue_io/input_owner/drive.rs:191`이 그 기한까지 기다린다. |
| `TurnStarts` / `TurnEnds` | 기존 화면 관측 및 에피소드 정책은 `src/services/discord/queue_io/input_owner/held_watch.rs:241`, `src/services/turn_orchestrator/queued_head/v2/readiness_hold.rs:164`와 `:173`에 있다. 콜드 식별 probe의 결과는 `Unknown`, `Ready`, `Gone`이다. |
| `Proven` | `src/services/claude_tui/owner_input/cold_pane.rs:48`의 probe가 실행 nonce 및 관측 epoch를 검증한다. `src/services/discord/queue_io/input_owner/held_watch.rs:241`이 같은 선두와 직전 turn의 해제를 확인하고 `:228`에서 기존 drive를 깨운다. |
| `Grant` | `src/services/discord/queue_io/input_owner/drive.rs:259`가 현재 선두를 grant하고 `src/services/turn_orchestrator/queued_head/v2.rs:302`가 예약 시 콜드 보류의 실행과 source를 대조한다. |
| `Deliver` | `src/services/turn_orchestrator/queued_head/v2/attempt.rs:160`과 `src/services/turn_orchestrator/queued_head/v2/readiness_hold.rs:392`에서 epoch와 기한을 확인한다. `src/services/claude_tui/busy_inject/stash.rs:91`에서 키 시도를 기록한다. 적용 결과가 불명이면 `src/services/discord/queue_io/input_owner/effect.rs:178`의 기존 정산으로 들어간다. `src/services/claude_tui/owner_input.rs:605`은 첫 키 시도 후 보류 증명을 만들지 않는다. |
| `CapRetain` | `src/services/turn_orchestrator/queued_head/v2/retained.rs:89`에서 기한을 판단한다. `src/services/turn_orchestrator/queued_head/v2/readiness_hold.rs:312`가 staged cap에서 원본을 retain하고 grant를 철회한다. 기존 readiness 기한의 refuse는 같은 파일 `:246`이다. |
| `Tell` | `src/services/discord/queue_io/input_owner/notice.rs:8`이 기한 정산에서 생긴 안내 의무를 기존 outbox로 보낸다. |
| `Restart` / `FirstRead` | `src/services/turn_orchestrator/queued_head/v2/retained.rs:84`가 부팅 시 보류를 읽고 `src/services/turn_orchestrator/queued_head/v2/readiness_hold.rs:199`가 첫 판독까지 저장된 에피소드의 cap을 보존한다. `src/services/discord/queue_io/input_owner/held_watch.rs:241`에 기존 첫 판독 처리가 있다. |

| 진입점 | 좌표 |
| --- | --- |
| tmux 최초 제출과 fixture | `src/services/claude/first_input.rs:54`, `:70`, `:125` |
| Herdr 공용 제출 어댑터 | `src/services/claude/herdr_turn/first_input.rs`의 `submit_owned`, `src/services/discord/queue_io/input_owner/effect.rs:309` |
| 물리 식별 첫 관측과 첫 키 직전 재관측 | `src/services/claude_tui/owner_input/cold_pane.rs:15`, `src/services/claude_tui/owner_input.rs:114`, `:710` |
| 시작 대화상자 및 본문 제출의 오류 전달 | `src/services/claude_tui/input/draft_hold.rs:127`, `src/services/claude_tui/guarded_outcome.rs:128`, `:296`, `src/services/claude_tui/busy_inject/stash.rs:58` |
| 미전송 증명 정산과 watch 등록 | `src/services/discord/queue_io/input_owner/cold.rs:10`, `src/services/discord/queue_io/input_owner/effect.rs:117`, `:166` |
| 주기 재관측과 같은 실행으로 재진입 | `src/services/discord/queue_io/input_owner/drive.rs:166`, `src/services/discord/queue_io/input_owner/held_watch.rs:152`, `src/services/discord/router/message_handler/provider_dispatch/owner_input.rs:1450`, `src/services/discord/router/message_handler/provider_dispatch/owner_input/cold_retry.rs:7`, `src/services/claude/first_input.rs:83` |
| 최초 기한 유지, 만료 및 안내 | `src/services/turn_orchestrator/queued_head/v2/readiness_hold.rs:477`, `:298`, `src/services/discord/queue_io/input_owner/drive.rs:191`, `src/services/discord/queue_io/input_owner/notice.rs:8` |

- 수정 전 `cold_claude_identity_hold` FAIL (GCP `i8652-red`, `089efed8020260d6b3f022cebb34d2345ea50e9d`). 첫 행의 원본이 `Unknown`에 남고 readiness 기한이 없었다.
- 수정 후 TLC `PreKeyHoldCapAfter.cfg` PASS. 116개 생성, 36개 고유 상태. `OneDelivery`, `NoSendAfterRetain`과 첫 키 이후 결과 불명 상태의 단일 키 시도 및 자동 재전송 부재를 확인했다.
- 수정 후 GCP `i8652-c` workspace check와 `i8652-t` 표적 시험 모두 PASS (`e945650088864a7b403c66dcd646ecfa565e1d32`). 시험은 보류 중 키·안내 의무 0건, 같은 실행의 회복 후 원본 1회, 기한 만료 시 안내 의무 1건, Enter 결과 불명 후 재전송 0회를 확인했다.
- 리뷰 보강 후 GCP `i8652-t` PASS (`6796e8afda1b782a8aaa8e176e8eadd5eabf322e`, `test -p agentdesk --lib cold_claude_identity_hold`). `src/services/discord/router/message_handler/provider_dispatch/owner_input_stop_gate_tests.rs:302`에서 운영 drive와 `execute_owned` → `execute_front`를 사용한다. 보류에 저장된 SID·transcript·nonce, 같은 실행의 1회 전달, nonce 교체 시 키 0회와 원본·기한 유지까지 확인했다. 만료 행은 owner tick을 호출해 안내 의무를 확인한다.
- TLC 실행 범위는 정상 정책의 `PreKeyHoldCapAfter.cfg`다. 반례 구성 4개의 재실행 결과는 없다.
- 배포 후 승인된 새 채널에서 첫 입력을 한 번 보내고, AgentDesk HTTP API에서 원본의 보류 레코드 `readiness_holds[].cold_pane.attempt.target.execution_nonce`를 확보한다. 원본 1회 전달과 미전달 안내 0건을 같은 입력에 대조한다. 보류 레코드를 포착하지 못한 경우에는 실기에서 해당 분기 적중을 확인하지 못했다고 기록한다.
