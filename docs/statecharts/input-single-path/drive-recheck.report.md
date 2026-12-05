# Input owner drive liveness

기준은 #8422 m2 `c7ad3ff2e1f550c4a050067d4c0131257bf668a6`이다. 입력 모델군의 [InputDriveRecheck](InputDriveRecheck.tla)는 `InputPath`의 queue/head와 `InputOwnership`의 wake/grant 경계를 한 원본에 투영한다. 기존 cfg의 과거 동작과 뮤턴트 계약은 각각의 원래 명세에 남겨 둔다. 아래 매트릭스는 이번 레그에서 등록한 cfg 전부다.

## 진입점 전수표

`git grep -n`을 기준 SHA의 `src`에서 실행했다. `hold_front|hold_readiness|hold_identity|hold_not_sent|enter_retry_wait|prefer_person|RetryWaitCause`, `held_watch::|arm_deadline|owner_wake|owner_input_wake|wake_installed_owner|session_transition_completion|schedule_deferred_idle_queue_kickoff|QueueEligible`를 찾고, 같은 모듈의 비수식 호출과 포트·kickoff·이벤트 발행 경로를 추적했다. 테스트와 비 Unix 무동작 분기는 진입점에서 제외했다.

| 경계 | 기준 코드 | 모델 입력과 값 범위 |
| --- | --- | --- |
| 새 V2 원본 수락과 합성 시작 | `src/services/discord/queue_io/input_owner/ingress.rs:429-467`, `src/services/discord/queue_io/input_owner/start.rs:56-77`, `src/services/discord/router/message_handler/provider_dispatch/owner_input/native_input.rs:211`, `src/services/discord/queue_io/input_owner/routine.rs:394-399`, `src/services/routines/agent_executor/owner_input.rs:195-203,352`, `src/services/scheduled_messages/owner_input.rs:218` | `original` ∈ {items, head, delivered, removed}. 최초 수락 pass는 이미 시작되었고 뒤따른 수락·외부 wake들은 합쳐진다. |
| wake 포트, 실행 소유권, 도중 wake, 종료 직전 wake | `src/services/discord/router/ports.rs:17`, `src/services/discord/router_ports.rs:57`, `src/services/discord/router/message_handler/provider_dispatch/owner_input.rs:679-703`, `src/services/discord/queue_io/input_owner/drive.rs:64-98,123-128` | `wake` ∈ BOOLEAN. 같은 lane에서 직렬 실행한다. `hints` ∈ 0..2로 reset과 wake 중첩을 확인한다. |
| 재시작 seed/boot·writer placement 보류, 재검사 wake | `src/services/discord/router/message_handler/provider_dispatch/owner_input.rs:190-222,1071-1109,1125-1167`, `src/services/discord/queue_io/input_owner/restart_gate.rs:133`, `src/services/discord/runtime_bootstrap/queued_recovery.rs:57,342`, `src/services/discord/queue_io/input_owner/recovery.rs:8-43` | `held` ∈ BOOLEAN. 앞 원본을 계속 관찰하고 외부 publish가 빠진 경우를 포함한다. |
| target 판정, 합성 입력이 busy에서 대기, Person busy 준비, 늦은 start unwind | `src/services/discord/queue_io/input_owner/target.rs:63-102`, `src/services/discord/router/message_handler/provider_dispatch/owner_input.rs:224-323,772-928,952-969,1220-1235,1293-1305,1454-1511,1749-1751`, `src/services/discord/router/message_handler/provider_dispatch/owner_input_start_wait.rs:39-129`, `src/services/discord/router/message_handler/intake_turn/owned_busy.rs:29-91,95-202,204-267,320-390,454-499` | `hostReady` ∈ BOOLEAN. 호스트의 현재 turn·source·readiness 근거와 경로의 전달 자격을 투영한다. 모형은 지속된 준비의 경우를 확인한다. 화면 데이터는 모델 입력에 없다. |
| 준비·effect 보류와 화면 fast path arm | `src/services/discord/queue_io/input_owner/effect.rs:111-152,184-218,242-265,275-283`, `src/services/discord/queue_io/input_owner/effect/claude.rs:93-105`, `src/services/discord/queue_io/input_owner/effect/codex.rs:71,182`, `src/services/discord/router/message_handler/intake_turn/owned_busy.rs:85,388,492-499`, `src/services/discord/router/message_handler/provider_dispatch/owner_input.rs:208,963,1075,1090,1101,1229`, `src/services/discord/router/message_handler/provider_dispatch/start_failure.rs:472-509` | `probe` ∈ BOOLEAN. Handoff cfg에서 선택적 힌트이며 armed probe가 없는 추적을 포함한다. |
| watch arm 슬롯, probe 없는 종료, snapshot 변경, wake, 직접 watcher 연결 | `src/services/discord/queue_io/input_owner/held_watch.rs:63-70,92-112,113-158,162-168`, `src/services/discord/queue_io/input_owner/drive.rs:113-116`, `src/services/discord/router/message_handler/intake_turn/owned_busy.rs:499` | Arm과 ProbeWake는 선택적이다. guard가 해제된 뒤 watch를 아예 쓰지 않는 경로를 TLC에서 탐색한다. |
| 보류 저장, 헤드 상태와 grant 거절, milestone 뒤 다시 보이는 front | `src/services/turn_orchestrator/queued_head/v2.rs:152-177,417-425,465-479,548-570`, `src/services/turn_orchestrator/queued_head/v2/retained.rs:44-93,96-150`, `src/services/turn_orchestrator/queued_head/v2/readiness_hold.rs:29-154`, `src/services/turn_orchestrator/queued_head/v2/claude_handoff.rs:179-237`, `src/services/discord/queue_io/input_owner/claude_handoff.rs:347-421` | `ownerGate` ∈ BOOLEAN. NoGrant는 close/effort gate를, Head는 권한 있는 settlement가 같은 원본을 다시 items로 넘기는 경우를 나타낸다. 기존 키 전송 불확실 상태나 우선순위 변경은 기존 명세의 책임이다. |
| 영속 retry wait, 재관찰 증명과 root recovery release | `src/services/discord/router/message_handler/provider_dispatch/owner_input/preclaim_wait.rs:27-45`, `src/services/discord/router/message_handler/provider_dispatch/start_failure.rs:419-425,471-510`, `src/services/turn_orchestrator/queued_head/v2/retry_wait.rs:19-124,166-169,189-209`, `src/services/discord/recovery_engine/herdr_reader.rs:319-326` | `retryArmed` ∈ BOOLEAN. RetryWait는 유효한 조기 해제 근거를 얻을 수 있으나 기존 proof/deadline wake가 전달되지 않는 경우를 포함한다. 실제 due가 성공적으로 소비되면 기존 경로도 진행할 수 있다. |
| 외부 deadline arm / 현재 drive deadline 예약과 종료 | `src/services/discord/queue_io/input_owner/held_watch/readiness.rs:11-46`, `src/services/discord/queue_io/input_owner/recovery.rs:49-52`, `src/services/discord/queue_io/input_owner/drive.rs:120-170,184-205` | `phase` ∈ {ready, waiting, stopped}. 기존 no grant / stalled / mailbox read error와 Held 종료는 외부 재실행을 기다린다. 제안의 `step` ∈ 1..4, `remaining` ∈ 0..schedule[step]이고 schedule은 ⟨1, 2, 5, 10⟩초다. |
| handoff journal의 자체 예약, restart·복구 보류의 독립 소유권 | `src/services/discord/queue_io/input_owner/claude_handoff.rs:44-237,331-421,423-480,521-545`, `src/services/discord/commands/effort_restart/recovery.rs:17`, `src/services/discord/router/message_handler/provider_dispatch/start_failure.rs:324-381` | journal의 약속·정리·타이머는 원래 lifecycle에서 처리한다. 원본을 재판정하는 scheduler에서는 gate 해제나 Wake로 투영한다. |
| 턴 종료의 publish, listener 및 queue kickoff 포트 | `src/services/discord/turn_completion_events.rs:111-133`, `src/services/discord/turn_finalizer/completion_admission.rs:98-109`, `src/services/discord/turn_finalizer/actor_state.rs:326,331`, `src/services/discord/turn_finalizer/completion_admission_actor.rs:86,147`, `src/services/discord/turn_finalizer/native_abstain.rs:245`, `src/services/discord/turn_finalizer/native_policy.rs:266`, `src/services/discord/turn_finalizer/native_restore.rs:353,548`, `src/services/discord/turn_finalizer/reconcile.rs:80,393`, `src/services/discord/turn_finalizer/terminal_handler.rs:799`, `src/services/discord/queue_io/backstop.rs:672-738`, `src/services/discord/queue_io.rs:355,383,423,454-513`, `src/services/discord/queue_dispatch/kickoff.rs:116-129`, `src/services/discord/queue_io/input_owner/closed.rs:28`, `src/services/discord/turn_presence/supervisor.rs:671,865-876` | Wake가 타이머를 당기며 시작 단계로 되돌린다. 완료 barrier가 허가하는 순서는 계속 지킨다. |
| 세션 전환 완료 및 thread lease 해제 | `src/services/discord/router/transition_wake.rs:17-38`, `src/services/session_resume.rs:346`, `src/services/discord/commands/effort_restart/tmux.rs:80`, `src/services/discord/router/message_handler/intake_turn/runtime_transition.rs:36-73`, `src/services/discord/router/intake_gate/thread_guard_release.rs:178`, `src/services/discord/tui_prompt_relay/session_rotation_settle.rs:219` | gate와 Wake는 별개로 움직인다. 반례는 전환 완료 후 wake가 없는 경우를 비롯한다. |
| 압축 시작·완료와 준비 재개 | `src/services/claude_tui/readiness/mod.rs:533`, `src/services/claude_tui/readiness/compact.rs:172-195`, `src/services/claude_tui/hosting/warm_followup.rs:117`, `src/services/discord/tmux_watcher/terminal_token_update.rs:28`, `src/services/discord/tmux_watcher/terminal_commit_epilogue.rs:548-562` | hook/ledger·composer lock 해제가 준비 근거를 바꾼다. compact 내부 Notify는 compact worker용이다. owner가 받는 턴 완료의 Wake는 별도다. |
| Herdr 종료·서버 교체·동의 및 recovery kick | `src/services/discord/herdr_terminate/retired_wake.rs:46-52`, `src/services/discord/herdr_terminate.rs:444,623`, `src/services/discord/recovery_engine/herdr_server_replaced.rs:162`, `src/services/discord/router/herdr_consent.rs:267`, `src/services/discord/router/herdr_consent/custody.rs:274`, `src/services/discord/health/recovery.rs:190`, `src/services/discord/health/recovery/channel_runtime.rs:234`, `src/services/discord/health/recovery/watchdog_pass.rs:427`, `src/services/discord/relay_recovery/apply.rs:162` | 기존 권한으로 해제된 뒤 선택적 Wake다. |
| deferred kickoff 및 fallback fan-in | `src/services/discord/queue_io/backstop.rs:214-248,328-384,425-440,786-857`, `src/services/discord/commands/text_commands.rs:54`, `src/services/discord/mailbox_finish.rs:255`, `src/services/discord/mailbox_ops.rs:287,360`, `src/services/discord/outbound/o_writer_io/agy.rs:152`, `src/services/discord/queue_exit.rs:343`, `src/services/discord/router/intake_gate.rs:1093`, `src/services/discord/router/message_handler/intake_turn/stale_dispatch_guard.rs:66`, `src/services/discord/router/message_handler/provider_dispatch/owner_input/native_input.rs:63`, `src/services/discord/router/turn_start.rs:639`, `src/services/discord/tmux_restart_handoff.rs:492,550`, `src/services/discord/tui_direct_pending_start.rs:595`, `src/services/discord/tui_prompt_relay.rs:327`, `src/services/discord/tui_prompt_relay/bridge_gateway.rs:209`, `src/services/discord/tui_prompt_relay/rehydration.rs:460`, `src/services/discord/turn_bridge/finalize_epilogue.rs:169,218`, `src/services/discord/turn_bridge/followup_requeue.rs:79`, `src/services/discord/turn_bridge/followup_requeue/draft_release.rs:104,108`, `src/services/discord/turn_finalizer/cleanup.rs:108`, `src/services/discord/zombie_foreground_release.rs:334` | 설치된 owner이면 같은 wake 분기로 모인다. V1 fallback의 동작은 그 조건 그대로다. |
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

