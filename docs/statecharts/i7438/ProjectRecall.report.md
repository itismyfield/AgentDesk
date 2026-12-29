# 합류 입력의 턴 끝과 프로젝트 재호출

[상태 차트](ProjectRecall.chart.mmd) · [모델](ProjectRecall.tla)

턴 기록과 프로젝트 진행은 독립적으로 진행된다. 그림의 두 시작점은 같은 실행에서 관찰하는 두 흐름이다. 첫 글을 0, 늦은 글을 1, 거절되는 별도 글을 2로 둔다. 재호출 번호 2는 프로젝트의 다음 순번으로, 거절된 글의 식별자와 별개다. 이미 닫힌 실행은 과거 영수증을 다시 쓰지 않는다.

## 모델 전이와 코드

경로는 `src/` 기준이다. `P`는 `services/project_engine`, `Q`는 `services/turn_orchestrator/queued_head`, `N`은 `services/turn_orchestrator/native_settlement`, `D`는 `services/discord`, `F`는 `D/turn_finalizer`, `M`은 `D/router/message_handler`이다.

| 전이 | 조건과 결과 | 코드 |
|---|---|---|
| Init | 이미 보낸 1의 보고를 기다린다. 정상 실행은 턴 진행 중에, 배포 전 누락은 0만 있는 영수증에서 시작한다. | `P/agent.rs:25,323`, `db/turns.rs:395,415`, `domain/pipeline/settle.rs:117` |
| Reserve | 예약한 시도에 연결된 입력만 골라 주 입력이 없는 티켓에 번호를 보존한다. | `Q/v2.rs:326,364,451`, `Q/v2/source_admission.rs:426,536`, `Q/v2/origin.rs:14,97`, `N/state.rs:1719,1789` |
| Confirm | 같은 턴 안에서 실행됐다는 증거와 첫 키 전 거절을 구분한다. | `F/active_supply.rs:829,942`, `F/native_effects.rs:36,66`, `N/state.rs:2021,2329`, `Q/v2/refused.rs:7` |
| Close | 같은 실행과 종료 범위에 속한 글의 번호만 주 영수증에 합친다. 거절된 글의 개별 실패 처리는 유지한다. | `F/active_supply.rs:933,960,966–976`, `F/native_effects.rs:158,480`, `D/receipt_settle.rs:6,38`, `db/turns.rs:238` |
| Time | 예정 전, 예정 시각부터 5분 미만, 5분 이상을 차례로 본다. | `domain/pipeline/settle.rs:121`, `P/agent.rs:36,236` |
| Observe | 실제 현재 번호의 끝, 자리, 세션과 자식 세션, 처리 중인 입력을 확인한다. | `P/agent.rs:201,237,323`, `db/dispatched_sessions/hosted_execution.rs:27,31`, `services/routines/discord_port.rs:162`, `Q/v2/origin.rs:181` |
| Schedule | 자리가 있고 예정 시각에 끝을 확인했거나 5분이 지나 유휴가 확인되면 최신 실행과 대조한 뒤 한 번호만 올린다. | `P/agent.rs:237,279,305–318`, `P/mod.rs:57` |
| Block | 실행할 수 없으면 실행 상태에 이유를 남긴다. 새 보고나 재호출 때 지운다. | `P/planner.rs:315,456`, `P/agent.rs:189,239,312,481`, `domain/pipeline/settle.rs:75`, `db/projects/phases.rs:69,104,133,169` |
| Admit | 예정된 재호출은 다음 턴으로 보낸다. 같은 번호가 이미 접수됐으면 그 결과를 사용한다. | `P/agent.rs:444–462`, `D/health/routine_ports.rs:304–328`, `D/queue_io/input_owner/drive.rs:786` |
| Save | 보낸 턴과 알린 사유 수를 저장하고 재호출 예정 표시를 지운다. | `P/agent.rs:463–478` |
| Restart | 보존된 티켓과 실행을 다시 읽는다. 접수 후 저장 전에 멈춘 경우 같은 번호로 다시 조회한다. | `N/state.rs:175,231–242`, `P/planner.rs:225,284`, `P/agent.rs:25,232`, `D/health/routine_ports.rs:304` |

