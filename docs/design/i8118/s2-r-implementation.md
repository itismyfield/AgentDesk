<!-- doc-path-refs: removed src/services/discord/router/message_handler/intake_turn/dispatch_runtime.rs -->
<!-- doc-path-refs: removed src/services/discord/inflight/host_locator.rs -->
# #8118 S2-R 구현 대조표
<!-- doc-path-refs: removed src/services/discord/recovery_engine/herdr_row_end.rs src/services/discord/recovery_engine/manual_rebind/mod.rs -->
<!-- doc-path-refs: removed src/services/discord/recovery_engine/restore_inflight.rs -->

스레드 관계는 Discord가 반환한 채널 ID, 실제 스레드 유형, 부모 ID로 확인한다. 관계와 O candidate는 같은 child 저장 구조에서 별도로 읽는다. 부모가 O 미선택인 `Child`도 호스트 정책 조회에 사용할 수 있다. 실제 조회에서 부모를 확인하지 못한 미등록 채널과 상충하는 부모는 `Unresolved`로 읽는다. 조회 전 부팅 예약, 설정된 채널의 조회 오류, 확인된 비스레드는 기존 `NotChild` 판정을 유지한다. 일시적 오류는 이미 확인된 관계를 바꾸지 않는다.

## SpecS2 전이

| 모델 전이 | 코드 좌표 | 결과 |
|---|---|---|
| `Q14Record`의 `Q14Unselected` | `src/services/tui_o/cutover.rs:221`, `src/services/tui_o/channel_policy/children.rs:166` | 검증된 부모를 기록한다. O candidate는 비어 있다. |
| `Q14Record`의 `Q14Selected` | `src/services/tui_o/channel_policy/children.rs:202`, `src/services/tui_o/cutover.rs:264` | 기존 O 부모 조건으로 candidate를 만든다. Claude writer 정책 연결은 candidate가 있는 경우에만 설치한다. |
| `Q14Record`의 `Q14NonThread` | `src/services/tui_o/cutover.rs:254`, `src/services/tui_o/channel_policy/children.rs:456` | 아직 부모가 확인되지 않은 항목을 정리한다. |
| `Q14ReadFails` | `src/services/tui_o/cutover.rs:258`, `src/services/tui_o/channel_policy/children.rs:473` | 미확인·미설정 채널은 `Unresolved`로 읽는다. 확인된 관계와 writer adoption은 유지한다. |
| `Q14Conflict` | `src/services/tui_o/channel_policy/children.rs:183`, `src/services/tui_o/channel_policy/children.rs:456` | 다른 검증된 부모 또는 기존 부모와 상충하는 비스레드 결과를 보류한다. |

`Q14RelationshipIndependent`는 `SpecS2`에서 조회 결과별 관계, O candidate 조건, 부팅 예약 및 비스레드의 tmux 명령 판정, 관계 불명의 보류, 검증된 비O 자식의 부모 정책 상속을 검사한다. 실제 호스트 정책 읽기는 `src/services/session_host/thread_host.rs:24`, 기존 실행 확인은 `src/services/session_host/host_decision.rs:171`, 턴 실행 경계는 `src/services/turn_host.rs:168`에 있다. TLC 구성은 `ThreadHostS1bS2Relation.cfg`와 기존 `ThreadHostS1bS2All.cfg`다.

## 진입점 전수표

