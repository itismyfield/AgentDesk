# Claude `/stop` Esc 전달 판정

코드 기준: `881cc5c5d5933cdffc7db87eeb35075d846064a9`(Before) + #8081 stop 수리. FirstRepair는 첫 수리(리뷰 ref `i8081-stop-1`), Fixed는 그 리뷰 뒤의 수리다. 모델은 stop 한 번이 읽은 세 가지(턴 식별, transcript 꼬리, 화면)와 Esc 전달 여부만 다룬다. 소유·세대·gate·중복 claim 같은 다른 울타리는 [native stop](../input-single-path/native-stop.report.md)과 Herdr 모델이 맡고 여기서는 통과했다고 둔다.

## 변수와 코드 대응

| 모델 | 뜻 | 코드 |
|---|---|---|
| `tail` = `idle`/`user_submitted`/`streaming`/`unknown` | transcript 꼬리의 구조화 상태. `unknown`은 세션 메타데이터가 꼬리에 붙은 경우 | `tui_turn_state::runtime_binding_turn_state` (`src/services/tui_turn_state.rs:339`), `claude_meta::past_marker_envelope` |
| `identity` = `read`/`unread` | 최근 user 행을 꼬리 256 KiB에서 찾았는가 | `ClaudeStopTurnIdentity::capture` (`src/services/discord/turn_bridge/tmux_runtime/claude_stop_identity.rs:146`) |
| `screen` = `idle`/`words`/`spinner`/`footer` | 화면 증거. `words`는 실행 표시는 없고 프롬프트나 응답 본문에 chrome 낱말(`current work`, `esc to interrupt`)만 있는 유휴 화면 | `claude_stop_pane::chrome_rows`, `legacy_evidence`, `interrupt_offered` |
| `Live`/`Offered` | stop 전용 판독: chrome 행의 스피너 프레임·interrupt 표시만 본다 | `claude_stop_pane.rs:61`, `:79`, `:90` |
| `WideLive`/`WideOffered` | 수리 전 판독: 일반 busy 판독과 문자열 포함 검사라 `words`도 active로 읽는다 | `tmux_common::tmux_capture_indicates_claude_tui_actively_streaming` |
| `Sends` | Esc 전달 판정 | `classify_tui_interrupt_phase` (`claude_stop_delivery.rs:179`), Herdr `deliver` (`codex_stop_delivery.rs:719`, `:791`) |

`ToolReturns`는 Code Mode의 `REPL`처럼 도구가 바로 반환하고 실제 작업은 계속 도는 경우다. 꼬리가 다시 user 행(`tool_result`)이 된다. `Metadata`는 Claude가 턴 중이나 턴 뒤에 `permission-mode` 같은 세션 기록을 덧붙이는 경우다. `Outgrow`는 턴이 꼬리 읽기 범위보다 길어져 user 행을 못 찾는 경우다. `FinishLate`는 종료 기록이 화면 갱신보다 먼저 보이는 순간이다.

## 규칙

1. `ActiveScreenStops`: 식별을 읽었고 화면이 실행 중(스피너·`esc to interrupt`)이면 꼬리가 무엇이든 Esc를 보낸다.
2. `NoEscapeOnIdleScreen`: 화면에 실행 표시가 없으면 꼬리가 무엇이든, 화면 본문에 어떤 낱말이 있든 Esc를 보내지 않는다(빈 입력창·제출 직후 스피너 전 포함).
3. `UnreadFooterStops`: 식별을 못 읽어도 화면에 `esc to interrupt` 표시가 있으면 보낸다.
4. `UnreadNeedsFooter`: 식별을 못 읽은 턴은 스피너만으로는 보내지 않는다.

첫 수리에 있던 "꼬리가 종료면 화면이 active여도 보내지 않는다"는 규칙은 뺐다. 종료 기록과 실행 중 화면이 함께 보이면 화면이 정한다. `FinishLate` 순간에는 Esc 하나가 방금 끝난 턴의 입력창에 닿을 수 있고, 이는 판정과 키 전송 사이의 창과 같은 종류다.

## 실제 TLC 결과

명령: `python3 scripts/ci/statecharts_tlc.py --base origin/main` (10 cfg, 300 상태, `TLA2TOOLS` 1.7.4).

