# Claude 입력: 화면 대신 훅과 대화 기록으로 판정 (#8081)

- 모델: [`ClaudeInputSignal.tla`](ClaudeInputSignal.tla). 설정은 `ClaudeInputSignal*.cfg` 16개, 기대 결과는 `docs/statecharts/expected/input-single-path/ClaudeInputSignal.tsv`.
- 그림: [지금 흐름](claude-input-signal.chart.mmd)(`AfterFresh`), [이전 흐름](claude-input-signal.before.chart.mmd)(`BeforeLive`). 문구는 [`claude-input-signal.view.mjs`](claude-input-signal.view.mjs).
- 코드 기준: `89e637038826417525a857027277b7f4c72843a1`(이전 기준 `f14b651e980aadfe25982efb0bbdfc413c8b7d6e`). 아래 줄 번호는 `89e6370388`의 `src/services/`에서 센 것이고, "이전에" 열은 이전 기준으로 가는 고정 링크다.

## 규칙

1. **새로 띄운 세션의 첫 글**은 Claude의 `SessionStart` 훅이 올 때까지 기다린다. 30초 안에 안 오면 아무것도 넣지 않는다. 글은 대기열 맨 앞에 남아 다시 시도되고, 끝내 시작하지 않으면 보관하고 알린다.
2. **이미 떠 있는 세션과 작업 중인 턴**에는 바로 넣는다. 권한 창이나 질문 창이 떠 있어도 막지 않는다. 쉬는 세션에 사람이 연 메뉴가 떠 있을 때만 닫힐 때까지 기다린다.
3. **들어갔는지**는 transcript(Claude 대화 기록)에 그 글이 그대로 적혔는지로만 본다. 보통 입력, 작업 중 대기열, 질문 창의 답으로 적힌 것을 모두 센다.
4. 쉬는 입력창에 넣을 때는 첫 키 전에 보류 파일을 쓴다. Enter의 결과를 모르면 보류가 남는다. 15초가 지나도 기록이 없으면 알림 1건을 남기고 보류를 푼 뒤 다음 글을 넣는다. 알림을 남기지 못했으면 보류를 유지하고 30초 뒤 다시 한다.
5. **보통 글에는 글과 Enter만 보낸다.** 입력창을 지우거나 치우는 키는 보내지 않는다. 권한 창이 떠 있으면 그 키 뒤의 Enter가 창의 명령을 승인하기 때문이다. 입력창에 남은 글이 있으면 다음 글과 함께 들어간다.
6. `/compact`·`/effort`·`/fast`는 쉬는 입력창에만 보낸다. 먼저 `Ctrl+S`로 쓰다 만 글을 치워 두고, 명령이 끝나면 Claude가 그 글을 되돌려 놓는다.
7. 답이 나오기 전에 멈춘 글은 멈춘 뒤 0.5초에 한 번만 지운다. 대화 기록에 답도 중단 표시(`[Request interrupted by user]`)도 없을 때만 한다. 그때 입력창의 글은 Claude가 되돌려 놓은 우리 글이다.
8. 신호가 없는 창은 지원하지 않는다. 화면을 읽어 메우지 않는다.

## 실측한 신호

Claude Code 2.1.357과 2.1.353을 Herdr 0.9.5의 pane에서 재었다(WSL Linux, 가짜 응답 서버, 임시 홈). macOS와 실제 Anthropic 서버에서는 재지 않았다.

| 신호 | 실행 뒤 도착 | 첫 글 전에 AgentDesk에 닿는가 |
|---|---|---|
| **`SessionStart` 훅** | 0.148초(바쁜 기계에서 0.13~0.6초) | **예. 이것 하나만 쓴다** |
| 창 제목(OSC 0) | 0.181초 | 예. 쓰지 않는다. 훅과 같은 때 오고, 훅은 session id도 준다 |
| OSC 7501 | 0.223초. 상태값이 아니라 질의(`7501;?`)만 나온다 | 아니오. Herdr가 버린다 |
| `UserPromptSubmit`, `PermissionRequest`, `Notification` 훅 | 첫 글을 넣어야 온다 | 아니오 |
| Herdr `agent_status` | `unknown`에 머문다 | 화면 글자로 만든 값이라 쓰지 않는다 |

