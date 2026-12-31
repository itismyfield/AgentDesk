# 컴퓨터 배정 해제와 로그인 대기

[상태도](NodeMove.chart.mmd) · [안전성 모델](NodeMove.tla) · [검사 설정](NodeMove.cfg)

이전 컴퓨터에서 원문을 이미 전송했거나 앞으로 전송할 수 있으면 소유권을 넘기지 않는다. 부모와 함께 옮길 스레드도 모두 확인한다. 배정과 입력의 이전이 확정되기 전까지 이전 컴퓨터는 대기 글과 로그인 안내 기록을 보존한다. 아래 소스 경로는 별도 표시가 없으면 `src/services/` 기준이다.

## 전이와 코드

| 전이 | 구현 위치 | 조건과 결과 |
|---|---|---|
| Auth | `agy_acp/relay/recorded_turn.rs:2234`, `chat/answer/agy/producer.rs:969`, `chat/answer/agy/projection.rs:194`, `turn_orchestrator/queued_head/v2.rs:563` | 첫 전송 전 인증 거절이면 원문 번호와 접수 순번을 저장하고 전송 권한을 반납한다. 같은 원문에 대한 안내는 최초 한 번만 요청한다. |
| Cancel | `chat/queue.rs:113`, `turn_orchestrator/queued_head/v2/control.rs:60,113` | 취소한 원문을 대기열에서 뺀다. 미시작 영수증이 남아 있어도 다음 배정 때 이 글을 다시 보내지 않는다. |
| NewPost | `turn_orchestrator/queued_head/v2/source_admission.rs:737,813`, `turn_orchestrator/queued_head/v2.rs:577,638` | 새 접수로 순번이 바뀌면 앞 글부터 다시 시도한다. 뒤 글을 앞 글에 합치지 않는다. |
| Prompt | `cluster/intake_router_hook/owner_record/input_start.rs:55`, `agy_acp/relay/recorded_turn.rs:727,1402`, `chat/answer/agy/producer.rs:1474`, `cluster/intake_router_hook/owner_record/output.rs:35,133` | 공식 통신은 전송 직전에 소유 세대와 원문을 다시 확인하고 미시작 증거를 없앤다. 이후 전송이 불확실하면 이관을 막는다. |
| Finish | `chat/answer/agy/replay.rs:550`, `chat/answer/agy/plan.rs:77`, `chat/session/idle_cleanup.rs:463` | 전달 종료와 완료 답변의 복원 가능성을 검사한다. |
| Check | `chat/actions/move_node.rs:598-650`, `turn_orchestrator/queued_head/v2.rs:538` | 첫 비동기 요청 전에 부모의 접수를 잠근다. 선택한 컴퓨터에서 AI 로그인이 필요하면 대화를 종료하지 않고 잠금을 풀고 AI 이름을 표시한다. 스레드 중 독립된 접수 경로는 해당 소유권을 잠그기 전에 추가로 잠근다. 앞 글의 실행 권한이 없는지, 미시작 영수증의 원문·출처·소유 세대가 맞는지 읽어서 대조한다. |
| Confirm | `chat/actions/move_node.rs:226`, `chat/actions/control.rs:274,369`, `chat/actions/control/native/settlement.rs:668,729`, `turn_orchestrator/queued_head/v2/clear.rs:360`, `chat/session/idle_cleanup.rs:383` | 모든 대상의 전달과 실행 종료를 확인한다. 대화 비우기의 취소 대상에서 대기 원문과 이미 안내한 보관 기록을 빼고 비우기 뒤에도 대기열이 같은지 확인한다. |
| Return | `chat/actions/move_node.rs:691-755`, `cluster/intake_router_hook/owner_record/plan.rs:186`, `src/db/channel_home_preferences.rs:56` | 부모·스레드의 종료 증거를 대조한다. 이전 세대의 미전송 글과 새 소유자·배정을 같은 트랜잭션으로 확정한다. 다른 컴퓨터에 남긴 미배정 자식은 유효한 세션이 한 컴퓨터에만 있으면 그 컴퓨터를 같은 트랜잭션에서 담당으로 기록한다. 접수 완료 행 중 이전 컴퓨터가 실제 대기열에서 대조한 전달 번호만 다시 배정한다. 검증된 행이 하나라도 빠지면 트랜잭션을 취소한다. |
| Release | `chat/actions/move_node.rs:178,188,223,758`, `turn_orchestrator/queued_head/v2.rs:551` | 로컬은 커밋 뒤, 원격은 호출자의 소유권 잠금이 풀리고 같은 배정 요청의 커밋을 읽은 뒤 이전 사본을 놓는다. 다음 배정으로 요청 번호가 바뀌었으면 각 전달 번호의 소유 세대가 실제로 전진했는지 확인한다. 저장소 조회가 실패하면 250밀리초 뒤에 다시 확인하고, 또 실패하면 750밀리초 뒤에 마지막으로 확인한다. 커밋 증거가 없거나 대기열이 바뀌었으면 삭제하지 않는다. |
| AdvancePending | `cluster/intake_router_hook/owner_record/cleanup.rs:216,241-264`, `cluster/intake_router_hook/owner_record/custody.rs:156` | 이전이 확정된 글은 새 소유자의 계획으로 접수한다. 실패한 이동은 기존 작업자가 다시 가져갈 보류 행을 만들지 않는다. |
| Refuse | `turn_orchestrator/native_settlement.rs:45,61`, `src/server/routes/channel_clear_api.rs:68`, `chat/actions/move_node.rs:19,392`, `discord/commands/node.rs:220` | 한 채널만 거절해도 소유자와 대기 글은 그대로 둔다. 채널·이유·일부 종료 여부를 전달한다. |
| Timeout | `chat/session/idle_cleanup.rs:429`, `chat/actions/move_node.rs:392,501-507` | 릴레이 종료나 전달 요청이 끝나지 않으면 이전을 확정하지 않는다. 늦게 수신 측이 성공해도 배정 커밋 또는 후속 세대의 이전 증거가 없으면 대기열을 비우지 않는다. |
| Restart | `turn_orchestrator/queued_head/v2.rs:253,577`, `chat/actions/move_node.rs:192,431` | 커밋 전 중단 시 기존 대기 글과 접수 순번을 복원한다. 커밋 뒤에는 새 소유 세대가 전송 권한을 갖는다. |

