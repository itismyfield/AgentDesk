# Codex 입력: 화면 대신 신호와 대화 기록으로 판정 (#8081)

- 모델: [`CodexInputSignal.tla`](CodexInputSignal.tla). 설정은 `CodexInputSignal*.cfg` 12개, 기대 결과는 `docs/statecharts/expected/input-single-path/CodexInputSignal.tsv`.
- 그림: [지금 흐름](codex-input-signal.chart.mmd)(`AfterFresh`), [이전 흐름](codex-input-signal.before.chart.mmd)(`BeforeLive`). 문구는 [`codex-input-signal.view.mjs`](codex-input-signal.view.mjs).
- 코드 기준: `55cee6b4f7b4a3ef3141201b5f32e4171e637141`(이전 기준 `b2a7b3dbabcffd8a7b56d1e1fc449c2677545136`). 아래 줄 번호는 이 커밋의 `src/services/`에서 센 것이다.

## 규칙

1. **새로 띄운 세션의 첫 글**은 Codex가 쓴 창 제목이 보일 때까지 기다린다. 15초 안에 안 보이면 아무것도 넣지 않고, 폴더 이름을 적은 이유로 거절한다.
2. **이미 떠 있는 세션**에는 바로 넣는다. 승인 창이 떠 있는 동안만 보류한다.
3. **들어갔는지**는 rollout(Codex 대화 기록)에 그 글이 생겼는지로만 본다. 그때까지, 또는 그 글을 기다리는 읽기가 끝날 때까지 다음 글을 막는다.
4. 신호가 없는 창은 지원하지 않는다. 화면을 읽어 메우지 않는다.

## 실측한 신호

Codex 0.179.0과 0.180.0을 Herdr 0.9.5의 pane에서 재었다(Linux, 가짜 응답 서버, 임시 홈). macOS와 실제 OpenAI 서버에서는 재지 않았다.

| 신호 | 0.179.0 | 0.180.0 | 첫 글 전에 AgentDesk에 닿는가 |
|---|---|---|---|
| `SessionStart` 훅 | 첫 Enter 뒤 0.072초 | 첫 Enter 뒤 0.076초 | 아니오. 첫 글을 넣어야 온다 |
| OSC 7501 `state=idle` | 0.538초 | 0.500초 | 아니오. Herdr가 버린다 |
| **창 제목(OSC 0)** | 0.705초 | 0.683초 | **예. 이것 하나만 쓴다** |
| Herdr `agent_status` | 4.07초에 idle | 4.07초에 idle | 오지만 화면 글자로 만든 값이고, 로그인 창도 idle로 읽는다 |

제목이 보이자마자 넣은 첫 글은 두 버전에서 20번 모두 그대로 접수됐다. 셸이 먼저 쓴 제목을 지우지 않으면 0.426초에 셸 제목을 시작으로 잘못 읽는다(2번 중 2번). 그래서 실행 스크립트가 제목을 비우고, 제목이 꺼지지 않게 `tui.terminal_title`을 고정한다.

| 창 | 신호 | 처리 |
|---|---|---|
| 승인 창 | `PermissionRequest` 훅이 바로 오고, 제목의 `Action Required`가 0.83초 뒤에 온다. 답하면 제목이 약 1밀리초 안에 돌아온다 | 훅은 2초 동안, 그 뒤로는 제목으로 보류한다 |
| 폴더 신뢰, 로그인, 업데이트 창 | Herdr로 닿는 신호가 없다 | 미지원. 첫 글이 규칙 1의 이유로 거절된다 |
| 사람이 TUI에서 직접 연 메뉴 | 신호가 없다 | 미지원. 글이 메뉴로 들어갈 수 있다 |

승인 창에 글과 Enter를 넣으면 글은 사라지고 대기 중이던 명령이 승인되어 실행된다(두 버전 모두 재현).

`@파일`이나 `$이름`으로 끝나는 글은 자동 완성 창이 Enter를 먹어 전송되지 않았다. 끝에 공백 하나를 붙이면 두 버전에서 12건 모두 한 번에 전송됐고, rollout에는 공백 없이 남는다.

## 진입점 전수표

| 진입점 | 코드 | 이전 | 지금 |
|---|---|---|---|
| 새 세션의 첫 글, 소유자 있음 | `codex/herdr_turn/first_input.rs:39` → `:125` `write` | 화면이 빈 입력창으로 읽힐 때까지 15초 | `:155` `await_start`(`codex/herdr_turn.rs:566`)가 제목을 기다림 |
| 새 세션의 첫 글, 소유자 없음 | `codex/herdr_turn/first_input.rs:20` → `:125` | 위와 같음 | 위와 같음 |
| 첫 글을 아직 못 받은 실행에 다시 시도 | `codex/herdr_turn.rs:459` `pending_launch` → 첫 글과 같은 길 | 위와 같음 | 위와 같음. 이미 떠 있으면 제목이 있어 바로 넣음 |
| 떠 있는 세션의 다음 글, 소유자 있음 | `codex/herdr_turn.rs:797` → `:860` `followup_write` | 화면에서 입력창과 승인 창을 읽음 | `:868` `signal::admit` 한 번 |
| 떠 있는 세션의 다음 글, 소유자 없음 | `codex/herdr_turn.rs:825` → `:860` | 승인 창 확인 없음 | 위와 같음 |
| 작업 중인 턴에 넣는 글 | `codex/herdr_turn/busy.rs:14` | 화면을 두 번 읽음 | `:20` `signal::admit` 두 번(`codex_tui/busy_inject.rs:130`, `:162`) |
| 승인 창 때문에 보류된 글을 깨우는 감시 | `discord/queue_io/input_owner/effect/codex.rs:69`, `:99` | 화면 | `signal::admit` |
| `/compact` | `codex_tui/input/compact.rs:16`, `:47` | 넣기 전과 Enter 전에 화면 | rollout에 열린 턴이 없고 `signal::admit` 통과 |
| 재시작 뒤 다음 글 | `codex/herdr_turn.rs:178` → `codex/herdr_turn/input_hold.rs:82` | rollout에서 앞 글을 찾음 | 같음. 줄바꿈과 앞뒤 공백을 정리해 비교 |
| `/stop` | `discord/turn_stop/codex_stop_delivery.rs:193`, `:891`, `:914` | 화면에서 승인 창을 읽음 | 이 조각에서 바꾸지 않음 |

