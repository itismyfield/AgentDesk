# Discord 슬래시 명령 입력 전수표

Discord의 등록 목록은 [`commands::registration::slash_commands`](../src/services/discord/commands/registration.rs)에서 만든다. 아래 경로는 `src/services/chat/` 기준이다.

| 명령 | 인자 | 처리 | 코드 좌표 | 소유 레인 |
|---|---|---|---|---|
| `/resume` | `session_id` | 채널의 작업 경로와 공급자에 맞는 대화를 제안한다. Antigravity에서는 기록된 대화도 확인한다. | [`session_choices`](../src/services/discord/commands/session/autocomplete.rs) | #7678-1 |
| `/resume` | `cwd` | autocomplete: 현재 채널에 열린 작업 경로. 임의 경로 직접 입력도 유지; 경로가 없으면 빈 결과. session_id 선택 시 transcript 위치 자동 탐색은 기존 기능 | `commands/session.rs` | #7678-1 |
| `/status` | `all` | 선택 불리언. true이면 볼 수 있는 채널 전체의 상태를 표시하고, 생략하거나 false이면 현재 채널의 상태를 표시한다. | `commands/diagnostics/mod.rs` (`cmd_status`) | #11394 |
| `/clear` | 없음 | 대상 인자 없음 | `commands/text_commands.rs` | #6486 |
| `/stop` | 없음 | 대상 인자 없음 | `commands/control.rs` | #6486 |
| `/cancel-queued` | `message_id` | 선택 문자열. 현재 actor가 가진 취소 가능한 대기·보관 입력을 autocomplete로 표시하며, 생략하면 실행 중 턴과 전달 중 head를 남기고 비운다 | `commands/control/cancel_queued.rs` | #7678-2 |
| `/skill` | `skill` | 기존 autocomplete 재사용: builtin·runtime cache 이름 / 값 skill 식별자 | `commands/skill.rs` (`autocomplete_skill`) | #7678-1 |
| `/skill` | `args` | 임의 프롬프트 문자열, ID·이름 목록이 아님. 선택지 제외 | `commands/skill.rs` (`args`) | #7678-1 |
| `/model` | 없음 | 이미 실행 후 런타임 모델 선택 UI 제공. 문자열 인자 추가 불필요 | `commands/model_picker.rs` (`cmd_model`), `commands/model_ui.rs` | #7678-1; 설정 저장 #6486 |
| `/node` | 없음 | 이미 실행 후 노드 이름·instance ID 선택 UI 제공 | `commands/node.rs` | #7678-1 |
| `/sidecar` | 없음 | 대상 인자 없음 | `commands/sidecar.rs` | #7678-1 |
| `/fast` | 없음 | 토글, 대상 인자 없음 | `commands/fast_mode.rs` | #7678-1 |
| `/tool-call` | `action` | Claude·Codex TUI 및 Antigravity ACP 도구 카드: detail / minimal / off / status (minimal: REPL 내부 호출 줄 숨김, REPL에 표시되는 수는 같은 묶음 안의 개수) | `commands/tool_call.rs` (`cmd_tool_call`) | #7678-1, #9630 |
| `/thinking` | `action` | 생각 줄(Claude·Codex·agy): on / off / status. 켜면 완성된 줄만 표시 | `commands/tool_call.rs` (`cmd_thinking`) | #9630 |
| `/effort` | `level` | autocomplete: 채널의 provider·모델이 지금 지원하는 effort 값 중 입력 prefix로 시작하는 값(Codex는 모델별, Claude ultra는 capability 확인 시, Antigravity는 agy가 세션을 열 때 알려 온 모델별 단계). 직접 입력도 같은 검증을 지나며 미지원 값은 설정 변화 없이 거절 | `commands/tui_passthrough.rs` (`cmd_effort`) | #8109, #10907 |
| `/compact` | 없음 | 대상 인자 없음 | `commands/tui_passthrough.rs` | #7678-1 |
| `/queue` | `all` | Discord 기본 boolean UI, ID·이름 인자 아님 | `commands/diagnostics/mod.rs` | #7678-1 |
| `/health` | 없음 | 대상 인자 없음 | `commands/diagnostics/mod.rs` | #7678-1 |
| `/allowall` | `action` | 기존 choices: on / off / status | `commands/config.rs` | #6486 |
| `/usage` | `period` | 선택 choices: 한도 기간 / 최근 30일, 생략하면 한도 기간 | `commands/receipt.rs` | #7678-1 |
| `/usage-footer` | `action` | 선택 choices: on / off, 생략하면 현재 채널의 쿼터 표시를 토글 | `commands/usage_footer.rs` | #8141 |
| `/find` | `word` | 찾을 낱말. 임의 문자열이라 선택지 제외 | `commands/find.rs` (`cmd_find`) | #13347 |
| `/find` | `agent` | 선택 autocomplete: 찾을 수 있는 사람에게만 에이전트 이름 / 값 에이전트 id | `commands/find.rs` (`autocomplete_agent`) | #13347 |
| `/find` | `period` | 선택 choices: 최근 7일 / 최근 30일 / 최근 90일, 생략하면 90일 | `commands/find.rs` | #13347 |
| `/help` | 없음 | 대상 인자 없음 | `commands/help.rs` | #7678-1 |
| `/system-prompt` | 없음 | 대상 인자 없음 | `commands/system_prompt.rs` | #7678-1 |
| `/restart` | 없음 | 대상 인자 없음 | `commands/restart.rs` (`cmd_restart`) | #7678-1 |
| `/terminal` | `engine` | 필수 choices: hc / rex. 세션을 끝내고 다음 입력부터 고른 엔진에서 같은 대화를 이어 간다 | `commands/restart.rs` (`cmd_terminal`) | #7583 |
| `/tuimode` | `mode` | 선택 choices: on(화면) / off(공식 통신 방식) / on-new(agy에서 새 대화로 화면), 생략하면 지금 모드 표시. 바꾸면 세션을 끝내고 고른 모드에서 같은 대화를 이어 간다 | `commands/tuimode.rs` (`cmd_tuimode`) | #8834 |