| 진입점 | 관계 증거와 적용 경계 |
|---|---|
| Gateway intake `src/services/discord/router/intake_gate.rs:229` | 현재 공급자 gateway의 `ctx.http`가 조회한 채널을 기록한다. |
| Bootstrap `src/services/discord/session_runtime.rs:396` | 호출자가 제공한 Discord HTTP 응답을 기록한다. 자식 세션 이름, 기존 worktree 복원, 새 worktree 및 cwd 준비는 같은 bootstrap을 통과한다. |
| Headless `src/services/discord/router/message_handler/headless_turn.rs:88` | 현재 Discord context가 조회한 관계를 admission 전에 확보한다. |
| 서버 Discord proxy `src/server/routes/discord.rs:143` | role-map 인가 후 announce bot의 성공한 REST 응답을 Discord 채널로 해석해 기록한다. |
| 수동 rebind `src/services/discord/recovery_engine/manual_rebind/mod.rs:291` | 호출자의 공급자 REST 클라이언트를 쓴다. 채널 조회가 시간 초과되면 `Unresolved`로 기록한다. |
| Process thread 출력 `src/services/tui_o/cutover/channel_gate.rs`의 `resolve_process_thread` | 예상 부모와 kind가 부팅 O 정책에 일치할 때 그 공급자의 설치된 REST 조회를 사용한다. 실제 부모와 출력 kind는 기존 본문 전달 경계에서 다시 일치시킨다. 호출자는 `src/services/discord/router/message_handler/headless_turn/routine_result_process.rs:59`, `src/services/discord/inflight/host_locator.rs:138`이다. |
| 부팅 예약 입력 `src/services/tui_o/cutover/intake_route/input.rs:28` | 배치 요청의 공급자에 설치된 Discord REST 조회를 사용한다. 오류 시 입력을 보류한다. |
| 새 dispatch 스레드 `src/services/discord/router/message_handler/intake_turn/adk_thread.rs` | Discord create 응답을 기록한다. |
| Gateway catch-up `src/services/discord/catch_up/o_threads.rs:55` | 공급자의 Discord active-thread 목록을 사용하며 기존 O catch-up 조건을 적용한다. |
| Claude watcher 복원 [T3 이전 restore](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/discord/watchers/lifecycle/restore.rs#L189) | 조회된 Discord thread와 일치하는 기존 Claude 재개 증거를 사용한다. `src/services/tui_o/cutover/claude_thread.rs`의 `record_restored`에서 기록한다. |
| Agy shadow 복원 `src/services/discord/runtime_bootstrap/queued_recovery/agy_shadow.rs` (삭제됨, #8339) | agy `--print` 출력 기록 저장소와 함께 삭제했다. ACP 배달 복구는 `src/services/tui_o/writer/agy_delivery/boot_recovery.rs`의 `selected_destination`에서 공급자가 조회한 Discord thread를 기록한다. |

이 표의 관계 기록 경계에서 새로 추가한 호스트 판정 우회 호출은 0개다. 새 자식의 호스트 선택·생성·첫 입력·활성화와 배포 후 Discord 및 #7651 census 확인은 후속 조각에 속한다.

시험 범주 ① `checked_thread_relation_is_independent_of_writer_selection`은 Discord 응답 기록 경계에서 O 미선택 Herdr 부모, O 선택 tmux 부모, 조회 실패, 확인된 비스레드, 부모 충돌과 writer 정책 적용을 확인한다.

## 라우팅 전용 부모 조회

| 호출부 | 사용 |
|---|---|
| `commands/config.rs:165`, `commands/config/provider_settings.rs:82`, `commands/control.rs:172` | 설정·제어의 부모 바인딩 확인 |
| `queue_io/queued_head_inject.rs:98` | 대기 입력의 부모 경로 확인 |
| `recovery_engine/herdr_row_end.rs:384`, `recovery_engine/restore_inflight.rs:660/705/928` | 기존 복구 경로의 공급자·부모 바인딩 확인 |
| `router/intake_dispatch/policy_channel.rs:199/235`, `router/intake_gate.rs:415` | 라우팅 대상의 부모 바인딩 확인 |
| `router/message_handler/intake_turn.rs:176/311/334/504`, `router/message_handler/intake_turn/dispatch_runtime.rs:26` | 메타데이터, 스레드 이름·보관 또는 dispatch 대상 확인 |
| `session_runtime.rs:173`, [T3 이전 restore](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/discord/watchers/lifecycle/restore.rs#L195) | 기존 세션·watcher 복원의 부모 바인딩 확인 |
| `queue_io/auto_queue_eligibility.rs` | 자동 대기열 진입 조건에서 checked 조회 사용 |

<!-- doc-path-refs: removed src/services/discord/router/message_handler/headless_turn/routine_result_process.rs -->

<!-- doc-path-refs: removed src/services/discord/queue_io/queued_head_inject.rs src/services/discord/queue_io/auto_queue_eligibility.rs -->