## 모델 행동과 코드

| 모델 | 코드 |
|---|---|
| `Boot` | `codex/tui_session_launch/launch_policy.rs:214`(제목 비움), `:221`(제목 고정); `session_host/herdr_host.rs:210` `window_title`; `codex_tui/signal.rs:9` |
| `AskOpens`, `HookExpires` | `claude_tui/hook_server.rs:508` → `codex_tui/readiness.rs:81` `note_hook`; `:142` `permission_asked`; `:23` 2초 |
| `AskTitled`, `AskAnswered`, `Approval` | `codex_tui/signal.rs:15` `admit` |
| `Type`과 보류 시작 | `codex/herdr_turn.rs:876`, `codex/herdr_turn/first_input.rs:164` → `codex/herdr_turn/input_hold.rs:61` `record`; 키는 `codex_tui/host_input.rs:14` |
| `Record`, `ReaderSees` | `codex_tui/rollout_tail/following_source.rs:317` → `codex/herdr_turn/input_hold.rs:26`, `:40` |
| `ReadEnds` | `codex/herdr_turn/input_hold.rs:49` |
| `Restart`, `NextFinds` | `codex/herdr_turn/input_hold.rs:82` `admit_next`, `:138` `in_rollout` |
| `Refuse` | `codex/herdr_turn.rs:566`(시작 신호 없음); `claude/herdr_turn.rs:555` `not_held`(보류 남음) |

## 결과

TLC 1.7.4, `scripts/ci/statecharts_tlc.py`: 12개 모두 기대와 같다. 설정 하나에 3~5초 걸린다.

| 설정 | 뜻 | 기대 |
|---|---|---|
| `AfterFresh` | 새 세션, 못 읽는 상태줄, 승인 창 1번, 재시작 1번 | GREEN |
| `AfterLive` | 떠 있는 세션, 못 읽는 상태줄, 승인 창 2번, 재시작 1번 | GREEN |
| `AfterNoStart` | 신뢰·로그인 창에서 멈춘 새 세션 | GREEN. 키 0개, 이유로 거절 |
| `AfterDropped` | Codex가 글을 버림 | GREEN. 읽기가 끝나면 다음 글이 들어감 |
| `AfterDroppedRestart` | 글을 버렸고, 읽기가 끝나기 전에 재시작 | `ComposerGetsInput` RED. 남은 한계 |
| `BeforeFresh`, `BeforeLive` | 이전 코드, 못 읽는 상태줄 | `ComposerGetsInput` RED. 2026-12-24 사고 |
| `BeforeReadable` | 이전 코드, 읽히는 화면, 재시작 1번 | `NextWaitsForRecord` RED. 키만 보내면 보류를 풀었음 |
| `MutUnchecked` | 승인 확인을 뺌 | `NoKeyIntoApproval` RED |
| `MutTitleOnly` | 제목으로만 승인을 봄 | `NoKeyIntoApproval` RED. 0.83초 틈 |
| `MutShellTitle` | 셸 제목을 지우지 않음 | `NoKeyBeforeStart` RED |
| `MutLocalWrite` | 키를 보내면 보류를 풂 | `NextWaitsForRecord` RED |

규칙은 다섯이다. 시작 전에 키를 넣지 않는다(`NoKeyBeforeStart`). 승인 창에 키를 넣지 않는다(`NoKeyIntoApproval`). 앞 글이 기록에 없으면 다음 글을 넣지 않는다(`NextWaitsForRecord`). 모든 글은 들어가거나 이유와 함께 거절된다(`EveryInputAnswered`). 입력창까지 온 Codex는 모든 글을 받는다(`ComposerGetsInput`).

## 한계

- 판정과 붙여 넣기·Enter를 한 걸음으로 본다. 그 사이에 새로 뜬 승인 창은 막지 못한다. 이전 코드도 같았다.
- Codex가 글을 버렸고 그 읽기가 끝나기 전에 dcserver가 다시 시작하면, 그 실행은 다음 글을 계속 거절한다. `/clear`로 새 실행을 만들면 풀린다. 이전 코드는 키만 보내면 보류를 풀었으므로 이 거절이 없었다.
- 재시작은 훅과 제목 사이의 0.83초보다 오래 걸린다고 본다.
- 작업 중인 턴에 넣는 글은 별도 장부를 쓰고, 이 모델의 보류를 만들지 않는다. `task_started`와 글 기록은 한 걸음으로 본다(실측 간격 50~90밀리초).