`SessionStart`가 오자마자 넣은 첫 글은 36번 모두 그대로 접수됐다(2.1.357 새 세션 12, 이어 띄운 세션 12, 2.1.353 새 세션 12). 신호를 기다리지 않고 실행 직후 넣은 글은 8번 모두 사라졌다.

| 창 | 신호 | 글과 Enter를 넣으면 |
|---|---|---|
| 권한 창, 계획 승인 창 | `PermissionRequest` 훅이 19~32밀리초 뒤, `Notification`이 6.5초 뒤 | 대기열에 들어간다(`UserPromptSubmit`). 아무것도 승인하지 않는다 |
| 질문 창 | 위와 같음 | 열리고 0.5초 안이면 대기열, 2.5초 뒤면 **그 질문의 답**이 된다. 글은 그대로 전달된다 |
| 폴더 신뢰, 첫 실행 안내, 권한 우회 경고 창 | 없음(`SessionStart`가 오지 않음) | 미지원. 규칙 1대로 첫 글을 넣지 않고 대기열에 둔다. 사람이 창을 닫으면 그때 들어간다 |
| `Session paused` 창(안전 거절. `switchModelsOnFlag: false`일 때만) | 창이 떠 있는 동안 없음 | 미지원. 첫 항목이 선택되고 글은 사라진다. 전달 확인 실패로 알린다 |
| 쉬는 세션에서 사람이 연 메뉴(`/status`, `/resume`, `/model`, `/config`, `/permissions`, `/help`, `/hooks`, `/memory`, `/theme`) | OSC와 설정 훅은 없음. 플러그인 함수 훅 `session.state`가 6~52밀리초 뒤 `waitingFor: "dialog open"`을, 닫으면 `idle`을 낸다(macOS 2.1.358. `/status`와 `/resume`은 2.1.356, 2.1.357도 같음). WSL 2.1.353과 2.1.357에서 `/status`, `/resume`과 `/clear` 뒤의 `/status`를 다시 재니, 훅이 부른 명령까지 열 때 0.04~0.07초, 닫을 때 0.09~0.13초 걸렸다 | 글이 메뉴로 들어가 사라지므로 닫혔다는 훅이 올 때까지 기다린다. `/clear` 뒤 첫 글, `/compact`·`/effort`·`/fast`도 같다 |
| 작업 중에 사람이 연 메뉴 | 작업이 끝날 때까지 `busy`에 가려 없음 | 미지원. 글이 메뉴로 들어간다 |

입력창을 다루는 키도 재었다(2.1.357과 2.1.353).

| 상태 | 보낸 키 | 결과 |
|---|---|---|
| 셸 명령의 권한 창 | 글, Enter | 대기열에 들어간다. 아무것도 승인하지 않는다 |
| 셸 명령의 권한 창 | `Ctrl+U` 또는 `Ctrl+S`, 글, Enter | **그 셸 명령이 승인되어 실행됐다**(매번) |
| 셸 명령의 권한 창 | `/compact` 또는 `/effort`, Enter | **그 셸 명령이 승인되어 실행됐다**(매번) |
| 쉬는 입력창, 쓰다 만 글 있음 | `Ctrl+S`, 명령, Enter | 명령만 실행되고 쓰다 만 글이 되돌아온다 |
| 쉬는 입력창, 비어 있음 | `Ctrl+S` | 아무 일도 없다 |
| 쓰다 만 글 있음 | `Ctrl+U` 64개 | 1~41줄, 한 줄 8,500자, 한글 500자까지 모두 지워진다. `Ctrl+Y`로 되살릴 수 있다 |
| 답 전의 턴, 입력창 비어 있음 | Esc | 멈춘 글이 입력창으로 돌아오고 중단 표시는 남지 않는다 |
| 답 전의 턴, 사람이 쓰다 만 글 있음 | Esc | 쓰다 만 글이 그대로 남고 중단 표시가 기록된다 |

## 진입점 전수표