## 진입점 전수표

| 진입점 | 경로와 역할 |
|---|---|
| 명시 선택·자동 선택 | `discord/connect/gateway_runtime.rs:263` → `discord/commands/node.rs:91,170-246` → `chat/actions/node/choice.rs:173` → `chat/actions/move_node.rs:598`. 기본 컴퓨터, 온라인 상태, 명령 수신 가능 여부를 확인한다. |
| 로그인 확인 | `chat/actions/channel_control.rs:39-106,153-166`, `chat/actions/channel_control/receiver.rs:27-43`, `platform/binary_resolver.rs:1231-1257`. `org_schema.rs:445-464`에서 채널과 에이전트에 맞는 실행 프로필을 구한다. 대상 컴퓨터가 이 프로필로 기존 로그인 명령을 실행한다. 프로필을 구하지 못하면 확인 불가로 처리한다. 원격이면 HTTP 또는 윈도우 채널 제어로 빈 목록을 보낸다. 구판은 이 목록으로 대화를 종료할 수 없다. 종료값 1이면 이동을 거절한다. 대상의 확인은 4초, 원격 요청은 7초까지 기다린다. 응답에 로그인 값이 없거나 시간이 지나면 기존 이동 절차를 따른다. |
| 부모와 스레드 | `chat/actions/move_node.rs:78,127,442-474`, `chat/state/parts.rs:247`, `tui_o/channel_policy/children.rs:489`, `chat/input/dispatch/writer_hold.rs:16`. 부모와 같은 접수 잠금을 쓰는 스레드는 중복을 제거하고 독립된 잠금도 함께 잡는다. 담당 기록이 없는 자식의 쉬는 세션이나 실행 기록이 다른 컴퓨터를 가리키면 세션을 남긴다. 끊긴 세션의 컴퓨터 번호는 이 판정에서 제외한다. 답변 중이거나 외부 세션이 연결돼 있으면 이동을 거절한다. |
| 원격 수신 | `session_forwarding.rs:307,610`, `src/server/routes/channel_clear_api.rs:45,78`, `chat/actions/move_node.rs:370,192,417-425`. 송신자·수신자와 가족 구성을 재검사한다. 대기 글을 가진 수신자는 배정 요청 번호가 없으면 거절한다. 성공 응답은 기존 본문과 채널별 전달 번호를 담은 x-agentdesk-node-deliveries 헤더를 보낸다. 구판은 대기 글이 있으면 거절하므로 헤더 없는 성공 응답은 빈 목록으로 처리한다. 이 경우 접수가 완료된 행은 옮기지 않는다. 헤더가 중복되거나 해석할 수 없으면 이전을 확정하지 않는다. |
| hc·rex와 공식 통신 | `chat/actions/control/native/settlement.rs:404,444,729`, `chat/actions/control.rs:274,369`. 화면은 실행과 창을 확인하고 기록형 실행은 두 경로 모두 전달 완료와 릴레이 종료를 확인한다. |
| 원문 접수와 재개 | `chat/input/dispatch/admission.rs:91`, `chat/input/start/intake_turn/agy_recorded.rs:336,595`, `chat/input/start/intake_turn/replay_start.rs:180`. Claude·Codex·agy의 공식 통신은 인증 대기를 공유한다. |
| 일반 제어·자동 정리 | `cluster/intake_router_hook/routine_placement.rs:73`, `chat/actions/control.rs:35`, `agy_acp/idle.rs:92,109`, `agy_acp/relay/idle.rs:299,304`. 일반 비우기는 기존 삭제 절차를 쓰고 자동 종료는 유휴 시간을 검사한다. |
| 표시 | `chat/watch/activity.rs:942`, `cluster/node_registry.rs:346`, `discord/commands/diagnostics/status_all.rs:102`. 대기 표시는 종료나 미전송 증거로 쓰지 않는다. |

## 검증 경계

두 글과 첫 글 취소, 소유권 이전 한 번, 최대 한 번의 재시작을 탐색한다. Ordered는 순서·중복·유실·취소 글의 재등장, Fenced는 전송 중 이동과 증거 없는 이전, Once는 인증 안내 횟수, Preserved는 이전 확정 전의 접수 상태와 안내 기록 보존을 검사한다. Refuse, Timeout, Restart는 진행 중인 확인을 포기할 수 있다. AdvancePending과 이전 사본 해제는 커밋 뒤 어느 순서로도 진행할 수 있다. proof는 고정한다. Check마다 대상 컴퓨터의 로그인 상태를 다시 선택한다. 로그인이 필요하면 Fenced가 기존 소유자와 열린 접수 상태를 확인한다. 확인할 수 없으면 이전 후 로그인 여부를 두 경우 모두 탐색한다. 실제 게시 실패, 커밋 직후 이전 컴퓨터가 꺼졌을 때 사본 삭제 시점, 최종 도착 시한은 모델의 증명 범위 밖이다.
