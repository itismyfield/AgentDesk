# 컴퓨터 배정 해제와 로그인 대기

[상태도](NodeMove.chart.mmd) · [안전성 모델](NodeMove.tla) · [검사 설정](NodeMove.cfg)

부모 채널에서 실행 컴퓨터를 고르거나 자동 복귀를 선택하면 자식 스레드까지 검사한다. 접수 후 시작 전이라는 기록이 글과 일치하면 새 담당에게 한 번 넘긴다. 시작 여부를 확인할 수 없는 대기 글은 카드에서 따로 확인한다. 안내한 한 건을 취소한 뒤 이동 조건을 다시 검사하므로 취소에 성공해도 이동은 거절될 수 있다.

이전 컴퓨터에서 글을 이미 전송했거나 전송 권한을 갖고 있으면 이동을 거절한다. 취소하지 않은 글과 로그인 안내 기록은 배정과 입력의 이전이 확정될 때까지 보존한다.

## 전이와 진입점

모델 줄은 `NodeMove.tla`, 구현 경로는 `src/services/` 기준이다. 표에서 `node.rs`는 `discord/commands/node.rs`, `move_node.rs`와 `channel_control/`은 `chat/actions/` 아래, `v2/`는 `turn_orchestrator/queued_head/v2/`, `owner_record/`는 `cluster/intake_router_hook/owner_record/` 아래다. 직접 선택과 자동 복귀는 부모의 메뉴에서 시작하며, 자식 열은 같은 이동에 포함되는 스레드의 처리다.

| 전이와 모델 줄 | 구현 파일과 줄 | 부모 직접 선택 | 자동 복귀 | 자식 스레드 |
|---|---|---|---|---|
| Init 8 | `node.rs:99-178`, `move_node.rs:81-146` | 현재 담당과 세대를 읽는다 | 기본 컴퓨터를 함께 표시한다 | 부모의 담당과 연결된 스레드를 모은다 |
| Auth 16 | `chat/answer/agy/projection.rs:234-241`, `v2/source_admission.rs:733-738` | 로그인 대기 상태를 갱신한다 | 같은 대기를 검사한다 | 자식에서 접수한 글의 대기를 갱신한다 |
| Cancel 25, Drop 20 | `chat/queue.rs:100-201`, `v2/control.rs:90-154` | 기존 단건 취소와 정산을 쓴다 | 취소만으로 기본값이 바뀌지 않는다 | 지정한 스레드에서만 한 건을 뺀다 |
| NewPost 26 | `chat/input/dispatch/admission.rs:241-251,338`, `owner_record/input_start.rs:42` | 새 접수를 대기열에 반영한다 | 같은 접수 잠금을 쓴다 | 자식의 대기열이 바뀐다 |
| Prompt 30 | `owner_record/input_start.rs:107-124`, `turn_orchestrator/queued_head/v2.rs:574-620` | 시작한 글은 취소 후보에서 빠진다 | 시작한 글을 이관하지 않는다 | 전송 권한을 받은 자식은 이동을 막는다 |
| Finish 34 | `chat/actions/control/native/settlement.rs:702-726`, `move_node.rs:407-485` | 답변 종료를 검사한다 | 같은 종료 조건을 쓴다 | 자식의 답변도 끝나야 한다 |
| Offer 38 | `move_node.rs:358-405`, `node.rs:259-272,286-311` | 대기 수와 안 보낼 한 건을 표시한다 | 자동 복귀 선택을 카드에 보관한다 | 해당 스레드의 글로 연결한다 |
| Keep 42 | `node.rs:182-234` | 요청자의 카드만 닫는다 | 이전 설정을 유지한다 | 대기와 담당을 유지한다 |
| Refresh 45 | `move_node.rs:643-693`, `v2/control.rs:90-154`, `node.rs:286-350` | 달라진 대기는 새 확인을 받는다 | 선택을 보존하거나 메뉴를 갱신한다 | 전송 시작이나 글 변경 시 기존 확인을 거절한다 |
| CancelAndMove 52, Destination 49 | `node.rs:210-279`, `move_node.rs:643-735`, `channel_control/receiver.rs:100-140` | 카드를 한 번 소비하고 한 건 취소 후 이동을 다시 요청한다 | 기본 목적지로 같은 순서를 따른다 | 원래 담당이 세대와 대기열을 재검사하고 해당 글만 취소한다 |
| Check 55 | `node.rs:239-258`, `move_node.rs:163-204,487-569,735-811` | 선택한 목적지의 로그인과 현재 담당을 확인한다 | 기본 목적지를 구하고 같은 검사를 한다 | 가족 목록과 각 대기열을 잠금 아래 검사한다 |
| Confirm 59 | `move_node.rs:289-357,571-642,812`, `chat/actions/control.rs:467-546,562-726` | 종료 전후 순서와 미시작 기록을 대조한다 | 같은 대조를 거친다 | 자식 하나라도 확인이 안 되면 중단한다 |
| Return 62 | `move_node.rs:820-885`, `owner_record/plan.rs:195-241`, `src/db/channel_home_preferences.rs:56` | 선택과 담당 변경을 함께 커밋한다 | 지정 해제와 담당 변경을 함께 커밋한다 | 미시작이 확인된 글만 순서대로 이관한다 |
| Release 66 | `move_node.rs:210-255,885-888`, `v2/clear.rs:358-362` | 커밋 뒤 원래 담당을 해제한다 | 복귀 커밋 뒤 해제한다 | 이관이 확인된 자식의 대기를 해제한다 |
| AdvancePending 69 | `owner_record/cleanup.rs:216,267,291,315`, `owner_record/custody.rs:160` | 새 담당이 남은 접수를 이어받는다 | 기본 담당이 이어받는다 | 스레드별로 남은 접수를 이어받는다 |
| Refuse 73 | `move_node.rs:407-485,769-820`, `node.rs:282-351` | 거절 이유와 이미 취소한 글을 알린다 | 설정을 유지한다 | 바쁜 자식이나 확인할 수 없는 대기는 그대로 둔다 |
| Timeout 76 | `chat/actions/channel_control.rs:203-345`, `move_node.rs:571-642,694-734` | 응답을 확인할 수 없으면 이동을 중단한다 | 지정 해제를 보류한다 | 원격 취소를 추정해 이관하지 않는다 |
| Restart 79 | `node.rs:27-58,182-234`, `channel_control/receiver.rs:19-35,100-140`, `owner_record/cleanup.rs:267-315` | 이전 카드로 다시 실행할 수 없다 | 현재 설정에서 다시 고른다 | 원래 담당의 세대와 저장된 접수를 다시 확인한다 |

