# Claude 입력: 화면 대신 훅과 대화 기록으로 판정 (#8081)

- 모델: [`ClaudeInputSignal.tla`](ClaudeInputSignal.tla). 설정은 `ClaudeInputSignal*.cfg` 16개, 기대 결과는 `docs/statecharts/expected/input-single-path/ClaudeInputSignal.tsv`.
- 그림: [지금 흐름](claude-input-signal.chart.mmd)(`AfterFresh`), [이전 흐름](claude-input-signal.before.chart.mmd)(`BeforeLive`). 문구는 [`claude-input-signal.view.mjs`](claude-input-signal.view.mjs).
- 코드 기준: `3e6b0626f03356bfb51bee571c5f898a9a56a75c`(이전 기준 `f14b651e980aadfe25982efb0bbdfc413c8b7d6e`). 아래 줄 번호는 `3e6b0626f0`의 `src/services/`에서 센 것이고, "이전에" 열은 이전 기준으로 가는 고정 링크다.

## 규칙

1. **새로 띄운 세션의 첫 글**은 Claude의 `SessionStart` 훅이 올 때까지 기다린다. 30초 안에 안 오면 아무것도 넣지 않는다. 글은 대기열 맨 앞에 남아 다시 시도되고, 끝내 시작하지 않으면 보관하고 알린다.
2. **이미 떠 있는 세션과 작업 중인 턴**에는 바로 넣는다. 권한 창이나 질문 창이 떠 있어도 막지 않는다.
3. **들어갔는지**는 transcript(Claude 대화 기록)에 그 글이 그대로 적혔는지로만 본다. 보통 입력, 작업 중 대기열, 질문 창의 답으로 적힌 것을 모두 센다.
4. 쉬는 입력창에 넣을 때는 첫 키 전에 보류 파일을 쓴다. Enter의 결과를 모르면 보류가 남는다. 15초가 지나도 기록이 없으면 알림 1건을 남기고, 입력창을 보지 않고 비운 뒤 다음 글을 넣는다. 비우지 못했으면 보류를 유지하고 30초 뒤 다시 한다.
5. 신호가 없는 창은 지원하지 않는다. 화면을 읽어 메우지 않는다.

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
| 사람이 연 메뉴(`/model`, `Switch model?`, `/status`) | 없음 | 미지원. 글이 메뉴로 들어간다 |

입력창 비우기는 `Ctrl+U` 64개를 한 번에 쓴다. 1~41줄, 한 줄 8,500자, 한글 500자까지 모두 비웠고, 빈 입력창과 권한·질문 창에서는 아무 일도 일어나지 않았다.

## 진입점 전수표

