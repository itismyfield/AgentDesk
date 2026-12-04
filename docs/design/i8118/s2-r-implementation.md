# #8118 S2-R 구현 대조표

스레드 관계는 Discord가 반환한 채널 ID, 실제 스레드 유형, 부모 ID로 확인한다. 관계와 O candidate는 같은 child 저장 구조에서 별도로 읽는다. 부모가 O 미선택인 `Child`도 호스트 정책 조회에 사용할 수 있다. 조회 실패와 상충하는 부모는 `Unresolved`로 읽고, 확인된 비스레드는 `NotChild`로 읽는다.

## SpecS2 전이

| 모델 전이 | 코드 좌표 | 결과 |
|---|---|---|
| `Q14Record`의 `Q14Unselected` | `src/services/tui_o/cutover.rs:221`, `src/services/tui_o/channel_policy/children.rs:166` | 검증된 부모를 기록한다. O candidate는 비어 있다. |
| `Q14Record`의 `Q14Selected` | `src/services/tui_o/channel_policy/children.rs:202`, `src/services/tui_o/cutover.rs:264` | 기존 O 부모 조건으로 candidate를 만든다. Claude writer 정책 연결은 candidate가 있는 경우에만 설치한다. |
| `Q14Record`의 `Q14NonThread` | `src/services/tui_o/cutover.rs:254`, `src/services/tui_o/channel_policy/children.rs:455` | 아직 부모가 확인되지 않은 항목을 정리한다. |
| `Q14ReadFails` | `src/services/tui_o/cutover.rs:258`, `src/services/tui_o/channel_policy/children.rs:470` | 관계를 `Unresolved`로 읽는다. 이미 확보한 writer adoption은 유지하며 성공한 재조회로 관계를 복구할 수 있다. |
| `Q14Conflict` | `src/services/tui_o/channel_policy/children.rs:182`, `src/services/tui_o/channel_policy/children.rs:455` | 다른 검증된 부모 또는 기존 부모와 상충하는 비스레드 결과를 보류한다. |

`Q14RelationshipIndependent`는 `SpecS2`에서 조회 결과별 관계, O candidate 조건, writer 준비 및 첫 입력 예약이 열리지 않음, `Launch`가 비활성임을 검사한다. 실제 호스트 정책 읽기는 `src/services/session_host/thread_host.rs:24`, 기존 실행 확인은 `src/services/session_host/host_decision.rs:171`, 턴 실행 경계는 `src/services/turn_host.rs:157`에 있다. `ThreadHostS1bS2Relation.cfg`와 기존 `ThreadHostS1bS2All.cfg`를 TLC로 확인했다.

## 진입점 전수표

| 진입점 | 관계 증거와 적용 경계 |
|---|---|
| Gateway intake `src/services/discord/router/intake_gate.rs:229` | 현재 공급자 gateway의 `ctx.http`가 조회한 채널을 기록한다. |
| Bootstrap `src/services/discord/session_runtime.rs:396` | 호출자가 제공한 Discord HTTP 응답을 기록한다. 자식 세션 이름, 기존 worktree 복원, 새 worktree 및 cwd 준비는 같은 bootstrap을 통과한다. |
| Headless `src/services/discord/router/message_handler/headless_turn.rs:88` | 현재 Discord context가 조회한 관계를 admission 전에 확보한다. |
| 서버 Discord proxy `src/server/routes/discord.rs:123` | 인가 경로가 사용하는 announce bot REST 응답을 Discord 채널로 해석해 기록한다. 기존 role-map 검증을 거친다. |
| 수동 rebind `src/services/discord/recovery_engine/manual_rebind/mod.rs:291` | 호출자의 공급자 REST 클라이언트를 쓴다. 채널 조회가 시간 초과되면 `Unresolved`로 기록한다. |
| Process thread 출력 `src/services/tui_o/cutover/channel_gate.rs:732` | 예상 부모와 kind가 부팅 O 정책에 일치할 때 그 공급자의 설치된 REST 조회를 사용한다. 실제 부모와 출력 kind는 기존 본문 전달 경계에서 다시 일치시킨다. 호출자는 `src/services/discord/router/message_handler/headless_turn/routine_result_process.rs:59`, `src/services/discord/inflight/host_locator.rs:138`이다. |
| 부팅 예약 입력 `src/services/tui_o/cutover/intake_route/input.rs:28` | 배치 요청의 공급자에 설치된 Discord REST 조회를 사용한다. 오류 시 입력을 보류한다. |
| 새 dispatch 스레드 `src/services/discord/router/message_handler/intake_turn/adk_thread.rs:242` | Discord create 응답을 기록한다. |
| Gateway catch-up `src/services/discord/catch_up/o_threads.rs:55` | 공급자의 Discord active-thread 목록을 사용하며 기존 O catch-up 조건을 적용한다. |
| Claude watcher 복원 `src/services/discord/watchers/lifecycle/restore.rs:189` | 조회된 Discord thread와 일치하는 기존 Claude 재개 증거를 사용한다. `src/services/tui_o/cutover/claude_thread.rs:307`에서 기록한다. |
| Agy shadow 복원 `src/services/discord/runtime_bootstrap/queued_recovery/agy_shadow.rs:48` | 별도 shadow 기록 경계에서 공급자가 조회한 Discord thread를 사용한다. |

이 표의 관계 기록 경계에서 새로 추가한 호스트 판정 우회 호출은 0개다. 새 자식의 호스트 선택·생성·첫 입력·활성화와 배포 후 Discord 및 #7651 census 확인은 후속 조각에 속한다.

시험 범주 ① `checked_thread_relation_is_independent_of_writer_selection`은 같은 checked ID 조회에서 O 미선택 부모, O 선택 부모, 조회 실패, 확인된 비스레드, 부모 충돌과 writer 정책 적용을 확인한다.