## #8458 S4 구현과 검증

동일 채널의 drive 하나가 실행권을 보유한다. mailbox 한 턴에서 `head_injection` 또는 `items`의 선두 원본과 세대, grant 차단 사유, 기존 due를 읽는다. 단조 시계의 1 → 2 → 5 → 10초 재판정과 기존 due 중 빠른 시각을 기다린다. 외부 wake는 즉시 실행을 요청하고 간격을 1초로 되돌린다. 시각에 도달한 재판정은 기존 grant, claim 및 첫 키 경로를 통과한다. 영속 retry wait는 기존 due 또는 기존 관측 증명으로 풀린다.

완료된 mailbox commit이 현재 판독을 무효화한다. 빈 선두를 읽으면 타이머와 감시를 정리하고 실행을 끝낸다. actor 퇴역 신호가 이전 타이머와 감시를 끝내며, 진행 중이던 handoff의 정산 뒤 후속 actor가 자신의 요청을 처리한다. 현재 선두의 확인된 보류가 120초 이상 이어지면 사유와 경과 시간을 한 번 경고한다. 배포 관측에서는 이 WARN의 채널과 원본 세대를 후속 제출 정산에 대조한다.

### 진입점과 모델 전이

위 진입점 전수표는 생산자부터 공통 drive까지의 호출을 기록한다. 이 표는 병합 후 S4에서 모델의 각 전이가 공통 drive 안으로 들어오는 구체적인 경계를 기록한다. #8323 모델 전이와 호출은 이어지는 절에 있다.