## 진입점 전수표

| 진입점 | 선택과 전달 | 이동과 거절 |
|---|---|---|
| 부모 채널 직접 선택 | `discord/connect/gateway_runtime.rs:443-449`, `node.rs:182-258` | `move_node.rs:735-897`, `node.rs:282-351` |
| 자동 복귀 | `chat/actions/node/choice.rs:165-188`, `node.rs:239-258` | `move_node.rs:769-885`에서 같은 검사를 거쳐 지정 해제 |
| 자식 스레드 | `move_node.rs:81-146,487-569`, `channel_control/receiver.rs:100-140` | `move_node.rs:358-405,643-734`, `v2/control.rs:90-154`에서 해당 스레드만 취소 |
## 관련 경로

| 경로 | 검사 내용 |
|---|---|
| 로그인 확인 | `chat/actions/channel_control.rs:39-108,155-169`, `chat/actions/channel_control/receiver.rs:27-43`, `platform/binary_resolver.rs:1231-1257`. `org_schema.rs:445-464`에서 채널과 에이전트에 맞는 실행 프로필을 구한다. 대상 컴퓨터가 이 프로필로 기존 로그인 명령을 실행한다. 프로필을 구하지 못하면 확인 불가로 처리한다. 원격이면 HTTP 또는 윈도우 채널 제어로 빈 목록을 보낸다. 구판은 이 목록으로 대화를 종료할 수 없다. 종료값 1이면 이동을 거절한다. 대상의 확인은 4초, 원격 요청은 7초까지 기다린다. 응답에 로그인 값이 없거나 시간이 지나면 기존 이동 절차를 따른다. |
| 부모와 스레드 | `chat/actions/move_node.rs:81-146,487-544`, `chat/state/parts.rs:247`, `tui_o/channel_policy/children.rs:489`, `chat/input/dispatch/writer_hold.rs:16`. 부모와 같은 접수 잠금을 쓰는 스레드는 중복을 제거하고 독립된 잠금도 함께 잡는다. 담당 기록이 없는 자식의 쉬는 세션이나 실행 기록이 다른 컴퓨터를 가리키면 세션을 남긴다. 끊긴 세션의 컴퓨터 번호는 이 판정에서 제외한다. 답변 중이거나 외부 세션이 연결돼 있으면 이동을 거절한다. |
| 원격 수신 | `session_forwarding.rs:307,610`, `src/server/routes/channel_clear_api.rs:38-73`, `chat/actions/move_node.rs:407-485,220-255,546-569`. 송신자·수신자와 가족 구성을 재검사한다. 대기 글을 가진 수신자는 배정 요청 번호가 없으면 거절한다. 성공 응답은 기존 본문과 채널별 전달 번호를 담은 x-agentdesk-node-deliveries 헤더를 보낸다. 구판은 대기 글이 있으면 거절하므로 헤더 없는 성공 응답은 빈 목록으로 처리한다. 이 경우 접수가 완료된 행은 옮기지 않는다. 헤더가 중복되거나 해석할 수 없으면 이전을 확정하지 않는다. |
| hc·rex와 공식 통신 | `chat/actions/control/native/settlement.rs:404,444,729`, `chat/actions/control.rs:274,369`. 화면은 실행과 창을 확인하고 기록형 실행은 두 경로 모두 전달 완료와 릴레이 종료를 확인한다. |
| 원문 접수와 재개 | `chat/input/dispatch/admission.rs:91`, `chat/input/start/intake_turn/agy_recorded.rs:336,595`, `chat/input/start/intake_turn/replay_start.rs:180`. Claude·Codex·agy의 공식 통신은 인증 대기를 공유한다. |
| 일반 제어·자동 정리 | `cluster/intake_router_hook/routine_placement.rs:73`, `chat/actions/control.rs:35`, `agy_acp/idle.rs:92,109`, `agy_acp/relay/idle.rs:299,304`. 일반 비우기는 기존 삭제 절차를 쓰고 자동 종료는 유휴 시간을 검사한다. |
| 표시 | `chat/watch/activity.rs:942`, `cluster/node_registry.rs:346`, `discord/commands/diagnostics/status_all.rs:102`. 대기 표시는 종료나 미전송 증거로 쓰지 않는다. |

