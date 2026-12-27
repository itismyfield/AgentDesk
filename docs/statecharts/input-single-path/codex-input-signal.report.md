# Codex 입력: 화면 대신 신호와 대화 기록으로 판정 (#8081)

- 모델: [`CodexInputSignal.tla`](CodexInputSignal.tla). 설정은 `CodexInputSignal*.cfg` 13개, 기대 결과는 `docs/statecharts/expected/input-single-path/CodexInputSignal.tsv`.
- 그림: [지금 흐름](codex-input-signal.chart.mmd)(`AfterFresh`), [이전 흐름](codex-input-signal.before.chart.mmd)(`BeforeLive`). 문구는 [`codex-input-signal.view.mjs`](codex-input-signal.view.mjs).
- 아래 코드 경로는 `src/services/` 기준이다. 모델과 그림은 #8081 당시의 판정을 설명한다. hc와 rex에서 쓰는 신호와 모델의 차이는 아래에 따로 적었다.

## 규칙

1. **첫 글**은 hc·rex의 루트 OSC 7501 보고를 최대 15초 기다린다. 첫 보고가 오거나 대기 시간이 지나면 전송을 시도한다. 그 전에 취소되거나 프로그램이 끝나면 보내지 않는다. 호스트가 아직 준비되지 않았다고 거절하면 준비 대기 시간 안에서 다시 시도한다.
2. **후속 글**은 실행이 살아 있고 상태를 읽을 수 있어야 한다. 같은 실행과 대화 기록에 2초 이내의 `PermissionRequest`가 있으면 보류한다. `state=blocked`일 때는 `kind=question`이고 해당 실행이 승인을 건너뛴다는 기록이 확인될 때만 보낸다. 권한·인증·종류 누락·알 수 없는 종류는 모두 보류한다.
3. **첫 턴 시작**은 호스트의 시작 확인, 실행에 대응하는 입력 기록, 새 작업 시작 또는 턴 번호 증가로 확인한다. 전송 뒤 최대 10초간 시작을 확인한다. 앞 턴이 이미 작업 중이면 그 작업을 새 턴으로 세지 않는다. 시작한 실행은 소스와 연결한 뒤 rollout을 읽는다.
4. 창 제목이나 화면 글자를 판정에 쓰지 않는다. 첫 입력에는 규칙 2의 질문 예외를 적용하지 않는다.

## 실측한 신호

Linux에서 Codex 0.180.0을 임시 홈과 독립 PTY로 실행했다. 로컬 응답 서버가 도구 호출을 내보내고 실제 Codex가 창을 열 때 쓴 OSC 7501을 관찰했다. hc와 rex의 전달 및 Discord 입력은 이 측정 범위 밖이다.

| 창 | Codex가 보낸 신호 | 후속 입력 판정 |
|---|---|---|
| 명령 실행 권한 요청 | `state=blocked:app=codex:kind=permission` | 보류한다. 훅이 먼저 도착하면 2초 동안 훅만으로도 보류한다. |
| 두 선택지 질문 | `state=blocked:app=codex:kind=question` | 읽기 전용과 승인 생략 실행에서 모두 같은 종류가 왔다. 승인 생략 근거가 있고 최근 권한 요청이 없을 때만 보낸다. |
| 시작 시 로그인 방식 선택 | 10초 관찰 중 OSC 7501 보고가 없었다. | 종류가 빠진 보류 보고와 구별한다. 실행 중 `kind=auth`가 오면 보류한다. |

관찰한 두 보류 보고에는 모두 종류가 있었다. 인증 보고와 종류가 없거나 알려지지 않은 보고의 처리는 `a_codex_question_accepts_input_only_when_approvals_are_skipped`에서 시험한다.

## 진입점 전수표

| 진입점 | 코드 | 판정 |
|---|---|---|
| 새 세션의 첫 글 | `codex/hosted_turn.rs`의 `first_prompt` → `codex/hosted_turn/first_input.rs`의 `submit_owned` 또는 `submit` → `write` | 소유자 유무와 무관하게 같은 실행을 확인하고 `write_guarded`로 보낸다. |
| 첫 입력을 기다리던 실행 | `session_host/hosted_turn_launch.rs`의 `codex` | 시작 훅이 있으면 소스를 연결하고 재입력을 거절한다. 훅 없이 작업 중이면 거절하고, 그 외에는 이전 실행을 닫고 기록을 끝낸다. |
| 떠 있는 세션의 다음 글 | `codex/hosted_turn.rs`의 `followup` → `followup_write` | 두 소유 경로 모두 `CodexPane::admit`을 거친다. |
| 작업 중인 턴에 넣는 글 | `codex/hosted_turn/busy.rs`의 `inject` → `codex_tui/busy_inject.rs`의 `inject_locked_with` | 준비 전과 전송 직전에 판정한다. |
| 보류된 글을 깨우는 감시 | `discord/queue_io/input_owner/effect/codex.rs` | 같은 `admit`으로 다시 확인한다. |
| `/compact` | `session_host/hosted_run.rs`의 `compact` → `claude_tui/input/compact.rs`의 `submit` | 전송 직전까지 같은 실행인지, 작업·보류 상태가 아닌지 확인한다. |
| 재시작 뒤 다음 글 | `discord/recovery_engine/session_reader.rs` → `codex/hosted_turn.rs`의 `execute_on` | 기존 실행에 이어 보낼 때도 실행과 소스를 확인하고 후속 글 판정을 거친다. |
| `/stop` | `discord/turn_stop/codex_stop_verdict.rs`의 `unasked` → `codex_tui/signal.rs`의 `awaits_answer` | 승인 생략 여부와 무관하게 모든 보류 보고와 최근 권한 요청을 본다. |
| 실행 중 설정 변경 | `codex/hosted_turn/replacement.rs`의 `switched` | `asks_approval`이 보류 상태를 확인하면 전환하지 않는다. |