| 진입점 | S4 코드 좌표 | 모델 전이 |
| --- | --- | --- |
| 신규 수락 및 부팅 채택 | `src/services/discord/queue_io/input_owner/ingress.rs:429`, `src/services/discord/router/message_handler/provider_dispatch/owner_input/native_input.rs:188`, `src/services/discord/router/message_handler/provider_dispatch/owner_input/native_input.rs:211`, `src/services/discord/runtime_bootstrap/queued_recovery.rs:336` | `Offer`, `Restart`, `Adopt`, `Start` |
| 외부 wake와 세대별 합치기 | `src/services/discord/router/transition_wake.rs:30`, `src/services/discord/router/message_handler/provider_dispatch/owner_input.rs:659`, `src/services/discord/queue_io/input_owner/drive.rs:124`, `src/services/discord/queue_io/input_owner/drive.rs:134`, `src/services/discord/queue_io/input_owner/drive.rs:219` | `Wake`, `Start`, `Look` |
| 서버 관측과 grant 게이트 | `src/services/discord/queue_io/input_owner/target.rs:63`, `src/services/turn_orchestrator/queued_head/v2.rs:452`, `src/services/turn_orchestrator/queued_head/v2.rs:465`, `src/services/turn_orchestrator/queued_head/v2.rs:624`, `src/services/discord/queue_io/input_owner/drive.rs:458` | `HostReady`, `HostClears`, `ReleaseOwnerGate`, `Look` |
| 보류 효과와 감시 등록 | `src/services/discord/queue_io/input_owner/drive.rs:361`, `src/services/discord/queue_io/input_owner/held_watch.rs:184`, `src/services/discord/queue_io/input_owner/held_watch.rs:191` | `Rehold`, `HoldEffects`, `Arm` |
| 감시의 관측과 결과 | `src/services/discord/queue_io/input_owner/held_watch.rs:292`, `src/services/discord/queue_io/input_owner/held_watch.rs:318`, `src/services/discord/router/message_handler/provider_dispatch/start_failure.rs:513`, `src/services/turn_orchestrator/queued_head/v2/retry_wait.rs:103` | `ProbeWake`, `ProofWake`, `Wake`, `Late` |
| 재판정 타이머 선정과 만료 | `src/services/discord/queue_io/input_owner/drive.rs:293`, `src/services/discord/queue_io/input_owner/drive.rs:319`, `src/services/discord/queue_io/input_owner/drive.rs:352` | `Rearm`, `Second`, `Due`, `Timer`, `Look` |
| 기존 due 갱신 및 정확한 정산 | `src/services/discord/queue_io/input_owner/drive.rs:130`, `src/services/discord/queue_io/input_owner/held_watch/readiness.rs:64`, `src/services/discord/queue_io/input_owner/delay_notice.rs:181`, `src/services/discord/queue_io/input_owner/drive.rs:413`, `src/services/turn_orchestrator/queued_head/v2/retained.rs:79` | `ExactDue`, `Look` |
| 기존 전송의 grant, claim, 첫 키 및 정산 | `src/services/discord/queue_io/input_owner/drive.rs:41`, `src/services/discord/queue_io/input_owner/pump.rs:76`, `src/services/discord/queue_io/input_owner/cold.rs:52`, `src/services/turn_orchestrator/queued_head/v2/retained.rs:125` | `Look`, `OneDelivery` |
| 취소·clear·빈 큐 종료 | `src/services/turn_orchestrator/queued_head/v2/control.rs:197`, `src/services/turn_orchestrator/queued_head/v2/control.rs:387`, `src/services/turn_orchestrator/queued_head/v2/clear.rs:20`, `src/services/turn_orchestrator/queued_head/v2/commit.rs:79`, `src/services/turn_orchestrator/queued_head/v2/commit.rs:118`, `src/services/discord/queue_io/input_owner/drive.rs:163` | `Cancel`, `Clear`, `Exit` |
| 퇴역, actor 교체 및 이전 감시 정리 | `src/services/turn_orchestrator/registry_purge/idle_verdict.rs:13`, `src/services/turn_orchestrator/registry_purge.rs:415`, `src/services/turn_orchestrator/actor_lifetime.rs:66`, `src/services/discord/queue_io/input_owner/drive.rs:134`, `src/services/discord/queue_io/input_owner/held_watch.rs:140` | `Retire`, `Successor`, `Restart`, `Late` |

