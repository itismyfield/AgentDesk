# 채널과 스레드의 현재 담당자

[차트](ChannelOwner.chart.mmd) · [컴퓨터 배정 변경](../i11360/NodeMove.report.md) · [연결한 스레드 시작](../i11414/AttachedThreadStart.report.md)

한 채널의 키는 정규화한 제공자와 실제 채널 번호다. 스레드는 자기 번호로 구별한다. 부모에게서 기본 설정을 물려받아도 담당 세대는 각자 가진다. `intake_session_owners`의 최신 세대가 활성일 때 그 행의 컴퓨터가 맡는다. 등록 중인 스레드와 해제 요청 중인 스레드도 담당자는 있지만 새 인수를 막는다. 세대가 전혀 없는 일반 채널만 기존 세션을 입력 경로의 단서로 쓴다. 종료된 세대에서 과거 세션으로 돌아가지 않는다.

세대별 고유성과 활성 행 상한은 `migrations/postgres/0094_intake_session_owners.sql:42,51`, 조회는 `migrations/postgres/20261230033000_channel_owner.sql:1`에 있다. 한 트랜잭션 안에서 소유권을 바꾼다. 새 세대의 저장문은 `src/db/channel_custody_lock.rs:35` 한 곳이다. 실행 위치, 사용자가 선택한 기본 컴퓨터, 이미 받은 입력의 전달 대상은 각각 수명이 다르다.

담당자가 A에서 B로 바뀌어도 이미 실행 중인 턴은 A에 남을 수 있다. 이때 새 입력은 B가 받고 중단·종료·전체 정지는 A의 실행을 찾는다. 실행 위치는 세션 훅이 갱신한다. 이전 판이 첫 훅 전에 연결을 해제할 수 있도록 등록할 때도 `sessions.instance_id`에 초기 위치를 넣는다. 세 컴퓨터 모두 이 수정을 포함한 판을 실행하고 구판으로 되돌릴 필요가 없어진 뒤, 첫 훅 전의 연결 해제와 창 복구를 대체할 근거를 마련한 다음 이 초기 쓰기만 제거한다.

## 전이와 쓰기 진입점

아래 경로는 `src/` 기준이다. 표 안의 `router/`는 `services/cluster/intake_router_hook/`, `record/`는 그 아래 `owner_record/`, `external.rs`는 `db/dispatched_sessions/hosted_execution/external.rs`, `binding.rs`는 `services/chat/session/adopt/binding.rs`다.

| 전이 | 진입점과 조건 | 변경이 일어나는 곳 |
|---|---|---|
| Acquire | 입력 승격 또는 사용자 배정. 세대가 없고 외부가 점유하지 않음 | `record/custody.rs:230`, `services/chat/actions/move_node.rs:583` → `router/owner_record.rs:74,81`에서 0세대 |
| Adopt | 입력이 도착하고 원장에 행이 없을 때 기존 로컬 세션 한 개와 실행 표식을 확인 | `router/o_input/fallback_route.rs:92,183,272` → `record/adoption.rs:25,37,50`에서 0세대와 정리용 실행 증거 |
| Register | 외부 대화를 빈 스레드에 연결. 채널과 제공자 세션을 잠그고 사용 여부를 재검사 | `services/chat/session/adopt.rs:276` → `binding.rs:290` → `external.rs:126,149,157,172`에서 1세대, 대화 식별자와 등록 상태 |
| Manage | 첫 설정 확정. 일반 입력을 받을 수 있게 바꾸며 같은 세대 유지 | `services/runtime_store/channel_prefs.rs:158` → `external.rs:232` |
| Keep | 승격 시 같은 담당자가 계속 처리 | `record/custody.rs:228,241`에서 기존 세대로 입력을 처리 |
| Transfer | 입력 승격 또는 컴퓨터 배정 변경. 앞 세대와 담당자가 모두 맞아야 함 | `record/custody.rs:222`, `services/chat/actions/move_node.rs:580` → `router/owner_record.rs:154,173,178`. 이전 행을 superseded로 바꾸고 다음 세대 추가. 불일치 시 호출자가 커밋하지 않음 |
| TurnHook | 턴 시작과 실행 보고. 담당 세대를 바꾸지 않고 세션의 실제 위치를 갱신 | `db/dispatched_sessions/canonical_identity.rs:131,484` → 기존 세션은 `db/dispatched_sessions/hook_update.rs:28` |
| Hold | 이전 실행 종료 대기, 사용 불가 또는 세대 충돌. 대기 중인 입력은 담당 권한을 갖지 않음 | `record/cleanup.rs:54,146,216`, `record/custody.rs:177,183,218,235`. 이전 담당자가 응답하지 않을 때는 승격 조건을 다시 확인하고 정리 의무를 이전 세대에 남김 |
| Request | 본인 해제, 종료 요청, 스레드 삭제. 바인딩이 있을 때 새 인수 차단 | `binding.rs:342,351`, `server/routes/session_termination.rs:202`, `services/discord/receive.rs:148` → `external.rs:199,207,227` |
| Release | 응답 종료 확인 후 연결과 해당 세대 종료, 남은 입력 정산 및 통지 | `services/chat/recovery/boot/owner_cleanup.rs:132`, `services/chat/answer/agy/autonomous/screens.rs:167` → `binding.rs:362,444,505` → `record/plan.rs:338`, `external.rs:267,275,282` |
| Reacquire | 이미 비활성 세대만 있는 일반 채널에서 Acquire와 같은 두 진입점. 해제한 외부 스레드는 제외 | `router/owner_record.rs:74,85,87`, `external.rs:64`에서 재점유 여부 확인 후 다음 세대 |

