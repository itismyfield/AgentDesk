# 컴퓨터 배정 해제와 로그인 대기

[상태도](NodeMove.chart.mmd) · [안전성 모델](NodeMove.tla) · [검사 설정](NodeMove.cfg)

이전 컴퓨터에서 원문을 이미 전송했거나 앞으로 전송할 수 있으면 소유권을 넘기지 않는다. 전송 전 실패한 원문은 영수증을 대조해 보관한다. 답변을 마쳤다면 전달 완료와 실행 종료를 확인한다. 부모와 함께 옮길 스레드에도 같은 조건을 적용한다. 아래 경로의 기준은 `src/services/`다.

## 전이와 코드

| 전이 | 구현 위치 | 조건과 결과 |
|---|---|---|
| Auth | `agy_acp/relay/recorded_turn.rs:2234`, `discord/agy_delivery/producer.rs:966`, `discord/agy_delivery/projection.rs:194`, `turn_orchestrator/queued_head/v2.rs:562` | 첫 전송 전 인증 거절이면 원문 번호와 접수 순번을 저장하고 앞 글의 전송 권한을 반납한다. 같은 원문에 대해 첫 안내만 게시한다. |
| NewPost | `turn_orchestrator/queued_head/v2/source_admission.rs:813`, `turn_orchestrator/queued_head/v2.rs:576,637` | 새 접수로 순번이 바뀌면 앞 글부터 다시 시도한다. 뒤 글을 앞 글에 합치지 않는다. 로그인 성공 여부는 그때 드러난다. |
| Prompt | `cluster/intake_router_hook/owner_record/input_start.rs:55`, `agy_acp/relay/recorded_turn.rs:727,1402`, `discord/agy_delivery/producer.rs:1472`, `cluster/intake_router_hook/owner_record/output.rs:35,133` | 공식 통신은 준비가 끝나면 소유 세대와 원문을 다시 확인하고 전송 직전에 미시작 증거를 없앤다. 그 뒤 전송이 불확실하면 이관을 막는다. |
| Finish | `discord/agy_delivery/replay.rs:550`, `discord/agy_delivery/plan.rs:77`, `discord/session_idle_cleanup.rs:461` | 전달 종료 기록과 완료 응답의 복원 가능성을 확인한다. |
| Hold | `discord/commands/node/movement.rs:143,175,309` | 가족의 소유권을 잠그고 원문·출처·세대가 일치하는 미시작 영수증만 이전 소유 세대에 보류한다. |
| Release | `discord/commands/node/movement.rs:169`, `turn_orchestrator/queued_head/v2.rs:538` | 보류를 저장한 뒤 대기열 전체가 그대로일 때만 이전 컴퓨터의 대기 항목을 놓는다. |
| Confirm | `discord/commands/control.rs:284,365,476`, `discord/session_idle_cleanup.rs:381,391,461`, `agy_acp/idle.rs:109`, `agy_acp/relay/idle.rs:304` | 실행이 없거나 종료됐는지 확인한다. 조용한 실행은 최신 기록과 작업을 대조해 종료를 요청한다. 세션 행 유무에 따라 각각 선택 기록의 변경·부재를 확인한다. |
| Return | `discord/commands/node/movement.rs:384,405,415`, `cluster/intake_router_hook/owner_record/plan.rs:186`, `src/db/channel_home_preferences.rs:56` | 종료 증거를 다시 대조하고 소유자·배정·미시작 입력을 한 트랜잭션에서 바꾼다. 자동 선택은 기본 컴퓨터를 쓴다. |
| Restart | `turn_orchestrator/queued_head/v2.rs:253,576`, `discord/commands/node/movement.rs:143,209,309` | 저장된 대기 상태를 읽는다. 이동 재요청은 같은 세대의 보류를 다시 대조하고 종료를 재확인한다. |
| Refuse | `turn_orchestrator/native_settlement.rs:45,61`, `src/server/routes/channel_clear_api.rs:75`, `discord/commands/node/movement.rs:15,278`, `discord/commands/node.rs:218` | 채널·이유·일부 종료 여부를 돌려준다. 구버전의 참·거짓 응답만 받으면 종료 확인 실패로 안내한다. |

## 진입점과 판정 자료

| 진입점 | 경로와 역할 |
|---|---|
| 명시 선택·자동 선택 | `discord/runtime_bootstrap/gateway_runtime.rs:263` → `discord/commands/node.rs:80,153` → `discord/commands/node/choice.rs:167` → `discord/commands/node/movement.rs:309`. 목적지의 온라인 상태와 명령 수신 가능 여부를 확인한다. |
| 부모·스레드, 로컬·원격 | `discord/commands/node/movement.rs:49,228,259,278` → `session_forwarding.rs:307,610` → `src/server/routes/channel_clear_api.rs:49`. 받은 쪽도 요청자·목적지·가족·접수 잠금을 확인하고 같은 `IdleTargets::run`으로 들어간다. |
| hc·rex와 공식 통신 | `discord/commands/control.rs:247,284,365`, `discord/commands/control/native/settlement.rs:404,444,724`. 화면 실행은 고유 실행과 창의 종료를 확인한다. 기록형 실행은 두 운영체제 경로 모두 전달과 릴레이 종료를 확인한다. |
| 원문 접수·재개 | `discord/router/intake_dispatch/admission.rs:91`, `discord/router/message_handler/intake_turn/agy_recorded.rs:336,595`, `discord/router/message_handler/intake_turn/replay_start.rs:182`. Claude·Codex·agy의 공식 통신이 같은 인증 대기를 사용한다. |
| 일반 제어·자동 정리 | `cluster/intake_router_hook/routine_placement.rs:73`, `discord/commands/control.rs:34`, `agy_acp/idle.rs:92`, `agy_acp/relay/idle.rs:299`. 일반 비우기는 기존 정리 절차를 쓰고 자동 종료는 유휴 시간을 계속 검사한다. |
| 상태 표시 | `discord/turn_presence/activity.rs:942`, `cluster/node_registry.rs:346`, `discord/commands/diagnostics/status_all.rs:102`. 화면의 대기 표시는 전송 여부나 종료를 증명하지 않는다. |

## 모델의 범위

두 글, 한 번의 소유권 이전, 최대 한 번의 재시작을 탐색한다. Ordered는 전송한 글과 남은 글을 순서대로 연결한 결과를 검사한다. Fenced는 전송 중 이동과 증거 없는 이전을 막는다. Once는 로그인 안내 수와 대기 중인 원문을 검사한다. proof는 한 실행에서 고정하며 새 컴퓨터는 로그인된 상태로 둔다. Refuse는 상태를 보존한다. 실제 프로세스·저장소 사이의 모든 중단 시점, 안내 게시 실패, 자동 재개 시한과 최종 도착 여부는 검증 범위 밖이다.