### S4 설정별 판정

TLC 1.7.4로 `InputDriveRecheck`와 `InputDriveLifecycle`의 14개 cfg를 실행했다. 아래 RED는 모두 `expected.tsv`에 등록한 반례이며, 그 외 검사 속성은 통과했다. retry wait 설정의 RED는 기존 due가 먼저 소비되고 호스트가 뒤늦게 조용히 준비되는 순서다. 외부 wake 및 fast watch에는 공정성 가정을 두지 않았다.

| 설정 | 수정 전 | 수정 후 |
| --- | --- | --- |
| `InputDriveRecheckHandoff{Before,After}` | RED `QueueEventuallyDelivered` | GREEN |
| `InputDriveRecheckHead{Before,After}` | RED `QueueEventuallyDelivered` | GREEN |
| `InputDriveRecheckNoGrant{Before,After}` | RED `QueueEventuallyDelivered` | GREEN |
| `InputDriveRecheckRetryWait{Before,After}` | RED `QueueEventuallyDelivered` | GREEN |
| `InputDriveLifecycle{Before,After}` | RED `ReadyEventuallyJudged` | GREEN |
| `InputDriveRecheckHoldOnce{Before,After}` | S3 RED `HoldSideEffectOnce` | GREEN |
| `InputDriveRecheckExternal{Before,After}` | #8323 RED `NoDisposalDuringTurn` | GREEN |

