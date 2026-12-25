<!-- doc-path-refs: removed src/services/discord/router/message_handler/intake_turn/stale_dispatch_guard.rs -->
<!-- doc-path-refs: removed src/services/discord/tui_direct_pending_start.rs -->
<!-- doc-path-refs: removed src/services/discord/relay_recovery/apply.rs -->
<!-- doc-path-refs: removed src/services/claude_tui/readiness/compact.rs src/services/discord/turn_bridge/finalize_epilogue.rs -->
<!-- doc-path-refs: removed src/services/discord/turn_finalizer/completion_admission_actor.rs src/services/discord/turn_finalizer/reconcile.rs -->
<!-- doc-path-refs: removed src/services/turn_orchestrator/followup/mod.rs -->
# Input owner drive liveness
<!-- doc-path-refs: removed src/services/discord/health/recovery/watchdog_pass.rs -->

기준은 #8422 m2 `c7ad3ff2e1f550c4a050067d4c0131257bf668a6`이다. 입력 모델군의 [InputDriveRecheck](InputDriveRecheck.tla)는 `InputPath`의 queue/head와 `InputOwnership`의 wake/grant 경계를 한 원본에 투영한다. 기존 cfg의 과거 동작과 뮤턴트 계약은 각각의 원래 명세에 남겨 둔다. 아래 매트릭스는 이번 레그에서 등록한 cfg 전부다.

## 진입점 전수표

`git grep -n`을 기준 SHA의 `src`에서 실행했다. `hold_front|hold_readiness|hold_identity|hold_not_sent|enter_retry_wait|prefer_person|RetryWaitCause`, `held_watch::|arm_deadline|owner_wake|owner_input_wake|wake_installed_owner|session_transition_completion|schedule_deferred_idle_queue_kickoff|QueueEligible`를 찾고, 같은 모듈의 비수식 호출과 포트·kickoff·이벤트 발행 경로를 추적했다. 테스트와 비 Unix 무동작 분기는 진입점에서 제외했다.