| cfg | 정책 | 결과 |
|---|---|---|
| ClaudeStopBefore | 식별 읽음 + 꼬리 `streaming` + 화면 active일 때만 전송 | RED: ActiveScreenStops, UnreadFooterStops |
| ClaudeStopFirstRepair | 첫 수리: 열린 꼬리(`user_submitted`·`streaming`)만 화면 우선, 넓은 판독 | RED: ActiveScreenStops, NoEscapeOnIdleScreen, UnreadFooterStops, UnreadNeedsFooter |
| ClaudeStopFixed | 수리 뒤 | GREEN: 네 규칙 |
| ClaudeStopNoScreenFirst | 수리에서 `user_submitted` + 화면 실행 중 분기 제거 | RED: ActiveScreenStops |
| ClaudeStopOpenTailOnly | 수리에서 `idle`·`unknown` 꼬리의 화면 우선 제거 | RED: ActiveScreenStops |
| ClaudeStopWideReader | 수리에서 chrome 행 판독을 넓은 판독으로 되돌림 | RED: NoEscapeOnIdleScreen, UnreadNeedsFooter |
| ClaudeStopNoUnreadFooter | 수리에서 미판독 + footer 분기 제거 | RED: UnreadFooterStops |
| ClaudeStopUnreadEnded | 미판독 분기가 종료된 꼬리를 다시 거절 | RED: UnreadFooterStops |
| ClaudeStopBlind | `user_submitted`면 화면과 무관하게 전송 | RED: NoEscapeOnIdleScreen |
| ClaudeStopUnreadSpinner | 미판독 턴을 스피너만으로 전송 | RED: UnreadNeedsFooter |

Before 최단 반례 A: 프롬프트 제출 → 작업 시작(꼬리 user 행, 스피너) → `!stop` → Esc 안 보냄. 11-20 실기 A(`structured=Some(UserSubmitted) active=true`, `reason="idle"`)와 같은 경로다. 반례 B: 제출 → 작업 시작(`esc to interrupt`) → 꼬리 읽기보다 길어짐 → `!stop` → Esc 안 보냄(`reason="unobserved"`).

FirstRepair 최단 반례(첫 수리 리뷰의 P1 두 건):

| 규칙 | 경로 | 코드 재현 행 |
|---|---|---|
| ActiveScreenStops | 제출 → 작업 시작(스피너) → 세션 메타데이터 기록(꼬리 `unknown`) → `!stop` → Esc 안 보냄 | `metadata after it, live`, `ended tail, live`, `finished tail` |
| NoEscapeOnIdleScreen | chrome 낱말이 든 프롬프트 제출(스피너 전) → `!stop` → Esc 보냄 | `asked for the words`, `quoted words` |
| UnreadFooterStops | 작업 시작(`esc to interrupt`) → 꼬리 읽기보다 길어짐 → 종료 기록이 화면보다 먼저 → `!stop` → Esc 안 보냄 | `unread, ended` |
| UnreadNeedsFooter | 미판독 턴 종료(응답에 chrome 낱말) → 세션 메타데이터 기록 → `!stop` → Esc 보냄 | `unread, quoted words` |

현재 대표 시험 `herdr_claude_stop_follows_a_live_screen_past_a_lagging_or_unread_transcript`에 A의 `returned tool, live`와 B의 `unread, footer` 행이 있다. `finished tail`과 `pre-generation`의 실행 결과는 당시 구현 레인 보고서에 있다.

## 모델 밖

- 식별 읽기가 실패하는 원인. 실측한 하나는 꼬리 읽기 시작점이 다바이트 문자 중간에 떨어지는 경우이고 코드에서 따로 고쳤다. 모델은 실패 여부만 본다.
- chrome 행 판독의 한계: 왼쪽 끝에서 시작하는 행과 입력창 아래 상태 행만 chrome으로 본다. 응답 본문이 스피너 프레임을 통째로 인용해도 들여쓰기된 행이라 세지 않는다(`quoted frame` 행). 실제 chrome이 들여쓰기돼 그려지는 화면은 모델에 없다.
- draft·modal 거절, 화면 읽기 자체의 실패(그대로 unobserved), tmux 세션 stop의 구조화 판독 없음(`None`)과 유실된 owned source 거절.
- 판정과 키 전송 사이의 시간. 그 사이 턴이 끝나면 Esc 하나가 유휴 입력창에 닿을 수 있고 수리 전에도 같았다.