범주 ⑥ `InputDriveRecheckRetryWaitWithoutDueFairness.cfg`는 재판정 시계의 공정성을 유지한 채 기존 due의 공정성 가정만 뺀다. 호스트가 먼저 준비되면 외부 wake나 proof wake 없이도 전달 의무가 생긴다. 기존 식에서는 due를 영원히 소비하지 않는 실행에서도 속성이 통과해 회귀 설정이 실패했다. 수정한 식은 같은 실행에서 `QueueEventuallyDelivered` 반례를 검출한다. 기존 `InputDriveRecheckRetryWaitAfter.cfg`는 due 공정성을 포함하며 전달 속성을 통과한다.

Lifecycle의 두 설정은 단일 타이머의 현재 actor 귀속, 빈 큐 종료, 이전 actor의 요청 차단도 확인한다. 10초는 코드의 단조 시계 재판정 간격이다. 화면과 키 전송 자체의 지연은 TLC의 시간 투영에 포함하지 않는다.

범주 ② `held_front_rechecks_without_wake_or_arm`은 기존 retry due 뒤에도 가짜 호스트의 writer boot가 claim 뒤 미완료인 경로로 선두를 보류하고, wake나 probe 등록 없이 관측값만 바꾼다. 가상 시계에서 10초 안에 가짜 전송 1회, 큐 및 head 정산, drive 해제를 확인한다. 기존 외부 wake 시험은 fallback 전에 wake가 선두를 전달하는 경로를 검증한다.