## 진입점별 읽기와 재시작

| 진입점 | 근거와 판정 |
|---|---|
| 글 수신, 보류 입력 승격 | `router/o_input.rs:10,33` → `router/o_input/fallback_route.rs:315,323` → `record/cleanup.rs:280,292`. 원래 계획의 세대와 현재 세대를 재검사한다. |
| 이전 실행 정리, 재시작 후 승격 | `services/chat/recovery/boot/owner_cleanup.rs:197,239,245` → `record/cleanup.rs:171,256,268` → `record/custody.rs:156`. 전달의 세대 표식과 정리 결과를 대조한다. |
| 수동 배정과 해제 | `services/discord/commands/node.rs:216` → `services/chat/actions/move_node.rs:505,511,580,587,609`. 가족별 소유권과 설정 변경을 커밋한 뒤 설정의 개정 번호를 메모리에 반영한다. |
| 일반 입력, 루틴과 명령 | `services/cluster/intake_router_hook.rs:196,258,278,362`, `router/routine_placement.rs:13,55,83,126` → `router/session_owner.rs:82,149`. 현재 담당자가 끊겼을 때 과거 세션으로 보내지 않는다. 처음 만드는 스레드에는 부모 세대를 지정하지 않는다. |
| 카드, 인계, 위임 | `server/routes/agents.rs:702`, `server/routes/agents_turn_deliver/channel.rs:238`, `server/routes/agents_turn_deliver/card.rs:25,57`, `services/agents/delegation.rs:955,979`. 활성 담당자가 있으면 그쪽으로만 전달을 시도한다. |
| 제어와 초기화 | `services/chat/actions/session_owner.rs:45,91,115,207`. 현재 담당자와 실제로 살아 있는 실행의 위치를 각각 검사한다. |
| 부팅, 실행 허가와 출력 | `services/chat/recovery/boot/owner_execution.rs:225`, `services/chat/recovery/boot/queued_held.rs:22`, `services/tui_o/ownership/execution.rs:257,284,306`, `db/o_channel_activation/owner.rs:17`. 허가의 컴퓨터와 세대가 원장과 맞아야 한다. |
| 이전 형식으로 해제된 스레드 | `bootstrap.rs:176` → `binding.rs:538` → `external.rs:237`. 이미 종료한 세대의 흔적만 확인하고 새 담당자를 만들지 않는다. |
| 취소와 강제 종료 | `services/session_forwarding/cancel_lookup.rs:66`, `services/session_forwarding/acp_cancel.rs:60`, `db/dispatched_sessions/termination.rs:67,143,168`. 실행지로 전달하고 잠금과 종료 때 같은 위치와 턴을 재확인한다. |
| 전체 정지와 고아 턴 | `services/chat/stop/everything.rs:120,152`, `services/chat/answer/agy/boot_recovery.rs:691,702`. 이 컴퓨터에서 실행한 턴을 선별한다. 고아 턴은 위치·실행 증거·활성 여부도 검사한다. |