| 경계 | 기준 코드 | 모델 입력과 값 범위 |
| --- | --- | --- |
| 새 V2 원본 수락과 합성 시작 | `src/services/discord/queue_io/input_owner/ingress.rs:429-467`, `src/services/discord/queue_io/input_owner/start.rs:56-77`, `src/services/discord/router/message_handler/provider_dispatch/owner_input/native_input.rs:211`, `src/services/discord/queue_io/input_owner/routine.rs`, `src/services/routines/agent_executor/owner_input.rs:195-203,352` | `original` ∈ {items, head, delivered, removed}. 최초 수락 pass는 이미 시작되었고 뒤따른 수락·외부 wake들은 합쳐진다. |
| wake 포트, 실행 소유권, 도중 wake, 종료 직전 wake | `src/services/discord/router/ports.rs:17`, `src/services/discord/router_ports.rs:57`, `src/services/discord/router/message_handler/provider_dispatch/owner_input.rs:679-703`, `src/services/discord/queue_io/input_owner/drive.rs:64-98,123-128` | `wake` ∈ BOOLEAN. 같은 lane에서 직렬 실행한다. `hints` ∈ 0..2로 reset과 wake 중첩을 확인한다. |
| 재시작 seed/boot·writer placement 보류, 재검사 wake | `src/services/discord/router/message_handler/provider_dispatch/owner_input.rs:190-222,1071-1109,1125-1167`, `src/services/discord/queue_io/input_owner/restart_gate.rs:133`, `src/services/discord/runtime_bootstrap/queued_recovery.rs:57,342`, `src/services/discord/queue_io/input_owner/recovery.rs:8-43` | `held` ∈ BOOLEAN. 앞 원본을 계속 관찰하고 외부 publish가 빠진 경우를 포함한다. |
| target 판정, 합성 입력이 busy에서 대기, Person busy 준비, 늦은 start unwind | `src/services/discord/queue_io/input_owner/target.rs:63-102`, `src/services/discord/router/message_handler/provider_dispatch/owner_input.rs:224-323,772-928,952-969,1220-1235,1293-1305,1454-1511,1749-1751`, `src/services/discord/router/message_handler/provider_dispatch/owner_input_start_wait.rs:39-129`, `src/services/discord/router/message_handler/intake_turn/owned_busy.rs:29-91,95-202,204-267,320-390,454-499` | `hostReady` ∈ BOOLEAN. 호스트의 현재 turn·source·readiness 근거와 경로의 전달 자격을 투영한다. 모형은 지속된 준비의 경우를 확인한다. 화면 데이터는 모델 입력에 없다. |
| 준비·effect 보류와 화면 fast path arm | `src/services/discord/queue_io/input_owner/effect.rs:111-152,184-218,242-265,275-283`, `src/services/discord/queue_io/input_owner/effect/claude.rs:93-105`, `src/services/discord/queue_io/input_owner/effect/codex.rs:71,182`, `src/services/discord/router/message_handler/intake_turn/owned_busy.rs:85,388,492-499`, `src/services/discord/router/message_handler/provider_dispatch/owner_input.rs:208,963,1075,1090,1101,1229`, `src/services/discord/router/message_handler/provider_dispatch/start_failure.rs:472-509` | `probe` ∈ BOOLEAN. Handoff cfg에서 선택적 힌트이며 armed probe가 없는 추적을 포함한다. |
| watch arm 슬롯, probe 없는 종료, snapshot 변경, wake, 직접 watcher 연결 | `src/services/discord/queue_io/input_owner/held_watch.rs:63-70,92-112,113-158,162-168`, `src/services/discord/queue_io/input_owner/drive.rs:113-116`, `src/services/discord/router/message_handler/intake_turn/owned_busy.rs:499` | Arm과 ProbeWake는 선택적이다. guard가 해제된 뒤 watch를 아예 쓰지 않는 경로를 TLC에서 탐색한다. |
| 보류 저장, 헤드 상태와 grant 거절, milestone 뒤 다시 보이는 front | `src/services/turn_orchestrator/queued_head/v2.rs:152-177,417-425,465-479,548-570`, `src/services/turn_orchestrator/queued_head/v2/retained.rs:44-93,96-150`, `src/services/turn_orchestrator/queued_head/v2/readiness_hold.rs:29-154`, `src/services/turn_orchestrator/queued_head/v2/claude_handoff.rs` (T3 이전 179–237행), `src/services/discord/queue_io/input_owner/claude_handoff.rs` | `ownerGate` ∈ BOOLEAN. NoGrant는 close/effort gate를, Head는 권한 있는 settlement가 같은 원본을 다시 items로 넘기는 경우를 나타낸다. 기존 키 전송 불확실 상태나 우선순위 변경은 기존 명세의 책임이다. |
| 영속 retry wait, 재관찰 증명과 root recovery release | `src/services/discord/router/message_handler/provider_dispatch/owner_input/preclaim_wait.rs:27-45`, `src/services/discord/router/message_handler/provider_dispatch/start_failure.rs:419-425,471-510`, `src/services/turn_orchestrator/queued_head/v2/retry_wait.rs:19-124,166-169,189-209`, `src/services/discord/recovery_engine/herdr_reader.rs:319-326` | `retryArmed` ∈ BOOLEAN. RetryWait는 유효한 조기 해제 근거를 얻을 수 있으나 기존 proof/deadline wake가 전달되지 않는 경우를 포함한다. 실제 due가 성공적으로 소비되면 기존 경로도 진행할 수 있다. |
| 외부 deadline arm / 현재 drive deadline 예약과 종료 | [보류 기한 설정](https://github.com/itismyfield/AgentDesk/blob/c7ad3ff2e1f550c4a050067d4c0131257bf668a6/src/services/discord/queue_io/input_owner/held_watch/readiness.rs#L11-L46), [기준 SHA의 `settle_due`](https://github.com/itismyfield/AgentDesk/blob/c7ad3ff2e1f550c4a050067d4c0131257bf668a6/src/services/discord/queue_io/input_owner/recovery.rs#L49-L52), `src/services/discord/queue_io/input_owner/drive.rs:120-170,184-205` | `phase` ∈ {ready, waiting, stopped}. 기존 no grant / stalled / mailbox read error와 Held 종료는 외부 재실행을 기다린다. 제안의 `step` ∈ 1..4, `remaining` ∈ 0..schedule[step]이고 schedule은 ⟨1, 2, 5, 10⟩초다. |
| handoff journal의 자체 예약, restart·복구 보류의 독립 소유권 | `src/services/discord/queue_io/input_owner/claude_handoff.rs,331-421,423-480,521-545`, `src/services/discord/commands/effort_restart/recovery.rs:17`, `src/services/discord/router/message_handler/provider_dispatch/start_failure.rs:324-381` | journal의 약속·정리·타이머는 원래 lifecycle에서 처리한다. 원본을 재판정하는 scheduler에서는 gate 해제나 Wake로 투영한다. |
| 턴 종료의 publish, listener 및 queue kickoff 포트 | `src/services/discord/turn_completion_events.rs`의 `publish_queue_eligible_completion_event`, `src/services/discord/turn_finalizer/native_effects.rs`의 `NativeEffectPorts::wake`, `src/services/discord/turn_finalizer/completion_admission_actor.rs`, `src/services/discord/turn_finalizer/reconcile.rs`, `src/services/discord/queue_io/backstop.rs` | Wake가 타이머를 당기며 시작 단계로 되돌린다. native 쪽은 영수증·projection·lease와 원본 ACK 뒤에만 채널 owner가 Wake를 낸다. |
| 세션 전환 완료 및 thread lease 해제 | `src/services/discord/router/transition_wake.rs:17-38`, `src/services/session_resume.rs:346`, [T3 이전 tmux](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/discord/commands/effort_restart/tmux.rs#L80), `src/services/discord/router/message_handler/intake_turn/runtime_transition.rs:36-73`, [구 thread_guard_release · L178](https://github.com/itismyfield/AgentDesk/blob/c7ad3ff2e1f550c4a050067d4c0131257bf668a6/src/services/discord/router/intake_gate/thread_guard_release.rs#L178), `src/services/discord/tui_prompt_relay/session_rotation_settle.rs` | gate와 Wake는 별개로 움직인다. 반례는 전환 완료 후 wake가 없는 경우를 비롯한다. |
| 압축 시작·완료와 준비 재개 | `src/services/claude_tui/readiness/mod.rs:533`, `src/services/claude_tui/readiness/compact.rs:172-195`, [T3 이전 warm followup](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/claude_tui/hosting/warm_followup.rs#L117), [T3 이전 terminal token update](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/discord/tmux_watcher/terminal_token_update.rs#L28), [T3 이전 terminal commit epilogue](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/discord/tmux_watcher/terminal_commit_epilogue.rs#L548-L562) | hook/ledger·composer lock 해제가 준비 근거를 바꾼다. compact 내부 Notify는 compact worker용이다. owner가 받는 턴 완료의 Wake는 별도다. |
| Herdr 종료·서버 교체·동의 및 recovery kick | `src/services/discord/herdr_terminate/retired_wake.rs:46-52`, `src/services/discord/herdr_terminate.rs:444,623`, `src/services/discord/recovery_engine/herdr_server_replaced.rs:162`, `src/services/discord/router/herdr_consent.rs:267`, `src/services/discord/router/herdr_consent/custody.rs:274`, `src/services/discord/health/recovery.rs:190`, `src/services/discord/health/recovery/channel_runtime.rs`, [watchdog_pass.rs · L427](https://github.com/itismyfield/AgentDesk/blob/c7ad3ff2e1f550c4a050067d4c0131257bf668a6/src/services/discord/health/recovery/watchdog_pass.rs#L427), `src/services/discord/relay_recovery/apply.rs:162` | 기존 권한으로 해제된 뒤 선택적 Wake다. |
| deferred kickoff 및 fallback fan-in | `src/services/discord/queue_io/backstop.rs:214-248,328-384,425-440,786-857`, `src/services/discord/commands/text_commands.rs:54`, `src/services/discord/mailbox_finish.rs:255`, `src/services/discord/mailbox_ops.rs:287,360`, `src/services/discord/outbound/o_writer_io/agy.rs:152`, `src/services/discord/queue_exit.rs`, [intake의 지연 kickoff](https://github.com/itismyfield/AgentDesk/blob/c7ad3ff2e1f550c4a050067d4c0131257bf668a6/src/services/discord/router/intake_gate.rs#L1093), `src/services/discord/router/message_handler/intake_turn/stale_dispatch_guard.rs:66`, `src/services/discord/router/message_handler/provider_dispatch/owner_input/native_input.rs:63`, `src/services/discord/router/turn_start.rs`의 `release_mailbox_after_hosted_tui_busy_pre_submit`, `tmux_restart_handoff (T3 이전),550`, `src/services/discord/tui_direct_pending_start.rs`, `src/services/discord/tui_prompt_relay.rs:327`, `src/services/discord/tui_prompt_relay/bridge_gateway.rs:209` (removed), `src/services/discord/tui_prompt_relay/rehydration.rs`, `src/services/discord/turn_bridge/finalize_epilogue.rs:169,218`, `src/services/turn_orchestrator/followup/mod.rs:78`, [당시 초안 해제 후 두 kickoff 분기](https://github.com/itismyfield/AgentDesk/blob/c7ad3ff2e1f550c4a050067d4c0131257bf668a6/src/services/discord/turn_bridge/followup_requeue/draft_release.rs#L103-L111)(#9791에서 제거), `src/services/discord/turn_finalizer/cleanup.rs:108`, `src/services/discord/zombie_foreground_release.rs:334` | 설치된 owner이면 같은 wake 분기로 모인다. V1 fallback의 동작은 그 조건 그대로다. |
| 실제 전달, 취소·clear 뒤 빈 큐 | `src/services/discord/queue_io/input_owner/effect.rs:121-172`, `src/services/turn_orchestrator/queued_head/v2/retained.rs:96-150`, `src/services/turn_orchestrator/queued_head/v2/control.rs:197,387`, `src/services/discord/queue_io/input_owner/drive.rs:117-128` | `sends` ∈ 0..1. 의도적 제거를 별도 terminal로 둔다. 이미 admissible인 원본에 대한 외부 취소 경쟁은 이번 liveness 투영에 없다. |

[부작용 전수표와 구현 설계](drive-recheck.design.md)

## TLC

`QueueEventuallyDelivered`는 전달 자격이 풀린 queued 원본이 결국 전달된다는 PROPERTY다. 약한 공정성은 실행 가능한 판정과 초·deadline 진행에만 적용했다. 외부 Wake, 화면 힌트, host readiness 전이에 공정성을 부여하지 않으며, 준비 신호가 올 때까지의 시간을 이 모델이 보장하지 않는다. 각 Before에는 첫 판정이 멈추고 조건만 조용히 풀린 상태가 영속하는 반례가 있다. 기존 deadline이 제때 해제·깨운 경우는 별도 성공 가능한 경로다. After는 동일 조건에서 유일한 drive가 다시 진행하여 전달한다. 초 단위 모델은 실제 런타임의 스케줄링 및 전송 지연을 포함하지 않는다.

| 같은 경계의 cfg | Before | After |
| --- | --- | --- |
| InputDriveRecheckHandoff | RED `QueueEventuallyDelivered` | GREEN |
| InputDriveRecheckNoGrant | RED `QueueEventuallyDelivered` | GREEN |
| InputDriveRecheckRetryWait | RED `QueueEventuallyDelivered` | GREEN |
| InputDriveRecheckHead | RED `QueueEventuallyDelivered` | GREEN |

TLC 1.7.4, 8 cfg, 16 TLC 실행과 cfg별 공정성 검사 8건. Before 4건은 지정 PROPERTY만 실패하고 After 4건은 전부 통과했다. 안전 불변식 `EmptyHasNoWork`, `OneDelivery`, `NoDeliveryBeforeClear`, `TimerBound`는 전체 cfg에서 통과했다. 재현은 저장소 루트에서 아래 명령을 사용한다.

```sh
python3 scripts/ci/statecharts_tlc.py --base c7ad3ff2e1f550c4a050067d4c0131257bf668a6 \
  --jar ~/.cache/tla2tools/tla2tools.jar --jobs 2
```

## S4 채널 drive

채널당 한 drive가 mailbox에서 선두 원본과 세대, grant 차단 사유, 기존 due를 읽는다. 외부 wake는 즉시 재판정을 요청하고 backoff를 1초로 되돌린다. 자발 재판정은 1, 2, 5, 10초 간격으로 같은 grant와 claim 경로를 사용한다. 영속 retry wait는 기존 due 또는 관측으로 풀린다. 진행 중인 handoff의 due도 같은 drive에서 처리하며, 일시적인 tick 오류 뒤에는 5초 후 다시 정산한다.

mailbox commit은 drive의 관측을 갱신한다. 선두가 사라지면 이전 watch를 폐기하고 빈 큐에서 drive를 해제한다. actor 퇴역 시 진행 중인 handoff를 정산한 뒤 새 actor의 요청을 받는다. 관측한 보류가 120초 이어지면 원본 세대와 사유를 한 번 경고한다.

| 계약 | 검증 |
| --- | --- |
| writer 준비가 조용히 회복하면 선두 원본을 한 번 제출한다 | `held_front_rechecks_without_wake_or_arm` |
| 외부 wake는 자발 재판정 전에 선두 원본을 깨운다 | `an_external_wake_rechecks_a_held_front_before_the_timer` |
| writer 교체 중 처리한 보류 효과는 판정에 쓰인 세대에 귀속된다 | `hold_effects_run_once_per_writer_generation_even_when_the_writer_changes_mid_notice` |
| retry due는 host 준비와 독립적으로 소비된다 | [InputDriveRecheck](InputDriveRecheck.tla)의 `ExactDue`와 `QueueEventuallyDelivered` |
| 빈 drive가 종료되고 퇴역한 actor의 타이머가 새 actor에 영향을 주지 않는다 | [InputDriveLifecycle](InputDriveLifecycle.tla)의 `EmptyEventuallyStops`, `NoTimerWithoutLiveWork`, `NoForeignRequest` |

K05 Lifecycle의 [Before](InputDriveLifecycleBefore.cfg)는 마지막 host/route/dispatch lease 해제의 wake가 없어 `ReadyEventuallyJudged`를 위반한다(3회 TLC: 7.7초). [After](InputDriveLifecycleAfter.cfg)는 해제에서 등록한 요청을 worker 종료와 owner 인수 사이에도 잃지 않는다(3회 TLC: 8.6초, 위반 없음). 두 cfg만 검사했고 기대 목록 일치 2/2, `STEP_RC=0`이다. [제품 진입점](native-attribution.entrypoints.md#8997-k05--inputdrivelifecycle-booleans과-제품-진입점)에서 모델 전이를 실제 경계와 대조한다.

## #8323 외부 Claude 턴

검증한 실행의 전사에서 `Streaming` 또는 `UserSubmitted`가 확인되면 준비 기한을 닫고 미전송 원본을 선두에 둔다. 해당 전사에서 유휴 증거가 읽히면 drive를 한 번 깨운다. 감시 결과는 재판정 힌트다. 제출 직전에는 현재 grant, 전사 예약, 실행과 첫 키 권한을 확인한다.

~~~mermaid
stateDiagram-v2
  [*] --> 선두
  선두 --> 외부턴대기: 전사에서 진행 중인 턴 확인
  외부턴대기 --> 기한뒤대기: 준비 기한 도달
  외부턴대기 --> 유휴: 같은 실행의 유휴 기록
  기한뒤대기 --> 유휴: 같은 실행의 유휴 기록
  유휴 --> 재판정: 감시 또는 턴 종료 신호
  재판정 --> 권한: 현재 선두의 grant와 claim
  권한 --> 제출: 현재 전사와 첫 키 권한 확인
  외부턴대기 --> 폐기: 실행 교체 또는 clear
  기한뒤대기 --> 폐기: 실행 교체 또는 clear
  유휴 --> 폐기: 실행 교체 또는 clear
  재판정 --> 폐기: 실행 교체 또는 clear
  권한 --> 폐기: 실행 교체 또는 clear
~~~

여기서 `폐기`는 이전 관측의 권한을 없앤다. 교체 뒤 새 실행을 다시 읽는 경로는 표 위의 공통 진입점에 있다. 그림은 동일 상태에 머무르는 중첩 wake를 생략한다.

| 전이 | 코드 좌표 |
| --- | --- |
| `ConfirmExternalTurn` | `src/services/claude_tui/readiness/source.rs:39`의 현재 source, `src/services/claude_tui/readiness/watched.rs:142`의 시작 및 파일 검사와 상태 판정, [T3 이전 wait](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/claude_tui/readiness/wait.rs#L29)와 [T3 이전 preparation hold](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/claude_tui/input/preparation_hold.rs#L96)의 전달 |
| `PreparationDue` | `src/services/discord/queue_io/input_owner/effect.rs:119`의 확인된 턴 분류 및 기한 우회, `src/services/turn_orchestrator/queued_head/v2/retained.rs:175`의 기한 제거와 원본 정산, `src/services/turn_orchestrator/queued_head/v2/readiness_hold.rs:237`의 기한 처리 |
| `ObserveIdle` | `src/services/claude_tui/readiness/mod.rs:135`의 유휴 증거, `src/services/claude_tui/readiness/mod.rs:817`의 같은 실행 및 composer 관측, `src/services/claude_tui/readiness/watched.rs:71`의 유휴 증거 재확인 |
| `IdleWatchWake` | `src/services/discord/queue_io/input_owner/effect.rs:167`의 감시 등록, `src/services/discord/queue_io/input_owner/held_watch.rs:98`의 현재 감시 세대 및 선두 확인 |
| `TerminalWake` | `src/services/discord/turn_completion_events.rs:111`의 종료 발행, `src/services/discord/queue_dispatch/kickoff.rs:116`의 재판정 경계 |
| `GrantAfterIdle` | `src/services/discord/queue_io/input_owner/drive.rs:108`의 단일 실행과 `src/services/discord/queue_io/input_owner/drive.rs:232`의 grant, `src/services/discord/queue_io/input_owner/pump.rs:76`의 claim 예약 |
| `MoveSource` | `src/services/claude_tui/readiness/mod.rs:588`의 새 SessionStart와 clear 반영, `src/services/claude_tui/readiness/watched.rs:62`의 source·시작 세대·전사 파일 확인, [T3 이전 submission](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/claude_tui/input/submission.rs#L189)의 직전 예약 재확인 |
| `SubmitExternalFront` | [T3 이전 submission](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/claude_tui/input/submission.rs#L181)의 현재 전사 예약과 첫 키, `src/services/claude_tui/owner_input.rs:108`의 owner 승인·실행 확인, `src/services/turn_orchestrator/queued_head/v2/retained.rs:113`의 제출 정산 |

| 진입점 | 경로와 이 조각의 판정 |
| --- | --- |
| Discord 사람 | `src/services/discord/router/message_handler/intake_turn.rs:113` → `src/services/discord/queue_io/input_owner/ingress.rs:420`의 원본 수락 → 현재 실행에 맞는 leaf. 해당 warm leaf가 확인한 턴을 보존한다. |
| Discord 봇 | 같은 Discord 수락 경계에서 라우팅이 허용한 원본은 같은 owner와 leaf를 쓴다. 사람과 같은 원본 정산을 적용한다. `src/services/discord/queue_io/input_owner/origin.rs:40`, `src/services/discord/queue_io/input_owner/ingress.rs:420` |
| TUI 직접 턴 | 직접 입력의 기록 뒤 같은 전사의 터미널 증거가 감시를 깨운다. 직접 턴의 Discord 원본 ID를 요구하지 않는다. `src/services/discord/tui_direct_pending_start.rs`, `src/services/claude_tui/readiness/mod.rs:135` |
| Monitor·백그라운드 턴 | 같은 전사의 사용자 제출·스트리밍에서 유휴로 바뀌면 감시가 동작한다. 기존 Monitor 쪽 종료 wake도 동일 drive에서 합쳐진다. [T3 이전 terminal commit epilogue](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/discord/tmux_watcher/terminal_commit_epilogue.rs#L549), [T3 이전 terminal commit epilogue](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/discord/tmux_watcher/terminal_commit_epilogue.rs) |
| HTTP | 합성 입력을 수락하고 현재 실행이 Busy면 자체 턴을 기다린다. `src/services/discord/queue_io/input_owner/start.rs:56`, `src/services/discord/router/message_handler/provider_dispatch/owner_input.rs:264` |
| 예약 (제거 전) | 예약 원본의 수락과 owner wake를 사용했다. 예약 입력 경로는 #8710에서 제거됐다. 당시 첫 키 시한의 판정 경계는 `src/services/turn_orchestrator/queued_head/v2/readiness_hold.rs:273` |
| 루틴 | 루틴 원본의 수락·wake 및 종료 확인을 통과한다. 닫힌 루틴은 정산에서 종료 처리한다. `src/services/routines/agent_executor/owner_input.rs:183`, `src/services/turn_orchestrator/queued_head/v2/retained.rs:202` |
| Decision | 승인된 Decision은 자기 턴을 기다리고 기존 owner 정산을 따른다. `src/services/discord/queue_io/input_owner/origin.rs:34`, `src/services/discord/queue_io/decision_drain.rs:95`, `src/services/discord/queue_io/input_owner/target.rs:73` |
| 부팅 | V2 원본을 복원하고 새 drive가 현재 실행을 다시 판단한다. `src/services/discord/runtime_bootstrap/queued_recovery.rs:31`, `src/services/discord/router/message_handler/provider_dispatch/owner_input/native_input.rs:190` |
| 소유권·실행 전환 | 현재 owner wake를 사용한다. 전환 이전 감시는 source 또는 grant 검증에서 제약된다. `src/services/discord/router/transition_wake.rs:30`, `src/services/discord/queue_io/input_owner/held_watch.rs:125` |

| 호스트 | 생존 확인과 턴 관측 |
| --- | --- |
| tmux | `TmuxHost::liveness`로 기존 대상을 확인한다. 검증된 전사의 유휴 근거를 기존 held watch에 연결한다. [T3 이전 tmux host](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/session_host/tmux_host.rs#L230), [T3 이전 preparation hold](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/claude_tui/input/preparation_hold.rs#L96) |
| Herdr | `HerdrHost::liveness`와 기존 Bound 감시가 해당 호스트의 재판정을 맡는다. Claude 전사 판독의 기존 Herdr 보류 결과를 유지한다. `src/services/session_host/herdr_host.rs:255`, `src/services/discord/turn_presence/supervisor.rs:549`, `src/services/claude/herdr_turn/composer.rs` `when_idle` |

### 검증

| TLC 1.7.4 | 결과 |
| --- | --- |
| [Before](InputDriveRecheckExternalBefore.cfg) | RED `NoDisposalDuringTurn`. 최단 경로는 큐 선두 → 외부 턴 대기 → 준비 기한 종료다. 반례 뒤 해당 규칙을 뺀 탐색은 26개 상태에서 나머지 규칙을 통과했다. |
| [After](InputDriveRecheckExternalAfter.cfg) | GREEN 47개 상태. 진행 중 보관·거절 0, 원본 제출 최대 1회, 교체·clear 뒤 이전 권한으로 제출 0, 같은 실행의 유휴 증거가 유지되면 결국 제출을 확인했다. |

두 설정은 원본 한 개, 한 번의 실행 교체, 최대 두 번의 종료 힌트를 사용한다. 유휴 증거가 오거나 프로세스가 살아나는 시점은 가정하지 않는다. 호스트 자체의 재기동과 #8526의 대기 상한·안내 정산은 이 투영의 범위 밖이다.

범주 ① `confirmed_external_claude_turn_keeps_the_front_until_one_submission`. GCP RED `2b5e8f6ce8`에서 준비 기한 뒤 `refused_fronts`에 `readiness_deadline: idle_evidence_pending`이 기록됐고 원본 티켓 유지 단언이 실패했다. GCP GREEN `f55bd28bfe`에서 원본 티켓 유지, 유휴 기록 후 단일 제출, 빈 선두를 확인했다. 같은 HEAD의 워크스페이스 검사도 통과했다.

범주 ⑥ 기존 E-68. 대상은 전용 tmux Claude 스레드다. 기준 빌드에서 `KNOWN_GAP #8323`은 MARK 응답 미도착을 뜻한다. 수정 빌드는 `UNEXPECTED_PASS`와 함께 동일 실행의 INPUT 전사 입력 1건 및 MARK Discord 답변 1건을 확인해야 한다. `scripts/e2e/tui_relay/source_compare.py --api-base "$E2E_BASE_URL" --channel-id "$E2E_THREAD_CHANNEL_ID" --after-id "$E2E_BEFORE_ID" --marker-regex "\\[E2E:E68:(${E2E_RUN_ID}:INPUT|MARK:${E2E_RUN_ID})\\]"` 결과의 INPUT `native_user_count`와 MARK `relay_body_count`를 각각 사용한다. 독립 마커의 통합 verdict는 이 검사의 판정에 쓰지 않는다. 레그에서는 기존 E-68 판정 계약의 테스트를 실행했다. 두 빌드를 대조할 격리 실기 대상의 실행 결과와 건수는 미측정이다.

<!-- doc-path-refs: removed src/services/routines/agent_executor/owner_input.rs -->

<!-- doc-path-refs: removed src/services/discord/router/herdr_consent.rs src/services/discord/router/herdr_consent/custody.rs -->