기존 reserve 뒤 보류 버전의 GCP RED `a3ef7313b7`에서는 전송을 기다리는 채널이 원본 없이 닫혔다. GCP GREEN `bb0653fa95`에서는 표적 시험과 워크스페이스 검사가 통과했다.

리뷰에서 추가한 claim 뒤 보류 경로는 GCP RED `a03696d593`에서 가상 시계 10초까지 제출되지 않았다. GCP GREEN `fa28779003`에서는 표적 시험과 #8422·#8323, S3 보류 효과, Claude close 재시도 시험을 포함한 27건이 통과했다.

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
| `ConfirmExternalTurn` | `src/services/claude_tui/readiness/source.rs:39`의 현재 source, `src/services/claude_tui/readiness/watched.rs:142`의 시작 및 파일 검사와 상태 판정, `src/services/claude_tui/readiness/wait.rs:29`와 `src/services/claude_tui/input/preparation_hold.rs:96`의 전달 |
| `PreparationDue` | `src/services/discord/queue_io/input_owner/effect.rs:119`의 확인된 턴 분류 및 기한 우회, `src/services/turn_orchestrator/queued_head/v2/retained.rs:175`의 기한 제거와 원본 정산, `src/services/turn_orchestrator/queued_head/v2/readiness_hold.rs:237`의 기한 처리 |
| `ObserveIdle` | `src/services/claude_tui/readiness/mod.rs:135`의 유휴 증거, `src/services/claude_tui/readiness/mod.rs:817`의 같은 실행 및 composer 관측, `src/services/claude_tui/readiness/watched.rs:71`의 유휴 증거 재확인 |
| `IdleWatchWake` | `src/services/discord/queue_io/input_owner/effect.rs:167`의 감시 등록, `src/services/discord/queue_io/input_owner/held_watch.rs:98`의 현재 감시 세대 및 선두 확인 |
| `TerminalWake` | `src/services/discord/turn_completion_events.rs:111`의 종료 발행, `src/services/discord/queue_dispatch/kickoff.rs:116`의 재판정 경계 |
| `GrantAfterIdle` | `src/services/discord/queue_io/input_owner/drive.rs:108`의 단일 실행과 `src/services/discord/queue_io/input_owner/drive.rs:232`의 grant, `src/services/discord/queue_io/input_owner/pump.rs:76`의 claim 예약 |
| `MoveSource` | `src/services/claude_tui/readiness/mod.rs:588`의 새 SessionStart와 clear 반영, `src/services/claude_tui/readiness/watched.rs:62`의 source·시작 세대·전사 파일 확인, `src/services/claude_tui/input/submission.rs:189`의 직전 예약 재확인 |
| `SubmitExternalFront` | `src/services/claude_tui/input/submission.rs:181`의 현재 전사 예약과 첫 키, `src/services/claude_tui/owner_input.rs:108`의 owner 승인·실행 확인, `src/services/turn_orchestrator/queued_head/v2/retained.rs:113`의 제출 정산 |