차트의 `턴 종료 · 화면 갱신 전` 상태는 식별 읽음·미판독을 한 상태로 묶어 그린다. 그래서 그 상태에서 `!stop 판정` 화살표가 둘로 갈라질 수 있다(미판독 + 스피너만 거절).

[Before 차트](claude-stop-before.chart.mmd), [FirstRepair 차트](claude-stop-first-repair.chart.mmd), [Fixed 차트](claude-stop-fixed.chart.mmd).

## 현재 실행의 전경 증거

위 설정은 이전 화면 정책의 기록이다. `ClaudeStopForegroundBefore.cfg`는 이 레인 기준점 `586163ceedea`의 화면 허가를 모델링한다. `ClaudeStopForegroundFixed.cfg`는 같은 입력에 두 호스트의 공통 활동 판정을 적용한다. 현재 source visit에서 시작한 턴의 `Generating`과 `Tool`을 허가한다. `Submitted`, `Idle`, `Unknown`, 배경 하위 작업만 있는 표본은 거절한다. 화면에서는 초안과 모달을 확인한다. 캡처가 실패하면 초안·모달을 확인할 수 없으므로 Esc를 보내지 않는다(fail-closed). `ClaudeStopForegroundBlindRead.cfg`는 캡처 실패를 veto 없음으로 읽던 이전 판정을 모델링하며 `EscapeRespectsInput`을 깬다. 전경 도구는 PreToolUse 훅의 30초 임대가 지나도 같은 턴의 `bash_progress` 기록이 5초 안에 이어지면 계속 `Tool`이다. Code Mode `REPL`이 곧바로 반환해도 그 Bash의 진행 기록이 같은 증거가 된다.

```mermaid
stateDiagram-v2
    [*] --> Requested
    Requested: 중지 요청
    Checking: 현재 실행과 입력 확인
    Refused: Esc 거절
    Sent: Esc 전송
    Requested --> Checking: tmux 초기 허가 또는 Herdr 운영 진입
    Requested --> Refused: tmux 초기 거절
    Checking --> Refused: 전경 증거 소실, 초안, 모달 또는 실행 교체
    Checking --> Sent: 같은 실행의 생성 또는 전경 도구 확인
    Refused --> [*]
    Sent --> [*]
```

### 모델 전이와 코드 좌표

표의 `tmux_runtime/`은 `src/services/discord/turn_bridge/tmux_runtime/`이다.

| 전이 | 코드 |
|---|---|
| `ForegroundInit` — 현재 소스와 활동 관측 | `src/services/claude_tui/activity/source.rs:36`, `src/services/claude_tui/activity/mod.rs:287` |
| `BeginStop` — tmux 초기 허가 또는 Herdr 운영 진입 | `tmux_runtime/claude_stop_delivery.rs:379`, `tmux_runtime/codex_stop_delivery.rs:604` |
| `LoseForeground` — 완료·배경 전환·미확인 | `src/services/claude_tui/activity/hooks.rs:95`, `src/services/claude_tui/activity/tools.rs:115`, `src/services/claude_tui/activity/tools.rs:137`, `src/services/claude_tui/activity/transcript.rs:151`, `src/services/claude_tui/activity/mod.rs:105` |
| `ShowProtectedInput` — 초안·모달 veto | `tmux_runtime/claude_stop_foreground.rs:48`, `tmux_runtime/claude_stop_pane.rs:54` |
| `HideProtectedInput` — 캡처 실패가 초안·모달을 가림 | `tmux_runtime/claude_stop_foreground.rs:48`, `tmux_runtime/claude_stop_foreground.rs:83`, `tmux_runtime/codex_stop_delivery.rs:809` |
| `ReplaceExecution` — 소스·nonce·턴·generation 교체 veto | `src/services/claude_tui/activity/mod.rs:208`, `src/services/claude_tui/activity/mod.rs:227`, `tmux_runtime/claude_stop_delivery.rs:34`, `tmux_runtime/codex_stop_delivery.rs:849` |
| `DecideEscape` — 증거 재검증과 키 전달 | `tmux_runtime/claude_stop_foreground.rs:114`, `tmux_runtime/codex_stop_delivery.rs:849`, `tmux_runtime/codex_stop_delivery.rs:868` |
| `StopDecided` — 판정 종료 | `tmux_runtime/claude_stop_delivery.rs:542`, `tmux_runtime/codex_stop_delivery.rs:881` |

