# 완료된 유휴 턴의 inflight 정리
<!-- doc-path-refs: removed src/services/discord/health/recovery/stall_watchdog_task.rs src/services/discord/health/recovery/watchdog_pass.rs -->
<!-- doc-path-refs: removed src/services/discord/health/recovery/watchdog_pass/completed_idle.rs src/services/discord/recovery_engine/o_delivery_progress.rs -->
<!-- doc-path-refs: removed src/services/discord/inflight/clear_store/snapshot.rs src/services/discord/live_bridge.rs src/services/discord/router/message_handler/foreign_row.rs -->

Refs #8656

## 진입점 전수표

| 경로 | 운영 진입점 | 대상 전이 |
|---|---|---|
| Watchdog | `src/services/discord/runtime_bootstrap/framework_setup.rs:166` → `src/services/discord/health/recovery/stall_watchdog_task.rs:12` | 초기 기동, 30초 주기, 알림에서 같은 pass를 실행한다. 완료 행 판정은 `src/services/discord/health/recovery/watchdog_pass.rs:288`에서 기존 나이 관문 전에 실행된다. |
| Foreign row | `src/services/discord/router/message_handler/intake_turn.rs` → `src/services/discord/router/message_handler/foreign_row.rs:92` | claim 반환과 선두 재등록이 성공하면 같은 watchdog 알림을 깨운다. Headless Conflict의 입력 보유 계약은 이 전이의 대상 밖이다. |
| 늦은 종료 프레임 | [T3 이전 tmux watcher](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/discord/tmux_watcher.rs#L839), [T3 이전 tmux watcher](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/discord/tmux_watcher.rs#L879) → [T3 이전 terminal relay plan](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/discord/tmux_watcher/terminal_relay_plan.rs#L198) | 읽을 때 확보한 파일 식별자와 세대, 프런티어 reset 번호, 소비 범위를 비교한다. 일치하는 종료 프레임만 기존 `SkipAlreadyCommitted` 판정을 통해 전송·종료 처리 전에 소비한다. |
| 재개 | `src/services/discord/queue_io/input_owner/closed.rs:42` → `src/services/discord/queue_io/backstop.rs:236`, `src/services/discord/queue_io/backstop.rs` | 행 정리 뒤 즉시 kickoff한다. 설치된 owner는 `src/services/discord/queue_io/input_owner/drive.rs:109`에서 기존 선두를 다시 제안한다. |

`run_stall_watchdog_pass`와 `foreign_row::admit`의 나머지 직접 호출은 시험이다. terminal planner의 추가 호출은 기존 테스트 지원 경로와 회귀 시험에 있다.

## 모델 전이와 코드 좌표

| 전이 | 코드 |
|---|---|
| `ObserveIdle` | 기존 host 생존 증거 `src/services/discord/health/session_enrichment.rs`, `src/services/discord/host_liveness.rs:29`. mailbox·watcher 재확인 `src/services/discord/health/recovery/watchdog_pass/completed_idle.rs:147`. 종료 범위 `src/services/tui_o/writer/input_facts.rs:622`, `src/services/discord/turn_presence/activity/closed_boundary.rs:40`, `src/services/discord/health/recovery/watchdog_pass/completed_idle.rs:166`. |
| `HoldFront` | `src/services/discord/router/message_handler/foreign_row.rs:92`, `src/services/discord/live_bridge.rs:272`. 선두는 durable row의 create 거부 뒤 큐에 남는다. |
| `DeliveryThroughEnd`, `RecordReceipt` | `src/services/discord/health/recovery/watchdog_pass/completed_idle.rs:59`, `src/services/discord/health/recovery/watchdog_pass/completed_idle.rs:84`. O는 `src/services/discord/recovery_engine/o_delivery_progress.rs`의 `o_delivered_through`로 게시 대기·소스 캡처를 확인한다. 그 외에는 전체 본문과 현재 세대의 durable 전달 범위를 확인한다. |
| `ClearInflight`, `End` | `src/services/discord/health/recovery/watchdog_pass/completed_idle.rs:87`, `src/services/discord/health/recovery/watchdog_pass/completed_idle.rs:112` → `src/services/discord/inflight/clear_store/snapshot.rs:155`. 전환 락에서 종료 증거를 재확인하고 행의 nonce 및 save generation을 비교한다. `DrainRestart`는 앞선 세대와 확정된 receipt를 요구한다. |
| `WakeNext`, 두 번째 `Start` | `src/services/discord/health/recovery/watchdog_pass/completed_idle.rs:135`, `src/services/discord/queue_io/backstop.rs`, `src/services/discord/queue_io/input_owner/drive.rs:122`. |
| `LateTerminal` | [T3 이전 rowless delivery authority](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/discord/tmux_watcher/rowless_delivery_authority.rs#L12), [T3 이전 terminal relay plan](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/discord/tmux_watcher/terminal_relay_plan.rs#L198). 정리 CAS 결과와 프레임 수락이 같은 슬롯 경계에서 만난다. 후속 행이 이미 설치된 경우에도 확정 범위의 재생만 무효로 소비한다. |

## 검증

`ThreadIngressTerminalWatcherIdle` · 범주 ⑥ TLC. TLC 1.7.4에서 WatcherIdle 72개 상태, 기존 G 58개, GRestart 144개, BridgeControl 23개 상태를 확인했다. 네 cfg 모두 종료 코드 0이다. `KeepsUndelivered`, `SuccessorProtected`, `ExactlyOneReply`, `LateSkipNeedsDelivery`, `DeliveredFrontProgress`와 cfg에 명시한 나머지 속성을 검사했다. 파일 세대와 범위의 비교는 모델의 `covered`로 추상화한다. 60초 상한은 PG 회귀 시험에서 측정한다.

`completed_idle_row_releases_front_after_terminal_delivery_pg` · 범주 ① 실제 사고 회귀. 기존 fixture의 임시 PG와 실제 큐 owner drive를 사용한다. 시작 경계에서는 시험용 provider 효과를 사용한다. 기준판 `37c3acc69c45a003fd450e18bad656f1508b3a0f`는 큐 시작 단언까지 같은 시험을 포함한다. 수정판은 후속 행 설치 뒤 같은 프레임을 두 번 처리해 전송·최종화 경로로 진입하지 않는지도 확인한다.

운영 DoD 증거는 배포 시각부터 24시간을 대상으로 별도 기록한다. 채널별 `inflight leak suspected … completed-stale` 이후 같은 채널의 `QUEUE_STUCK` 건수와 관측 구간을 남긴다. 목표는 0건이다.

GCP 검증 결과는 기준판 `i8656-red`의 60초 큐 시작 단언 FAIL, 수정판 `i8656-t`의 1건 PASS·0건 무시, `i8656-c`의 workspace lib·tests 검사 성공이다. 기준판의 O 응답 fixture 작업도 30초 제한에 도달했으며, 큐 시작 단언은 60초까지 계속 실행된 뒤 실패했다.

리뷰 보강은 본문이 없는 행에서 전달 증거를 얻지 못하면 기존 #3629 나이 관문으로 넘긴다. O의 명시적 전달 대기 증거가 있는 행은 보존한다. 기존 빈 고아 PG 시험은 범주 ① 회귀로 보강했으며, 네이티브 종료 증거가 있는 비-O 행과 O 소스가 미등록된 행을 확인한다. 큐 재개 PG 시험은 O와 비-O의 전달 위치 지연·확정을 모두 실행한다.
