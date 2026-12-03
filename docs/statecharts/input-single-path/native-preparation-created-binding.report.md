# #8614 재시작 뒤 첫 입력의 실행 바인딩

기준 커밋은 `59a4a5d657`이다. 키를 열기 전에 채널·Claude provider·논리 owner·실행 nonce를 함께 확인한다. 옛 실행이 같은 전사를 쓰던 경우에도 검증된 새 launch의 바인딩 이벤트를 기록한다. 현재 실행에 맞는 `Bound`의 세션·경로와 파일 경계를 읽어 큐 원본의 pin으로 보존한다.

## 모델 전이

아래는 `NativeInputPreparation.tla`의 `CreatedBinding*` 설정에서 사용하는 전이다.

| 전이 | 코드 좌표와 조건 |
|---|---|
| `Init` | `src/services/discord/router/message_handler/provider_dispatch/owner_input.rs:1477`의 Cold 경로가 기존 큐 원본을 새 실행의 첫 입력에 인계한다. 로그에는 이전 실행의 바인딩이 남아 있다. |
| `RuntimeReady` | `src/services/claude.rs:1830`에서 spawn marker를 기록한다. `src/services/claude/first_input.rs:92`와 `src/services/tui_prompt_dedupe/runtime_binding/pane_registration.rs:222`에서 현재 launch를 확인해 등록하고, `src/services/session_host/created_input.rs:65`에서 다시 읽는다. Herdr는 `src/services/claude/herdr_turn/first_input.rs:138`에서 attach가 넘긴 nonce의 기존 바인딩을 요구한다. |
| `Prepare` | `src/services/discord/router/message_handler/provider_dispatch/owner_input.rs:1606`의 Created 콜백과 `src/services/discord/turn_finalizer/native_prepare.rs:156`의 native 티켓 등록이 큐 custody를 정한다. |
| `PinRuntime` | `src/services/discord/turn_finalizer/native_binding.rs:48`과 `src/services/tui_prompt_dedupe/binding_events/current_binding.rs:13`에서 현재 nonce의 최신 `Bound`와 이후 이벤트를 확인한다. `src/services/turn_orchestrator/queued_head/v2/cold_source.rs:15`가 파일 경계와 이벤트 seq를 저장한다. |
| `ReplaceRuntime` | `src/services/discord/turn_finalizer/native_binding.rs:60`에서 교체된 tmux nonce를 보류한다. `src/services/tui_input/target_epoch.rs:19`와 `:51`가 잇따른 pane·실행 교체를 키 직전에 확인한다. 이후 바인딩의 교체와 Pending의 명시적 종료도 `current_claude_bound`에서 보류한다. |
| `AnyKey` | `src/services/discord/router/message_handler/provider_dispatch/owner_input/native_input.rs:102`의 pin 성공이 provider leaf를 연다. tmux는 `src/services/claude_tui/readiness/mod.rs:487`에서 전사와 readiness를 재확인하고, `src/services/claude_tui/busy_inject/stash.rs:57`에서 owner의 첫 키 승인을 확인한다. |
| `NotSent` | `src/services/discord/router/message_handler/provider_dispatch/owner_input/native_input.rs:106`에서 pin 실패를 키 전 거부로 남긴다. 같은 파일의 `:111`에서 키 없는 시도를 정리한다. |
| `Restart` | `src/services/discord/runtime_bootstrap/native_input.rs:23`과 `src/services/discord/turn_finalizer/native_restore.rs:423`에서 저장된 custody를 복원한다. |

TLC 1.7.4로 안전성과 활성 속성을 검증했다. `CreatedBindingFixed`는 128개 상태에서 첫 입력이 키까지 진행했다. `CreatedBindingOldOnly`는 48개 상태에서 옛 바인딩만 있으면 원본을 보존했다. `CreatedBindingReplaced`는 240개 상태에서 키 전 교체가 일어난 시도를 보류했다. 기존 `NativePreparationFixed`도 320개 상태에서 통과했다.

## 입력 및 복구 진입점

| 진입점 | 코드 좌표 | 바인딩과 키 권한 |
|---|---|---|
| 새 primary 입력 | `src/services/discord/router/message_handler/provider_dispatch/owner_input.rs:1305` | `for_front`가 primary의 episode를 준비한다. Cold면 Created 콜백을 거친다. |
| 새 follower 입력과 큐 재시도 | `src/services/discord/router/message_handler/provider_dispatch/owner_input.rs:1449` | 같은 Created 콜백과 pre-key pin을 사용한다. follower는 primary 권한을 빌리지 않는다. |
| 새 tmux 실행 | `src/services/claude/first_input.rs:72` | 직접 만든 spawn 증거를 host에 넘긴다. 현재 실행을 확인하고 등록한 뒤 Created로 인계한다. |
| 새 Herdr 실행과 Pending attach | `src/services/claude/herdr_turn.rs:324`, `src/services/claude/herdr_turn/first_input.rs:123` | attach가 확인한 nonce와 논리 owner의 기존 바인딩을 확인한다. |
| 기존 tmux/Herdr 입력 | `src/services/discord/router/message_handler/provider_dispatch/owner_input.rs:1649`, `src/services/claude/herdr_turn/first_input.rs:156` | 티켓에 기존 소스가 있으면 그대로 사용한다. pre-source 티켓은 새 등록 없이 pin을 읽는다. |
| 키 전 보류, 원본 재시도 | `src/services/discord/router/message_handler/provider_dispatch/owner_input/native_input.rs:111`, `:188` | NotSent 증거와 일치하는 pin만 해제한다. 큐에서 새 시도가 시작되면 다시 pin한다. |
| 키 뒤 라이브 소스 복구 | `src/services/discord/turn_finalizer/native_supply.rs:681`, `src/services/discord/turn_finalizer/native_binding.rs:168` | 저장한 pin에서 Pending을 해소하고 정확한 소스를 게시한다. |
| 키 뒤 부트 복구 | `src/services/discord/runtime_bootstrap/native_input.rs:23`, `src/services/discord/turn_finalizer/native_restore.rs:493`, `src/services/discord/turn_finalizer/native_supply.rs:349`, `:564` | 저장한 티켓과 결과를 재채택하고 정산한다. 키를 다시 보내지 않는다. |

## 검증 증거

- **①** `first_thread_input_after_restart_uses_current_execution`은 옛 nonce의 바인딩만 있던 스레드에 첫 입력을 보낸다. 현재 nonce의 pin과 paste·Enter 각 1회를 확인하며, 등록 뒤 nonce를 교체한 경우 두 키 효과를 0회로 확인한다.
- **⑥** `NativePreparationCreatedBinding{Fixed,OldOnly,Replaced}.cfg`는 위 TLC 설정이다.
- ⏳ 교차 검증은 `burn/i8459-notice`의 `b33c441783`과 기존 `regrants_of_one_held_original_post_its_notice_once_and_edit_it`을 기준으로 한다. `adk-engine`에서 `i8459-notice-red3`는 해당 시험 1개가 실패했고 `i8459-notice-t2`는 같은 시험이 통과했다.
- 배포 E2E는 이전 바인딩을 보존한 채 재시작한 같은 스레드에 첫 입력을 한 번 보내고, 입력 메시지 ID·답 본문 메시지 ID·배포 전체 SHA를 이 보고서에 남긴다.
