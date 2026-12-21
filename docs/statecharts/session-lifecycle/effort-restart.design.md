# Herdr에서 `/effort`를 적용하는 경계 (#8109)

Claude는 현재 실행의 준비된 pane에 설정을 적용한다. 적용을 위해 프로세스를 끊거나 같은 입력을 다시 보내지 않는다. Codex는 저장된 옵션과 실제 실행 옵션이 다를 때 기존 실행의 신원을 먼저 확인한다. 종료가 확인된 실행의 원래 thread만 이어갈 수 있다. 확인할 수 없거나 그사이 실행이 바뀌면 새 세션으로 대신 진행하지 않는다.

| 경계 | 보존할 계약 | 근거 |
|---|---|---|
| Codex 재시작 | 캡처한 실행을 종료한 뒤에만 변경을 저장한다. 중단한 턴에만 이어하기를 발행한다. 자연 종료나 아직 시작하지 않은 입력은 중단된 턴이 아니다. | [Herdr 재시작](../../../src/services/discord/commands/effort_restart/herdr.rs), [복구](../../../src/services/discord/commands/effort_restart/recovery.rs) |
| 재개와 새 실행 | 의도에 기록된 원래 thread와 새 실행 nonce를 구분한다. fresh 요청은 resume 명령을 허용하지 않는다. | [발사 정책](../../../src/services/codex/tui_session_launch/launch_policy.rs), [재개 근거](../../../src/services/codex/herdr_turn/restart_intent.rs) |
| 대기열과 취소 | 실행되지 않은 사용자 입력은 보존한다. 이미 게시한 기록을 다시 게시하지 않는다. 요청을 취소하거나 명시적으로 초기화한 뒤 옛 이어하기를 새 턴에 적용하지 않는다. | [재시작 의도](../../../src/services/discord/commands/effort_restart/intent.rs), [동일 원본 종료](../../../src/services/tui_o/writer/restart_end.rs) |

형식 모델의 양성 사례와 반례는 [EffortHerdrResume](EffortHerdrResume.tla) 및 [검증 결과](effort-herdr-resume.report.md)에 있다. 옛 tmux 실행기를 위한 재기동 단계는 현재 세션 호스트 계약에 포함되지 않는다.