## 진입점 전수표

| 대상 | 진입점 및 경로 | 턴과 번호 |
|---|---|---|
| 프로젝트의 최초 호출·늦은 이유·재확인 | `P/planner.rs:50,284,427,489` → `P/agent.rs:219,344` | 계획 루프가 기존 실행을 판단한다. 실행 노드에 배정된 미전달 건은 `P/planner.rs:56,225,262`에서도 같은 전달 함수를 쓴다. |
| 세 제공자 공통 | `services/routines/discord_port.rs:120` → `D/health/routine_ports.rs:266` → `D/queue_io/input_owner/start.rs:9,43`, `admission.rs:82` | 메타데이터의 원본 번호와 합성 메시지 키를 구분한다. `services/session_host/surface_policy.rs:49,57`에서 스레드의 상위 채널 정책을 적용한다. |
| Claude 화면 | `M/provider_dispatch/owner_input.rs:242,293,453,546` | 실행 중 입력은 화면에 전달하고 같은 턴에서 실행된 경우에만 합산한다. |
| Codex 화면 | `M/provider_dispatch/owner_input.rs:242,293,453,546` | Claude와 같은 예약·티켓·종료 경로다. 화면 호스트에 따른 번호 분기가 없다. |
| Claude 공식 | `M/headless_turn/replay_start.rs:43–62`, `M/provider_dispatch/owner_input.rs:247` | 프로젝트 출처는 즉시 삽입에서 빠져 다음 턴으로 넘어간다. |
| Codex 공식 | `M/headless_turn/replay_start.rs:43–62`, `M/provider_dispatch/owner_input/acp_input.rs:26` | 진행 중인 턴이 비면 자기 번호를 가진 턴을 연다. |
| Antigravity 화면 | `services/session_host/surface_policy.rs:49`, `M/provider_dispatch/owner_input.rs:247` | 화면에서도 릴레이가 담당한다. |
| Antigravity 공식 | `services/session_host/surface_policy.rs:49`, `M/headless_turn/replay_start.rs:43–62` | 프로젝트 글은 릴레이의 다음 턴으로 보낸다. |
| 릴레이의 턴 끝 | `M/headless_turn.rs:476` → `M/intake_turn/agy_recorded.rs:395` → `D/agy_delivery/projection.rs:307` → `services/agy_acp/steering.rs:195–207` | 해당 턴의 번호를 유지하고 별도 합류가 확인된 메시지 키를 더한다. |
| 화면의 턴 끝 | `F/active_supply.rs:1392–1399` 또는 `589,638,667` → `812,976` | 통상 관찰과 종료 시 재확인이 같은 발행 함수를 쓴다. 재확인 호출부는 같은 파일의 239, 342행과 `D/commands/control/native/settlement.rs:209`이다. |
| 첫 키 전 거절·실행 미확인 | `N/state.rs:2021`, `Q/v2/refused.rs:7`, `F/active_supply.rs:836–869,933` | 주 영수증에서 제외한다. 단독 거절 영수증은 `Q/v2/origin.rs:92`이 담당한다. |

## 유한 모델의 범위

`before.cfg`에서 Reserve → Confirm → Close 직후 합류가 확인된 1이 빠져 Exact가 깨진다. `ProjectRecall.cfg`에서는 1,777개 생성, 292개 고유 상태, 최대 깊이 12에서 Exact, Once, Timed, Guarded, Progress, Visible을 통과했다.

하나의 실행, 한 번의 재시작, 정상 운영 중인 프로젝트를 가정한다. 계속 가능한 예약과 전달은 결국 진행되며 같은 번호의 접수는 멱등이라고 가정한다. 영구 장애, 사용량 제한, 사용자 중단과 외부 서비스의 실제 처리 횟수는 모델이 증명하지 않는다. 실물 경계의 대응 시험은 `a_reason_that_comes_late_reaches_the_attempt_already_begun_pg`와 `an_overdue_project_rechecks_once_when_the_thread_is_idle_pg`다.