[디스패처 시험](../src/services/discord/connect/gateway_runtime/slash_command_tests.rs)도 같은 목록에서 명령과 인자를 찾는다.
문자열 인자는 autocomplete나 choices가 필요하며, 명시적 예외는 임의 프롬프트인 `skill.args`와 찾을 낱말인 `find.word`다.

권한 검사와 후보 조회는 interaction 생성 시각을 기준으로 같은 기한을 쓴다. 응답 시간과 후보 수, 문자열 길이, 정렬 기준은 [공통 자동완성 처리](../src/services/discord/commands/autocomplete.rs)를 참조한다.
채널 정보는 interaction payload, 같은 guild cache, REST 순서로 한 번 조회해 안내 후보에도 재사용한다.
채널 확인 오류나 durable recovery의 불확정 `Skip`은 확인된 fallback이 없는 한 다른 봇 선택 대신 재시도를 안내한다.

디스패치·카드·에이전트·채널 ID를 직접 받는 등록된 슬래시 명령은 없다.
HTTP API·버튼 custom_id·텍스트 명령을 슬래시 인자로 오인해 새 명령을 만들지 않는다.

## 대기 입력 취소

`/cancel-queued [message_id]`는 현재 봇·채널에서 취소할 수 있는 대기 입력의 메시지 ID를 제안한다. 조회에 실패하면 빈 선택지를 반환한다.

표시는 `작성자 · MM-DD HH:mm · 본문 앞부분`이고 시각은 KST다. 작성자는 로컬 cache를
우선하며 없으면 `user:<id>` 또는 합성 입력 표시를 쓴다. 보관 입력에는 `(보관)`을 붙인다.
공통 검색 제한을 적용하고 이름 조회용 REST 요청은 하지 않는다.

ID를 생략하면 [대기 입력 취소 명령](../src/services/discord/commands/control/cancel_queued.rs)이 대기열을 비운다.
응답에 비운 개수·앞부분·유지한 입력 수를 표시한다. 전달 중 head와 실행 중 턴은 계속 진행하며,
그 결과는 평소처럼 안내될 수 있다. 보관 입력은 같은 commit에서 `enqueued=true`,
`kind=cleared`로 표시하여 재시작·recover 뒤에도 다시 대기시키거나 새 보관 안내를 만들지 않는다.
전송 여부가 불확정인 보관의 원문·attempt·늦은 전달 확인은 보존한다.
저장 실패나 개수 불확정은 성공 0개로 표시하지 않는다.

실제 dispatcher 시험은 `runtime_bootstrap/gateway_runtime/slash_command_tests/cancel_queued_tests.rs`에 있다.
등록, 읽기 전용 후보, 채널·provider·권한, 단일 취소, 저장 오류, 무인자 비우기,
재시작·recover·안내, 잘못된 ID, follower claim, 실행 중 턴과 held watch를 검사한다.