| 진입점 | 경로와 이 조각의 판정 |
| --- | --- |
| Discord 사람 | `src/services/discord/router/message_handler/intake_turn.rs:113` → `src/services/discord/queue_io/input_owner/ingress.rs:420`의 원본 수락 → 현재 실행에 맞는 leaf. 해당 warm leaf가 확인한 턴을 보존한다. |
| Discord 봇 | 같은 Discord 수락 경계에서 라우팅이 허용한 원본은 같은 owner와 leaf를 쓴다. 사람과 같은 원본 정산을 적용한다. `src/services/discord/queue_io/input_owner/origin.rs:40`, `src/services/discord/queue_io/input_owner/ingress.rs:420` |
| TUI 직접 턴 | 직접 입력의 기록 뒤 같은 전사의 터미널 증거가 감시를 깨운다. 직접 턴의 Discord 원본 ID를 요구하지 않는다. `src/services/discord/tui_direct_pending_start.rs:595`, `src/services/claude_tui/readiness/mod.rs:135` |
| Monitor·백그라운드 턴 | 같은 전사의 사용자 제출·스트리밍에서 유휴로 바뀌면 감시가 동작한다. 기존 Monitor 쪽 종료 wake도 동일 drive에서 합쳐진다. `src/services/discord/tmux_watcher/terminal_commit_epilogue.rs:549`, `src/services/discord/tmux_watcher/terminal_commit_epilogue.rs:596` |
| HTTP | 합성 입력을 수락하고 현재 실행이 Busy면 자체 턴을 기다린다. `src/services/discord/queue_io/input_owner/start.rs:56`, `src/services/discord/router/message_handler/provider_dispatch/owner_input.rs:264` |
| 예약 | 예약 원본의 수락과 owner wake를 사용한다. 예약 만료와 첫 키 시한은 해당 입력의 기존 권한으로 판단한다. `src/services/scheduled_messages/owner_input.rs:206`, `src/services/turn_orchestrator/queued_head/v2/readiness_hold.rs:273` |
| 루틴 | 루틴 원본의 수락·wake 및 종료 확인을 통과한다. 닫힌 루틴은 정산에서 종료 처리한다. `src/services/routines/agent_executor/owner_input.rs:183`, `src/services/turn_orchestrator/queued_head/v2/retained.rs:202` |
| Decision | 승인된 Decision은 자기 턴을 기다리고 기존 owner 정산을 따른다. `src/services/discord/queue_io/input_owner/origin.rs:34`, `src/services/discord/queue_io/decision_drain.rs:95`, `src/services/discord/queue_io/input_owner/target.rs:73` |
| 부팅 | V2 원본을 복원하고 새 drive가 현재 실행을 다시 판단한다. `src/services/discord/runtime_bootstrap/queued_recovery.rs:31`, `src/services/discord/router/message_handler/provider_dispatch/owner_input/native_input.rs:190` |
| 소유권·실행 전환 | 현재 owner wake를 사용한다. 전환 이전 감시는 source 또는 grant 검증에서 제약된다. `src/services/discord/router/transition_wake.rs:30`, `src/services/discord/queue_io/input_owner/held_watch.rs:125` |