### 운영 진입점 전수표

| 판정 위치 | 전경과 신원 확인 |
|---|---|
| tmux 초기 — `tmux_runtime/claude_stop_delivery.rs:379` | 현재 transcript와 전경 관측을 대조한다. 세션 stop은 요청의 채널과 파일 신원도 확인한다. Native turn identity가 있으면 다시 읽는다. `tmux_runtime/claude_stop_foreground.rs:28`, `tmux_runtime/claude_stop_delivery.rs:442` |
| tmux 전송 직전 — `tmux_runtime/claude_stop_delivery.rs:490` | composer 잠금 아래 같은 소스·턴의 전경을 다시 읽는다. 초안·모달을 거절하고, 토큰 generation과 transcript identity 또는 세션의 open turn을 확인한 뒤 관측을 재검증한다. `tmux_runtime/claude_stop_foreground.rs:94`, `tmux_runtime/claude_stop_delivery.rs:97`, `tmux_runtime/claude_stop_delivery.rs:511`, `tmux_runtime/claude_stop_foreground.rs:112` |
| Herdr 운영 — `tmux_runtime/codex_stop_delivery.rs:715` | composer 잠금 아래 nonce와 transcript에 묶인 전경을 읽고 화면 veto를 적용한다. Cancel pin 뒤 transcript, 소스, 관측, holder, 취소 스위치를 확인한다. `tmux_runtime/codex_stop_delivery.rs:770`, `tmux_runtime/codex_stop_delivery.rs:787`, `tmux_runtime/codex_stop_delivery.rs:829`, `tmux_runtime/codex_stop_delivery.rs:870` |

### 호스트 키 계약

| 호스트 | `InteractiveSessionHost::send_keys` |
|---|---|
| tmux | 명시적 `Escape`를 전달한다. `tmux_runtime/claude_stop_foreground.rs:66`, `src/services/session_host/tmux_host.rs:251` |
| Herdr | 명시적 `Escape`를 받으면 기존 Cancel pin을 소비해 `esc`를 전송한다. 일반 `InteractiveSessionHost::interrupt`는 Ctrl-C를 보낸다. `src/services/session_host/herdr_registry.rs:96`, `src/services/session_host/herdr_gate.rs:658`, `src/services/session_host/herdr_gate.rs:692`, `src/services/session_host/herdr_host.rs:350` |

### TLC 1.7.4 결과

| 정책 | 위반 | 실행 |
|---|---|---|
| 수정 전 `ClaudeStopForegroundBefore` | `ForegroundStops`, `EscapeNeedsForeground` | 3회, 6.0초 |
| 캡처 실패 허가 `ClaudeStopForegroundBlindRead` | `EscapeRespectsInput` | 1회, 2초 미만 |
| 수정 후 `ClaudeStopForegroundFixed` | 0건. 전경 허가, 전경 필요, 입력 보호(캡처 실패 포함), 동일 실행 규칙 통과 | 1회, 2초 미만 |

역사적 설정 10개도 기존 기대 결과를 충족했다. 수정 전 반례는 ① 줄바꿈된 화면 → 전경 도구가 있는데 거절, ② 전경이 사라지고 배경 작업과 footer만 남음 → Esc 전송이다. 두 표본은 `claude_stop_uses_current_foreground_evidence`에서 훅과 Herdr 전송 요청으로 확인한다. `tmux_runtime/herdr_stop_pane_tests.rs:376`

재실행은 `TLA2TOOLS=/path/to/tla2tools-1.7.4.jar python3 scripts/ci/statecharts_tlc.py --base 586163ceedea --head HEAD --jobs 2`로 한다. 도표는 여러 화면과 전경 변화를 같은 전이로 묶는다. 모델은 Esc 전송 결정까지 다룬다.