## 접수와 이전의 보장

* 공식 통신은 첫 전송 전 인증이 거절되면 원문 번호와 접수 순번을 저장하고 전송 권한을 반납한다. 같은 원문에 대한 안내는 한 번만 요청한다. 재접수 시 앞 글부터 다시 시도한다.
* 전송 직전에 소유 세대와 원문을 다시 확인하고 미시작 증거를 없앤다. 종료 전후 대기열을 대조해 이전 컴퓨터에서 확인한 전달 번호만 새 담당에게 배정한다. 확인한 행이 하나라도 빠지면 커밋하지 않는다.
* 로컬은 커밋 뒤, 원격은 호출자의 소유권 잠금이 풀리고 같은 요청의 커밋을 읽은 뒤 이전 사본을 놓는다. 요청 번호가 바뀌면 각 전달 번호의 소유 세대를 확인한다. 조회에 실패하면 250밀리초 뒤, 다시 실패하면 750밀리초 뒤 재시도한다. 커밋 증거가 없거나 대기열이 바뀌면 삭제하지 않는다.
* 원격 취소는 별도 요청으로 보낸다. 수신자는 부모와 자식 목록, 담당 세대, 글의 위치와 대기열의 일치 여부를 재확인한다. 취소 결과가 확인된 뒤에만 이동을 시도한다.

## 검증 경계

두 글과 한 번의 재시작을 둔다. 첫 글의 시작 여부가 불명확한 경우를 분리하고, 확인 카드의 대기열과 현재 대기열이 같을 때만 첫 글을 취소한다. 이후 이동이 거절돼도 취소는 유지된다. TLC에서 `Ordered`, `Fenced`, `Once`, `Preserved`를 검사했다. 초기 상태 14개에서 총 17,566개, 고유 상태 5,360개, 깊이 13, 미검사 0개로 오류가 없었다.

모델은 글을 순번으로 표현한다. 실제 글과 접수 기록의 대조, 원격 요청과 응답 유실, 카드 렌더링, 실행 환경별 세션 종료는 별도 시험 대상이다. 실환경에서의 전달 횟수는 배포 후 확인해야 한다.

Ordered는 순서와 중복, 유실, 취소된 글의 재등장을 검사한다. Fenced는 전송 권한, 카드와 소유권, 종료 증거를 검사한다. Once는 인증 안내 횟수, Preserved는 커밋 전 접수와 안내 기록을 검사한다. 목적지 로그인 상태는 검사할 때마다 선택한다. 이전 사본 해제와 새 접수는 커밋 뒤 어느 순서로도 진행할 수 있다.