| 호스트 | 생존 확인과 턴 관측 |
| --- | --- |
| tmux | `TmuxHost::liveness`로 기존 대상을 확인한다. 검증된 전사의 유휴 근거를 기존 held watch에 연결한다. `src/services/session_host/tmux_host.rs:230`, `src/services/claude_tui/input/preparation_hold.rs:96` |
| Herdr | `HerdrHost::liveness`와 기존 Bound 감시가 해당 호스트의 재판정을 맡는다. Claude 전사 판독의 기존 Herdr 보류 결과를 유지한다. `src/services/session_host/herdr_host.rs:255`, `src/services/discord/turn_presence/supervisor.rs:549`, `src/services/claude/herdr_turn/composer.rs:238` |

### 검증

| TLC 1.7.4 | 결과 |
| --- | --- |
| [Before](InputDriveRecheckExternalBefore.cfg) | RED `NoDisposalDuringTurn`. 최단 경로는 큐 선두 → 외부 턴 대기 → 준비 기한 종료다. 반례 뒤 해당 규칙을 뺀 탐색은 26개 상태에서 나머지 규칙을 통과했다. |
| [After](InputDriveRecheckExternalAfter.cfg) | GREEN 47개 상태. 진행 중 보관·거절 0, 원본 제출 최대 1회, 교체·clear 뒤 이전 권한으로 제출 0, 같은 실행의 유휴 증거가 유지되면 결국 제출을 확인했다. |

두 설정은 원본 한 개, 한 번의 실행 교체, 최대 두 번의 종료 힌트를 사용한다. 유휴 증거가 오거나 프로세스가 살아나는 시점은 가정하지 않는다. 호스트 자체의 재기동과 #8526의 대기 상한·안내 정산은 이 투영의 범위 밖이다.

범주 ① `confirmed_external_claude_turn_keeps_the_front_until_one_submission`. GCP RED `2b5e8f6ce8`에서 준비 기한 뒤 `refused_fronts`에 `readiness_deadline: idle_evidence_pending`이 기록됐고 원본 티켓 유지 단언이 실패했다. GCP GREEN `f55bd28bfe`에서 원본 티켓 유지, 유휴 기록 후 단일 제출, 빈 선두를 확인했다. 같은 HEAD의 워크스페이스 검사도 통과했다.

범주 ⑥ 기존 E-68. 대상은 전용 tmux Claude 스레드다. 기준 빌드에서 `KNOWN_GAP #8323`은 MARK 응답 미도착을 뜻한다. 수정 빌드는 `UNEXPECTED_PASS`와 함께 동일 실행의 INPUT 전사 입력 1건 및 MARK Discord 답변 1건을 확인해야 한다. `scripts/e2e/tui_relay/source_compare.py --api-base "$E2E_BASE_URL" --channel-id "$E2E_THREAD_CHANNEL_ID" --after-id "$E2E_BEFORE_ID" --marker-regex "\\[E2E:E68:(${E2E_RUN_ID}:INPUT|MARK:${E2E_RUN_ID})\\]"` 결과의 INPUT `native_user_count`와 MARK `relay_body_count`를 각각 사용한다. 독립 마커의 통합 verdict는 이 검사의 판정에 쓰지 않는다. 레그에서는 기존 E-68 판정 계약의 테스트를 실행했다. 두 빌드를 대조할 격리 실기 대상의 실행 결과와 건수는 미측정이다.