| 진입점 | 지금 | 이전에 화면을 읽던 곳 |
|---|---|---|
| 새 세션의 첫 글, 소유자 있음 | `claude/herdr_turn/first_input.rs:157` → `:269` `write` → `claude/herdr_turn/composer.rs:111` `run_ready`. 시작은 `claude/herdr_turn.rs:620` `session_started`가 기다림 | [composer.rs L156](https://github.com/itismyfield/AgentDesk/blob/f14b651e980aadfe25982efb0bbdfc413c8b7d6e/src/services/claude/herdr_turn/composer.rs#L156), 신뢰 창 [host_input.rs L585](https://github.com/itismyfield/AgentDesk/blob/f14b651e980aadfe25982efb0bbdfc413c8b7d6e/src/services/claude_tui/host_input.rs#L585), [L605](https://github.com/itismyfield/AgentDesk/blob/f14b651e980aadfe25982efb0bbdfc413c8b7d6e/src/services/claude_tui/host_input.rs#L605) |
| 새 세션의 첫 글, 소유자 없음 | `first_input.rs:105` → `:269` | 위와 같음 |
| 첫 글을 아직 못 받은 실행에 다시 시도 | `first_input.rs:118` `pending_handover` → 첫 글과 같은 길 | 위와 같음 |
| `/clear` 뒤 첫 글 | `composer.rs:59` `wait_for_clear` → `:111` | [composer.rs L156](https://github.com/itismyfield/AgentDesk/blob/f14b651e980aadfe25982efb0bbdfc413c8b7d6e/src/services/claude/herdr_turn/composer.rs#L156) |
| 떠 있는 세션의 다음 글 | `composer.rs:94` `run_followup` | [composer.rs L132](https://github.com/itismyfield/AgentDesk/blob/f14b651e980aadfe25982efb0bbdfc413c8b7d6e/src/services/claude/herdr_turn/composer.rs#L132) |
| 작업 중인 턴에 넣는 글, 소유자 있음 | `claude_tui/host_input/busy/herdr.rs:36` → `:88` `send` | [busy/herdr.rs L63](https://github.com/itismyfield/AgentDesk/blob/f14b651e980aadfe25982efb0bbdfc413c8b7d6e/src/services/claude_tui/host_input/busy/herdr.rs#L63), [L71](https://github.com/itismyfield/AgentDesk/blob/f14b651e980aadfe25982efb0bbdfc413c8b7d6e/src/services/claude_tui/host_input/busy/herdr.rs#L71) |
| 작업 중인 턴에 넣는 글, `/api/turn/deliver`와 대기열 머리 | `discord/health/turn_deliver/inject/herdr.rs:55` `run` | [inject/herdr.rs L125](https://github.com/itismyfield/AgentDesk/blob/f14b651e980aadfe25982efb0bbdfc413c8b7d6e/src/services/discord/health/turn_deliver/inject/herdr.rs#L125) |
| 보류된 글을 깨우는 감시 | `composer.rs:76` `retry_screen`, `claude/herdr_turn/hold_resolve.rs:346` `watch` | [first_input.rs L833](https://github.com/itismyfield/AgentDesk/blob/f14b651e980aadfe25982efb0bbdfc413c8b7d6e/src/services/claude/herdr_turn/first_input.rs#L833) |
| 결과를 모르는 입력의 정산(재시작 뒤 포함) | `hold_resolve.rs:98` `judge`, 작업 중 입력 뒤 `:368` `after_busy` | [hold_resolve.rs L36](https://github.com/itismyfield/AgentDesk/blob/f14b651e980aadfe25982efb0bbdfc413c8b7d6e/src/services/claude/herdr_turn/hold_resolve.rs#L36), [L281](https://github.com/itismyfield/AgentDesk/blob/f14b651e980aadfe25982efb0bbdfc413c8b7d6e/src/services/claude/herdr_turn/hold_resolve.rs#L281) |
| `/compact` | `claude_tui/input/compact.rs:58` `send_herdr` | [input/compact.rs L61](https://github.com/itismyfield/AgentDesk/blob/f14b651e980aadfe25982efb0bbdfc413c8b7d6e/src/services/claude_tui/input/compact.rs#L61), [L114](https://github.com/itismyfield/AgentDesk/blob/f14b651e980aadfe25982efb0bbdfc413c8b7d6e/src/services/claude_tui/input/compact.rs#L114) |
| 자동 대기 압축 | `claude_tui/readiness/compact.rs:53` `poll`, `:159` `spawn`(`claude_compact_trigger.rs:422`) | [readiness/compact.rs L120](https://github.com/itismyfield/AgentDesk/blob/f14b651e980aadfe25982efb0bbdfc413c8b7d6e/src/services/claude_tui/readiness/compact.rs#L120), [L168](https://github.com/itismyfield/AgentDesk/blob/f14b651e980aadfe25982efb0bbdfc413c8b7d6e/src/services/claude_tui/readiness/compact.rs#L168) |
| `/effort`, `/fast` | `discord/commands/tui_passthrough/herdr_settings.rs:216` `ready_pane`, `:233` `submit` | [herdr_settings.rs L219](https://github.com/itismyfield/AgentDesk/blob/f14b651e980aadfe25982efb0bbdfc413c8b7d6e/src/services/discord/commands/tui_passthrough/herdr_settings.rs#L219) |
| 답이 나오기 전에 멈춘 글이 입력창으로 돌아온 것의 정리 | `claude/herdr_stop_restored.rs:39` `spawn`, `:10` `clear_settled` | [herdr_stop_restored.rs L38](https://github.com/itismyfield/AgentDesk/blob/f14b651e980aadfe25982efb0bbdfc413c8b7d6e/src/services/claude/herdr_stop_restored.rs#L38), [L59](https://github.com/itismyfield/AgentDesk/blob/f14b651e980aadfe25982efb0bbdfc413c8b7d6e/src/services/claude/herdr_stop_restored.rs#L59), [L76](https://github.com/itismyfield/AgentDesk/blob/f14b651e980aadfe25982efb0bbdfc413c8b7d6e/src/services/claude/herdr_stop_restored.rs#L76) |
| 바꾸지 않음 | Codex 멈춤 `discord/turn_stop/codex_stop_delivery.rs:193`, `:891`, `:914`. 세션 화면 보기 `session_host/herdr_registry.rs:427` | 같음 |

## 모델 행동과 코드

| 모델 | 코드 |
|---|---|
| `Boot`, `Started` | `claude/herdr_turn.rs:620` `session_started`; `claude_tui/readiness/mod.rs:616` `note_hook`, `:170` `observe_restored` |
| `Refuse` | `claude/herdr_turn.rs:620`(30초, `SESSION_START_WAIT`). 그 뒤의 다시 시도는 `turn_orchestrator/queued_head/v2/retry_wait.rs:134` `enter_retry_wait`(모델 밖) |
| `TypeBusy` | `claude_tui/host_input/busy/herdr.rs:36`, `:88`; `discord/health/turn_deliver/inject/herdr.rs:55` |
| `Paste` | `claude/herdr_turn/first_input.rs:352` `hold_record::write` → `claude_tui/host_input.rs:519` `run_herdr` |
| `Enter`, `EnterUnclear`, `Outcome` | `claude/herdr_turn/first_input.rs:486` `record_outcome`; `claude/herdr_turn/hold_record.rs:147` `outcome` |
| `Restart` | `claude/herdr_turn/hold_record.rs:102` `read`, `:127` `write` |
| `Record`, `Settle`, `Found` | `claude/herdr_turn/hold_resolve.rs:260` `delivered`; `claude_tui/busy_inject.rs:63` `transcript_submission`; `claude_tui/busy_inject/receipt.rs:41` `question_answer`; `tui_o/writer/input_facts/native.rs:73`, `:117` |
| `Judging` | `claude_tui/composer_lock.rs` `with_composer_mutation_lock`(글 쓰는 쪽과 같은 잠금); `hold_resolve.rs:346` `watch`(30초 뒤 다시) |
| `Tell`, `Key`, `rows` | `hold_resolve.rs:211` `secure_notice` → `first_input.rs:444` `notice_of` → `discord/queue_io/retained_notice.rs` `input_hold`(키 `input-hold:{nonce}:{hold}`) |
| `Note` | `hold_resolve.rs:211`이 알림 줄을 만든 뒤 `notice_enqueued_at`을 보류 파일에 적음 |
| `Empty`, `Released` | `hold_resolve.rs:151` → `claude_tui/host_input.rs:529` `empty_composer` → `:188` `Step::EmptyComposer`; `hold_resolve.rs` `release` |
| `reserved` | `hold_resolve.rs` `entrust`, `release`(`Reservation::not_sent`); `composer.rs` `take_touched` |

## 결과

TLC 1.7.4, `scripts/ci/statecharts_tlc.py`: 16개 모두 기대와 같다. 전부 12초 걸린다.

| 설정 | 뜻 | 기대 |
|---|---|---|
| `AfterFresh` | 새 세션, 창 1번, 재시작 1번 | GREEN |
| `AfterLive` | 떠 있는 세션, 아무도 답하지 않는 창 2번, 재시작 1번 | GREEN |
| `AfterNoStart` | 신뢰 창이나 첫 실행 창에서 멈춘 새 세션 | GREEN. 키 0개. 한 번의 시도가 이유와 함께 끝남 |
| `AfterUnclear` | Enter의 응답을 두 번 잃음, 비우기나 알림이 한 번 거절됨, 재시작 1번 | GREEN |
| `BeforeLive` | 이전 코드, 아무도 답하지 않는 창 | `EveryInputEnds`, `ComposerGetsInput` RED. 글이 창 뒤에서 끝없이 기다림 |
| `MutNoStart` | 첫 글이 `SessionStart`를 기다리지 않음 | `NoKeyBeforeStart`, `LostIsTold`, `EveryInputEnds` RED |
| `MutClock` | 기록을 보지 않고 시간만으로 미전달로 알림 | `TakenIsNotTold` RED |
| `MutReleaseAnyway` | 비우기가 거절돼도 보류를 풂 | `NextTypedAlone` RED. 다음 글이 남은 글에 붙음 |
| `MutSilent` | 알리지 않고 끝냄 | `LostIsTold`, `EveryInputEnds` RED |
| `MutPromptOnly` | 질문의 답으로 적힌 글을 세지 않음 | `EveryInputEnds` RED |
| `MutRetype` | 재시작 뒤 다시 넣음 | `TypedOnce`, `EveryInputEnds`, `ComposerGetsInput` RED |
| `MutNoLock` | 쓰는 중인 입력을 정산함 | `TakenIsNotTold` RED |
| `MutNoRetry` | 거절된 뒤 다시 보지 않음 | `EveryInputEnds`, `ComposerGetsInput` RED |
| `MutKeepReady` | 잃은 입력의 준비 예약을 돌려주지 않음 | `EveryInputEnds`, `ComposerGetsInput` RED |
| `MutOneKey` | 모든 보류가 알림 키 하나를 씀 | `ToldOnce` RED. 둘째 알림이 사라짐 |
| `MutNewKey` | 재시작할 때마다 새 알림 키를 씀 | `ToldOnce` RED. 알림이 두 번 나감 |

규칙은 아홉이다. 시작 전에 키를 넣지 않는다(`NoKeyBeforeStart`). 남은 글 뒤에 다음 글을 넣지 않는다(`NextTypedAlone`). 한 글은 한 번만 넣는다(`TypedOnce`). 들어간 글을 미전달로 알리지 않는다(`TakenIsNotTold`). 잃은 글은 알린다(`LostIsTold`). 알림은 글마다 하나다(`ToldOnce`). 모든 글은 확인되거나, 미전달로 알려지거나, 이유와 함께 거절된다(`EveryInputEnds`). 입력창까지 온 Claude는 모든 글을 받는다(`ComposerGetsInput`). 나머지 하나는 값의 범위다(`InputTypeOK`).

## 옛 모델에서 옮긴 규칙

`HerdrInputHold`는 화면을 읽어 보류를 푸는 규칙을 다루던 모델이라 지웠다. 마지막 판은 [이전 보고서](https://github.com/itismyfield/AgentDesk/blob/830c044c58fca0d95947d68dc61ed277869d5f74/docs/statecharts/input-single-path/herdr-input-hold.report.md)에 있다. 화면과 상관없는 규칙은 새 모델이 이어받았다.

| 옛 규칙·대조군 | 새 규칙·대조군 |
|---|---|
| `OriginalAtMostOnce` | `TypedOnce` |
| `NoPasteOverResidue`, `NoReleaseOnResidue`, `OriginalNotOvertaken` | `NextTypedAlone` |
| `UndeliveredIsTrue` | `TakenIsNotTold` |
| `NoticeAtMostOnce`, `UnconfirmedNoticed`, `ReceiptExpiryNoticed` | `ToldOnce`, `LostIsTold` |
| `HoldEventuallyReleased`, `HoldReleasedOrNoticed`, `LaterInputStarts` | `EveryInputEnds`, `ComposerGetsInput` |
| `MutNoSettleReservation` | `MutKeepReady` |
| `MutNoWriteLock` | `MutNoLock` |
| `MutNoSelfRetry`, `MutStopOnIntent` | `MutNoRetry` |
| `MutNonceKey` | `MutOneKey`(`MutNewKey`는 새로 더함) |
| `RebootReceiptRecognized` | 모델 밖. 재부팅 뒤 파일 번호가 바뀐 transcript는 `hold_resolve_tests.rs`가 시험함 |
| `NoHumanTextDeleted`, `CleanupKeysStayInComposer`, `ReadableOursCleaned` | 없앰. 화면을 읽어야만 지킬 수 있는 규칙이었음 |

## 한계

- 모델의 `Refuse`는 한 번의 시도가 끝난 것이다. 코드에서는 그 글이 대기열에 남아 30초~5분 간격으로 다섯 번까지 다시 시도된다. 그사이 훅이 오면 바로 들어간다. 다섯 번 뒤에도 시작하지 않으면 원문을 보관하고 알림을 남긴다. 모델은 이 다시 시도를 다루지 않는다.
- 사람이 입력창에 쓰다 만 글은 지키지 않는다. 보류를 풀 때, 답 전에 멈춘 턴 뒤의 다음 글, `/compact`·`/effort`·`/fast`는 입력창을 비운다. 그 밖의 글은 쓰다 만 글 뒤에 붙는다(이전에도 같았다).
- 모델은 `Tell`에 다음 글이 필요 없다. 코드에서 보류는 다음 글이 오거나 작업 중 입력이 끝날 때 정산된다. 그 전에는 결과를 모르는 글 자체의 "전달 여부를 확인하지 못해" 알림이 나간다.
- 작업 중인 턴에 넣는 글은 보류를 만들지 않고, 남은 보류에 막히지도 않는다. 그 Enter의 결과를 모르면 남은 글이 다음 글과 합쳐질 수 있다(이전에도 같았다).
- 15초가 지난 뒤에야 적히는 기록은 이미 미전달로 알린 뒤다. 모델은 시간을 다루지 않고, 기록이 끝내 오지 않는 경우만 알린다.
- 답이 나오기 전에 멈추면 Claude가 그 글을 입력창에 되돌려 놓는다. 멈춘 뒤 0.5초에 한 번 비운다. 그보다 늦게 돌아왔고 다음 글이 10초 안에 오면 두 글이 섞일 수 있다. 모델은 이 경합을 다루지 않는다.
- dcserver가 다시 뜬 뒤 사람이 직접 친 글은 transcript에 적히기 전까지 보이지 않는다. 그 사이에 넣은 글은 그 턴의 대기열로 들어간다(실측에서 잃지 않았다).