## 모델 행동과 코드

| 모델 | 현재 코드와의 대응 |
|---|---|
| `Boot` | `session_host/hosted_turn_launch.rs`의 `first_prompt` → `session_host/event_stream.rs`의 `FirstInput::submit_within`. 현재는 첫 상태가 없어도 대기 뒤 전송을 시도한다. |
| `AskOpens`, `HookExpires` | `codex_tui/readiness.rs`의 `note_hook`, `permission_asked`가 실행 번호와 경로별로 권한 요청을 확인한다. |
| `AskTitled`, `AskAnswered`, `Approval` | `session_host/model.rs`의 `Osc7501Record::root` → `session_host/hosted_run.rs`의 `blocked_on` → `codex_tui/signal.rs`의 `admit`. `codex_tui/warm_followup/evidence.rs`의 `skips_approvals`가 실행 옵션을 확인한다. |
| `Type` | `codex/hosted_turn.rs`의 `write_guarded` → `provider/hosted_before_start.rs`의 `codex_observed_input` → `session_host/hosted_turn_launch.rs`의 `type_in`. |
| `Record`, `ReaderSees`, `ReadEnds` | `codex/hosted_turn/first_input.rs`의 `observe`가 소스를 연결한다. `codex/hosted_turn.rs`의 `read_reply`는 `codex_tui/rollout_tail/following_source.rs`의 `tail_with_clock`으로 기록을 따라간다. |
| `Restart`, `NextFinds`, `NextSettles` | 현재는 실행을 다시 확인한 뒤 `followup`이 기록의 시작 위치를 잡는다. 모델의 재시작 뒤 15초 정산은 현재 첫 상태 대기와 별개다. |
| `Refuse` | `codex/hosted_turn.rs`의 `followup_write`가 관측 실패와 보류를 구별한다. |

## 결과

기존 #8081 모델의 결과다. TLC 1.7.4, `scripts/ci/statecharts_tlc.py`: 13개 모두 기대와 같다. 설정 하나에 3~5초 걸린다.

| 설정 | 뜻 | 기대 |
|---|---|---|
| `AfterFresh` | 새 세션, 못 읽는 상태줄, 승인 창 1번, 재시작 1번 | GREEN |
| `AfterLive` | 떠 있는 세션, 못 읽는 상태줄, 승인 창 2번, 재시작 1번 | GREEN |
| `AfterNoStart` | 신뢰·로그인 창에서 멈춘 새 세션 | GREEN. 키 0개, 이유로 거절 |
| `AfterDropped` | Codex가 글을 버림 | GREEN. 읽기가 끝나면 다음 글이 들어감 |
| `AfterDroppedRestart` | 글을 버렸고, 읽기가 끝나기 전에 재시작 | GREEN. 앞 글을 미전달로 정산하고 다음 글이 들어감 |
| `BeforeFresh`, `BeforeLive` | 이전 코드, 못 읽는 상태줄 | `ComposerGetsInput` RED. 2026-12-24 사고 |
| `BeforeReadable` | 이전 코드, 읽히는 화면, 재시작 1번 | `NextWaitsForRecord` RED. 키만 보내면 보류를 풀었음 |
| `MutUnchecked` | 승인 확인을 뺌 | `NoKeyIntoApproval` RED |
| `MutTitleOnly` | 제목으로만 승인을 봄 | `NoKeyIntoApproval` RED. 0.83초 틈 |
| `MutShellTitle` | 셸 제목을 지우지 않음 | `NoKeyBeforeStart` RED |
| `MutNoSettle` | 재시작 뒤 정산을 뺌(고치기 전 코드) | `ComposerGetsInput` RED. 다음 글이 계속 거절됨 |
| `MutLocalWrite` | 키를 보내면 보류를 풂 | `NextWaitsForRecord` RED |

규칙은 다섯이다. 시작 전에 키를 넣지 않는다(`NoKeyBeforeStart`). 승인 창에 키를 넣지 않는다(`NoKeyIntoApproval`). 앞 글이 기록에 없고 그 읽기가 끝나거나 미전달로 정산되지도 않았으면 다음 글을 넣지 않는다(`NextWaitsForRecord`). 모든 글은 들어가거나 이유와 함께 거절된다(`EveryInputAnswered`). 입력창까지 온 Codex는 모든 글을 받는다(`ComposerGetsInput`).

## 기존 모델의 한계

- 판정과 붙여 넣기·Enter를 한 걸음으로 본다. 그 사이에 새로 뜬 승인 창은 막지 못한다. 이전 코드도 같았다.
- 붙여 넣기나 Enter의 응답을 받지 못한 글, 그 사이에 dcserver가 죽은 글은 정산하지 않는다. 글이 입력창에 남아 다음 글과 합쳐질 수 있어서다. 그 실행은 `/clear`까지 다음 글을 거절한다. 모델은 붙여 넣기와 Enter를 한 걸음으로 보므로 이 경우를 다루지 않는다.
- 15초가 지난 뒤에야 rollout에 생기는 글은 이미 미전달로 알린 뒤다. 모델은 시간을 다루지 않고, 기록이 끝내 오지 않는 경우만 정산한다.
- 재시작은 훅과 제목 사이의 0.83초보다 오래 걸린다고 본다.
- 작업 중인 턴에 넣는 글은 별도 장부를 쓰고, 이 모델의 보류를 만들지 않는다. `task_started`와 글 기록은 한 걸음으로 본다(실측 간격 50~90밀리초).