| 진입점 | 지금 | 이전에 화면을 읽던 곳 |
|---|---|---|
| 새 세션의 첫 글, 소유자 있음 | `claude/herdr_turn/first_input.rs:157` → `:269` `write` → `claude/herdr_turn/composer.rs:109` `run_ready`. 시작은 `claude/herdr_turn.rs:620` `session_started`가 기다림 | [composer.rs L156](https://github.com/itismyfield/AgentDesk/blob/f14b651e980aadfe25982efb0bbdfc413c8b7d6e/src/services/claude/herdr_turn/composer.rs#L156), 신뢰 창 [host_input.rs L585](https://github.com/itismyfield/AgentDesk/blob/f14b651e980aadfe25982efb0bbdfc413c8b7d6e/src/services/claude_tui/host_input.rs#L585), [L605](https://github.com/itismyfield/AgentDesk/blob/f14b651e980aadfe25982efb0bbdfc413c8b7d6e/src/services/claude_tui/host_input.rs#L605) |
| 새 세션의 첫 글, 소유자 없음 | `first_input.rs:105` → `:269` | 위와 같음 |
| 첫 글을 아직 못 받은 실행에 다시 시도 | `first_input.rs:118` `pending_handover` → 첫 글과 같은 길 | 위와 같음 |
| `/clear` 뒤 첫 글 | `composer.rs:58` `wait_for_clear` → `:109` | [composer.rs L156](https://github.com/itismyfield/AgentDesk/blob/f14b651e980aadfe25982efb0bbdfc413c8b7d6e/src/services/claude/herdr_turn/composer.rs#L156) |
| 떠 있는 세션의 다음 글 | `composer.rs:93` `run_followup` | [composer.rs L132](https://github.com/itismyfield/AgentDesk/blob/f14b651e980aadfe25982efb0bbdfc413c8b7d6e/src/services/claude/herdr_turn/composer.rs#L132) |
| 작업 중인 턴에 넣는 글, 소유자 있음 | `claude_tui/host_input/busy/herdr.rs:36` → `:88` `send` | [busy/herdr.rs L63](https://github.com/itismyfield/AgentDesk/blob/f14b651e980aadfe25982efb0bbdfc413c8b7d6e/src/services/claude_tui/host_input/busy/herdr.rs#L63), [L71](https://github.com/itismyfield/AgentDesk/blob/f14b651e980aadfe25982efb0bbdfc413c8b7d6e/src/services/claude_tui/host_input/busy/herdr.rs#L71) |
| 작업 중인 턴에 넣는 글, `/api/turn/deliver`와 대기열 머리 | `discord/health/turn_deliver/inject/herdr.rs:55` `run` | [inject/herdr.rs L125](https://github.com/itismyfield/AgentDesk/blob/f14b651e980aadfe25982efb0bbdfc413c8b7d6e/src/services/discord/health/turn_deliver/inject/herdr.rs#L125) |
| 보류된 글을 깨우는 감시 | `composer.rs:75` `retry_screen`, `claude/herdr_turn/hold_resolve.rs:329` `watch` | [first_input.rs L833](https://github.com/itismyfield/AgentDesk/blob/f14b651e980aadfe25982efb0bbdfc413c8b7d6e/src/services/claude/herdr_turn/first_input.rs#L833) |
| 결과를 모르는 입력의 정산(재시작 뒤 포함) | `hold_resolve.rs:94` `judge`, 작업 중 입력 뒤 `:351` `after_busy` | [hold_resolve.rs L36](https://github.com/itismyfield/AgentDesk/blob/f14b651e980aadfe25982efb0bbdfc413c8b7d6e/src/services/claude/herdr_turn/hold_resolve.rs#L36), [L281](https://github.com/itismyfield/AgentDesk/blob/f14b651e980aadfe25982efb0bbdfc413c8b7d6e/src/services/claude/herdr_turn/hold_resolve.rs#L281) |
| `/compact` | `claude_tui/input/compact.rs:58` `send_herdr` | [input/compact.rs L61](https://github.com/itismyfield/AgentDesk/blob/f14b651e980aadfe25982efb0bbdfc413c8b7d6e/src/services/claude_tui/input/compact.rs#L61), [L114](https://github.com/itismyfield/AgentDesk/blob/f14b651e980aadfe25982efb0bbdfc413c8b7d6e/src/services/claude_tui/input/compact.rs#L114) |
| 자동 대기 압축 | `claude_tui/readiness/compact.rs:53` `poll`, `:159` `spawn`(`claude_compact_trigger.rs:422`) | [readiness/compact.rs L120](https://github.com/itismyfield/AgentDesk/blob/f14b651e980aadfe25982efb0bbdfc413c8b7d6e/src/services/claude_tui/readiness/compact.rs#L120), [L168](https://github.com/itismyfield/AgentDesk/blob/f14b651e980aadfe25982efb0bbdfc413c8b7d6e/src/services/claude_tui/readiness/compact.rs#L168) |
| `/effort`, `/fast` | `discord/commands/tui_passthrough/herdr_settings.rs:216` `ready_pane`, `:222` `submit` | [herdr_settings.rs L219](https://github.com/itismyfield/AgentDesk/blob/f14b651e980aadfe25982efb0bbdfc413c8b7d6e/src/services/discord/commands/tui_passthrough/herdr_settings.rs#L219) |
| 답이 나오기 전에 멈춘 글이 입력창으로 돌아온 것의 정리 | `claude/herdr_stop_restored.rs:30` `spawn`, `:18` `clear_put_back` | [herdr_stop_restored.rs L38](https://github.com/itismyfield/AgentDesk/blob/f14b651e980aadfe25982efb0bbdfc413c8b7d6e/src/services/claude/herdr_stop_restored.rs#L38), [L59](https://github.com/itismyfield/AgentDesk/blob/f14b651e980aadfe25982efb0bbdfc413c8b7d6e/src/services/claude/herdr_stop_restored.rs#L59), [L76](https://github.com/itismyfield/AgentDesk/blob/f14b651e980aadfe25982efb0bbdfc413c8b7d6e/src/services/claude/herdr_stop_restored.rs#L76) |
| 바꾸지 않음 | 세션 화면 보기 `session_host/herdr_registry.rs:427` | 같음 |

## 모델 행동과 코드

| 모델 | 코드 |
|---|---|
| `Boot`, `Started` | `claude/herdr_turn.rs:620` `session_started`; `claude_tui/readiness/mod.rs:616` `note_hook`, `:170` `observe_restored` |
| `Refuse` | `claude/herdr_turn.rs:620`(30초, `SESSION_START_WAIT`). 그 뒤의 다시 시도는 `turn_orchestrator/queued_head/v2/retry_wait.rs:134` `enter_retry_wait`(모델 밖) |
| `TypeBusy` | `claude_tui/host_input/busy/herdr.rs:36`, `:88`; `discord/health/turn_deliver/inject/herdr.rs:55` |
| `Paste` | `claude/herdr_turn/first_input.rs:352` `hold_record::write` → `claude_tui/host_input.rs:521` `run_herdr` |
| `Enter`, `EnterUnclear`, `Outcome` | `claude/herdr_turn/first_input.rs:486` `record_outcome`; `claude/herdr_turn/hold_record.rs:147` `outcome` |
| `Restart` | `claude/herdr_turn/hold_record.rs:102` `read`, `:127` `write` |
| `Record`, `Settle`, `Found` | `claude/herdr_turn/hold_resolve.rs:243` `delivered`; `claude_tui/busy_inject.rs:63` `transcript_submission`; `claude_tui/busy_inject/receipt.rs:41` `question_answer`; `tui_o/writer/input_facts/native.rs:73`, `:117` |
| `Judging` | `claude_tui/composer_lock.rs` `with_composer_mutation_lock`(글 쓰는 쪽과 같은 잠금); `hold_resolve.rs:329` `watch`(30초 뒤 다시) |
| `Tell`, `Key`, `rows` | `hold_resolve.rs:194` `secure_notice` → `first_input.rs:444` `notice_of` → `discord/queue_io/retained_notice.rs` `input_hold`(키 `input-hold:{nonce}:{hold}`) |
| `Note` | `hold_resolve.rs:194`이 알림 줄을 만든 뒤 `notice_enqueued_at`을 보류 파일에 적음 |
| `Release` | `hold_resolve.rs:103` `judge_with`, `:212` `release`. 지우는 키 없음 |
| `joined` | `claude_tui/busy_inject/receipt.rs:53` `take_mixed`(다음 글이 남은 글과 섞여 적힌 것을 알아봄) |
| `reserved` | `hold_resolve.rs` `entrust`, `release`(`Reservation::not_sent`); `composer.rs` `take_touched` |

## 결과

TLC 1.7.4, `scripts/ci/statecharts_tlc.py`: 16개 모두 기대와 같다. 바쁜 기계에서 35초 걸렸다.

| 설정 | 뜻 | 기대 |
|---|---|---|
| `AfterFresh` | 새 세션, 창 1번, 재시작 1번 | GREEN |
| `AfterLive` | 떠 있는 세션, 아무도 답하지 않는 창 2번, 재시작 1번 | GREEN |
| `AfterNoStart` | 신뢰 창이나 첫 실행 창에서 멈춘 새 세션 | GREEN. 키 0개. 한 번의 시도가 이유와 함께 끝남 |
| `AfterUnclear` | Enter의 응답을 두 번 잃음, 알림이 한 번 거절됨, 재시작 1번 | GREEN |
| `BeforeLive` | 이전 코드, 아무도 답하지 않는 창 | `EveryInputEnds`, `ComposerGetsInput` RED. 글이 창 뒤에서 끝없이 기다림 |
| `MutNoStart` | 첫 글이 `SessionStart`를 기다리지 않음 | `NoKeyBeforeStart`, `LostIsTold`, `EveryInputEnds` RED |
| `MutClock` | 기록을 보지 않고 시간만으로 미전달로 알림 | `TakenIsNotTold` RED |
| `MutEmptyFirst` | 글 앞에 입력창을 지우는 키를 보냄 | `NoKeyApproves` RED. 권한 창의 명령이 승인됨 |
| `MutSilent` | 알리지 않고 끝냄 | `LostIsTold`, `EveryInputEnds` RED |
| `MutPromptOnly` | 질문의 답으로 적힌 글을 세지 않음 | `EveryInputEnds` RED |
| `MutRetype` | 재시작 뒤 다시 넣음 | `TypedOnce`, `EveryInputEnds`, `ComposerGetsInput` RED |
| `MutNoLock` | 쓰는 중인 입력을 정산함 | `TakenIsNotTold` RED |
| `MutNoRetry` | 거절된 뒤 다시 보지 않음 | `EveryInputEnds`, `ComposerGetsInput` RED |
| `MutKeepReady` | 잃은 입력의 준비 예약을 돌려주지 않음 | `EveryInputEnds`, `ComposerGetsInput` RED |
| `MutOneKey` | 모든 보류가 알림 키 하나를 씀 | `ToldOnce` RED. 둘째 알림이 사라짐 |
| `MutNewKey` | 재시작할 때마다 새 알림 키를 씀 | `ToldOnce` RED. 알림이 두 번 나감 |

규칙은 아홉이다. 시작 전에 키를 넣지 않는다(`NoKeyBeforeStart`). 글을 넣는 키로 권한 창을 승인하지 않는다(`NoKeyApproves`). 한 글은 한 번만 넣는다(`TypedOnce`). 들어간 글을 미전달로 알리지 않는다(`TakenIsNotTold`). 잃은 글, 보류가 풀린 뒤 입력창에 남은 글, 다음 글과 함께 들어간 글은 알린다(`LostIsTold`). 알림은 글마다 하나다(`ToldOnce`). 모든 글은 확인되거나, 미전달로 알려지거나, 이유와 함께 거절된다(`EveryInputEnds`). 입력창까지 온 Claude는 모든 글을 받는다(`ComposerGetsInput`). 나머지 하나는 값의 범위다(`InputTypeOK`).

## 옛 모델에서 옮긴 규칙

`HerdrInputHold`는 화면을 읽어 보류를 푸는 규칙을 다루던 모델이라 지웠다. 마지막 판은 [이전 보고서](https://github.com/itismyfield/AgentDesk/blob/830c044c58fca0d95947d68dc61ed277869d5f74/docs/statecharts/input-single-path/herdr-input-hold.report.md)에 있다. 화면과 상관없는 규칙은 새 모델이 이어받았다.

| 옛 규칙·대조군 | 새 규칙·대조군 |
|---|---|
| `OriginalAtMostOnce` | `TypedOnce` |
| `NoPasteOverResidue`, `NoReleaseOnResidue`, `OriginalNotOvertaken` | 없앰. 화면을 읽지 않고 지키려면 권한 창을 승인할 수 있는 키가 필요함. 남은 글은 `LostIsTold`가 알림 |
| `UndeliveredIsTrue` | `TakenIsNotTold` |
| `NoticeAtMostOnce`, `UnconfirmedNoticed`, `ReceiptExpiryNoticed` | `ToldOnce`, `LostIsTold` |
| `HoldEventuallyReleased`, `HoldReleasedOrNoticed`, `LaterInputStarts` | `EveryInputEnds`, `ComposerGetsInput` |
| `MutNoSettleReservation` | `MutKeepReady` |
| `MutNoWriteLock` | `MutNoLock` |
| `MutNoSelfRetry`, `MutStopOnIntent` | `MutNoRetry` |
| `MutNonceKey` | `MutOneKey`(`MutNewKey`는 새로 더함) |
| `RebootReceiptRecognized` | 모델 밖. 재부팅 뒤 파일 번호가 바뀐 transcript는 `hold_resolve_tests.rs`가 시험함 |
| `CleanupKeysStayInComposer` | `NoKeyApproves` |
| `NoHumanTextDeleted`, `ReadableOursCleaned` | 모델 밖. 글을 지우는 곳은 규칙 7 하나이고 `a_stop_clears_only_the_prompt_that_claude_put_back`이 시험함 |

## 한계

- 메뉴 상태는 실행할 때 `--plugin-dir`로 붙인 훅이 알린다. 이 훅 없이 이미 떠 있던 세션, 메뉴를 연 채 dcserver가 다시 뜬 경우, 훅이 닿기 전의 짧은 틈에는 메뉴를 모르고 글을 넣는다. 모델은 메뉴를 다루지 않는다.
- 모델의 `Refuse`는 한 번의 시도가 끝난 것이다. 코드에서는 그 글이 대기열에 남아 30초~5분 간격으로 다섯 번까지 다시 시도된다. 그사이 훅이 오면 바로 들어간다. 다섯 번 뒤에도 시작하지 않으면 원문을 보관하고 알림을 남긴다. 모델은 이 다시 시도를 다루지 않는다.
- 보통 글은 입력창에 쓰다 만 글 뒤에 붙어 함께 들어간다(이전에도 같았다). 미전달로 알린 글이 입력창에 남아 있었다면 다음 글과 함께 뒤늦게 들어갈 수 있다.
- 백그라운드 작업이 권한 창을 띄웠는데 본 턴은 쉬는 경우는 재지 않았다. 그때 `/compact`·`/effort`·`/fast`를 보내면 그 창의 명령이 승인될 수 있다. 이전 코드는 화면을 읽어 막았다.
- 모델은 `Tell`에 다음 글이 필요 없다. 코드에서 보류는 다음 글이 오거나 작업 중 입력이 끝날 때 정산된다. 그 전에는 결과를 모르는 글 자체의 "전달 여부를 확인하지 못해" 알림이 나간다.
- 작업 중인 턴에 넣는 글은 보류를 만들지 않고, 남은 보류에 막히지도 않는다. 그 Enter의 결과를 모르면 남은 글이 다음 글과 합쳐질 수 있다(이전에도 같았다).
- 15초가 지난 뒤에야 적히는 기록은 이미 미전달로 알린 뒤다. 모델은 시간을 다루지 않고, 기록이 끝내 오지 않는 경우만 알린다.
- 답이 나오기 전에 멈추면 Claude가 그 글을 입력창에 되돌려 놓는다. 멈춘 뒤 0.5초에 한 번 비운다. 그보다 늦게 돌아왔으면 다음 글과 섞일 수 있다. 모델은 이 경합을 다루지 않는다.
- dcserver가 다시 뜬 뒤 사람이 직접 친 글은 transcript에 적히기 전까지 보이지 않는다. 그 사이에 넣은 글은 그 턴의 대기열로 들어간다(실측에서 잃지 않았다).
