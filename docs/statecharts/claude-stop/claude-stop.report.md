# Claude `/stop` Esc 전달 판정

코드 기준: `881cc5c5d5933cdffc7db87eeb35075d846064a9`(Before) + #8081 stop 수리. FirstRepair는 첫 수리(리뷰 ref `i8081-stop-1`), Fixed는 그 리뷰 뒤의 수리다. 모델은 stop 한 번이 읽은 세 가지(턴 식별, transcript 꼬리, 화면)와 Esc 전달 여부만 다룬다. 소유·세대·gate·중복 claim 같은 다른 울타리는 [native stop](../input-single-path/native-stop.report.md)과 Herdr 모델이 맡고 여기서는 통과했다고 둔다.

## 변수와 코드 대응

| 모델 | 뜻 | 코드 |
|---|---|---|
| `tail` = `idle`/`user_submitted`/`streaming`/`unknown` | transcript 꼬리의 구조화 상태. `unknown`은 세션 메타데이터가 꼬리에 붙은 경우 | `tui_turn_state::runtime_binding_turn_state` (`src/services/tui_turn_state.rs:339`), `claude_meta::past_marker_envelope` |
| `identity` = `read`/`unread` | 최근 user 행을 꼬리 256 KiB에서 찾았는가 | `ClaudeStopTurnIdentity::capture` (`src/services/discord/turn_stop/claude_stop_identity.rs`) |
| `screen` = `idle`/`words`/`spinner`/`footer` | 화면 증거. `words`는 실행 표시는 없고 프롬프트나 응답 본문에 chrome 낱말(`current work`, `esc to interrupt`)만 있는 유휴 화면 | `claude_stop_pane::chrome_rows`, `legacy_evidence`, `interrupt_offered` |
| `Live`/`Offered` | stop 전용 판독: chrome 행의 스피너 프레임·interrupt 표시만 본다 | `turn_stop/claude_stop_pane.rs`의 `chrome_rows`와 `legacy_evidence` |
| `WideLive`/`WideOffered` | 수리 전 판독: 일반 busy 판독과 문자열 포함 검사라 `words`도 active로 읽는다 | `tmux_common::tmux_capture_indicates_claude_tui_actively_streaming` |
| `Sends` | Esc 전달 판정 | `classify_tui_interrupt_phase` (`claude_stop_delivery.rs` (T3 이전 179행)), Herdr `deliver` (`codex_stop_delivery.rs:719`, `:791`) |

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

## 이전 실행의 전경 증거 (화면 veto 정책, 역사적 기록)

위 설정은 이전 화면 정책의 기록이다. `ClaudeStopForegroundBefore.cfg`는 이 레인 기준점 `586163ceedea`의 화면 허가를 모델링한다. `ClaudeStopForegroundFixed.cfg`는 같은 입력에 두 호스트의 공통 활동 판정을 적용한다. 현재 source visit에서 시작한 턴의 `Generating`과 `Tool`을 허가한다. `Submitted`, `Idle`, `Unknown`, 배경 하위 작업만 있는 표본은 거절한다. 화면에서는 초안과 모달을 확인한다. 캡처가 실패하면 초안·모달을 확인할 수 없으므로 Esc를 보내지 않는다(fail-closed). `ClaudeStopForegroundBlindRead.cfg`는 캡처 실패를 veto 없음으로 읽던 이전 판정을 모델링하며 `EscapeRespectsInput`을 깬다. 전경 Bash는 자기 호출의 `bash_progress`가 5초 안에 이어지는 동안 30초 임대가 지나도 `Tool`이다. PostToolUse 또는 결과가 Bash 호출을 닫으면 그 진행 기록의 효력이 끝난다. Code Mode `REPL`의 반환 뒤 새로 도착한 중첩 Bash 진행 기록은 별도로 유효하다. 명시적 stop은 현재 턴에 귀속된 PreToolUse와 아직 닫히지 않은 전경 비-Bash 호출도 인정한다. 동기식 Agent는 전경 호출이며 `run_in_background=true`인 Agent는 이 판정에서 제외한다.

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

표의 `turn_stop/`은 `src/services/discord/turn_stop/`이다.

| 전이 | 코드 |
|---|---|
| `ForegroundInit` — 현재 소스와 활동 관측 | `activity/source.rs`의 `Source::current`, `activity/mod.rs`의 `observe_for_stop` |
| `BeginStop` — tmux 초기 허가 또는 Herdr 운영 진입 | `claude_stop_foreground.rs`의 `TmuxForegroundProbe::observe`, `codex_stop_delivery.rs`의 `deliver` |
| `LoseForeground` — 완료·배경 전환·미확인 | `activity/hooks.rs`의 `note_hook`, `activity/transcript.rs`의 `read`, `activity/tools.rs`의 `lease_end`와 `open_non_bash` |
| `ShowProtectedInput`, `HideProtectedInput` — 보호 입력과 캡처 실패 veto | `claude_stop_foreground.rs`의 `ForegroundEvidence::phase`, `claude_stop_pane.rs`의 `veto` |
| `ReplaceExecution` — 소스·nonce·턴·generation 교체 veto | `activity/mod.rs`의 `Snapshot::foreground_matches`와 `Snapshot::same_turn`, `claude_stop_delivery.rs`의 `deliver_claimed_claude_stop` |
| `DecideEscape`, `StopDecided` — 재검증·키 전달·판정 종료 | `claude_stop_foreground.rs`의 `TmuxForegroundProbe::recheck`와 `send_escape`, `codex_stop_delivery.rs`의 `deliver` |

### 운영 진입점 전수표

| 판정 위치 | 전경과 신원 확인 |
|---|---|
| tmux 초기 — `TmuxForegroundProbe::observe` | 현재 transcript와 전경 관측을 대조한다. 세션 stop은 요청의 채널과 파일 신원도 확인한다. Native turn identity가 있으면 다시 읽는다. |
| tmux 전송 직전 — `TmuxForegroundProbe::recheck`와 `send` | composer 잠금 아래 같은 소스·턴의 전경을 다시 읽고 초안·모달을 거절한다. 토큰 generation과 transcript identity 또는 세션의 open turn을 확인한 뒤 관측을 재검증한다. |
| Herdr 운영 — `codex_stop_delivery.rs`의 `deliver` | composer 잠금 아래 nonce와 transcript에 묶인 전경을 읽고 화면 veto를 적용한다. Cancel pin 뒤 transcript, 소스, 관측, holder, 취소 스위치를 확인한다. |

### 호스트 키 계약

| 호스트 | `InteractiveSessionHost::send_keys` |
|---|---|
| tmux | `claude_stop_foreground::send_escape`가 명시적 `Escape`를 전달한다. |
| Herdr | `HerdrHost::send_keys`가 기존 Cancel pin을 소비해 `esc`를 전송한다. 일반 `InteractiveSessionHost::interrupt`는 Ctrl-C를 보낸다. |

### TLC 1.7.4 결과

| 정책 | 위반 | 실행 |
|---|---|---|
| 수정 전 `ClaudeStopForegroundBefore` | `ForegroundStops`, `EscapeNeedsForeground` | 3회, 6.0초 |
| 캡처 실패 허가 `ClaudeStopForegroundBlindRead` | `EscapeRespectsInput` | 1회, 2초 미만 |
| 수정 후 `ClaudeStopForegroundFixed` | 0건. 전경 허가, 전경 필요, 입력 보호(캡처 실패 포함), 동일 실행 규칙 통과 | 1회, 2초 미만 |

역사적 설정 10개도 기존 기대 결과를 충족했다. 수정 전 반례는 ① 줄바꿈된 화면 → 전경 도구가 있는데 거절, ② 전경이 사라지고 배경 작업과 footer만 남음 → Esc 전송이다. 두 표본은 `claude_stop_uses_current_foreground_evidence`에서 훅과 Herdr 전송 요청으로 확인한다.

모델은 완료 뒤 최근 진행 기록이 남은 상태, 동기·비동기 Agent, 임대가 지난 열린 도구를 표본으로 다룬다. 두 Herdr 회귀 시험은 실제 transcript와 훅을 통해 이 표본을 검증한다. 모델은 transcript 파서의 동작을 추상화한다.

재실행은 `TLA2TOOLS=/path/to/tla2tools-1.7.4.jar python3 scripts/ci/statecharts_tlc.py --base 2736c9f49e --head HEAD --jobs 2`로 한다. 도표는 여러 화면과 전경 변화를 같은 전이로 묶는다. 모델은 Esc 전송 결정까지 다룬다.

## #8705 wrapper/FIFO 은퇴 뒤 코드 대응 (화면 veto 제거 전)

TLA와 13개 cfg 기대값은 변경하지 않는다. 역사적 화면 휴리스틱의
재현과 현재 foreground 판정은 별개다. 현재 Claude의 세션 보존 stop은
wrapper에 control line을 쓰지 않는다. 같은 실행의 전경과 보호 입력을
확인한 뒤 호스트 키를 보낸다. 다음 표에서 `activity/`는
`src/services/claude_tui/activity/`, `turn_stop/`과 `commands/`는
`src/services/discord/` 아래다.

| 모델 전이 (ClaudeStop.tla) | 현재 코드 대응 또는 모델의 한계 |
|---|---|
| `HistoryInit`, `Init` (:8–11), `Seen` (:13) | 역사적 초기·불변 변수 설정이다. 현재 관측 시작점은 `activity/source.rs:30`, `activity/mod.rs:514`의 소스와 활동 읽기다. |
| `Submit` (:17), `Start` (:20), `Reply` (:23) | 제공자 입력·생성·출력의 추상 전이. `activity/hooks.rs:77`에서 훅을 관측하고 `activity/transcript.rs:45`에서 transcript를 읽는다. |
| `ToolReturns` (:25), `Metadata` (:28) | 도구 종료와 tail 유형 변화. `activity/tools.rs:31,77`의 훅·프레임 합성과 `activity/transcript.rs:45`의 프레임 판독. |
| `Outgrow` (:31) | 역사적 꼬리 읽기 한도 추상화. 현재 판독 실패·불확실성은 `activity/transcript.rs:45`, `activity/mod.rs:514`의 관측으로 들어온다. 미판독 자체는 Esc 허가가 아니다. |
| `Finish`, `FinishLate` (:34–37) | `activity/mod.rs:52`의 종료 처리와 `activity/transcript.rs:45`의 완료 기록. 화면 갱신과 이 기록은 별도 관측이다. |
| `Stop`, `Next` (:67–72) | 이전 화면 정책의 최종 판정을 보존한 모형. 당시 화면 분류기는 `turn_stop/claude_stop_pane.rs:23`에 있었고 #8081에서 삭제했다. 현재 전달의 권한은 아래 foreground 경계에 있다. |
| `ForegroundInit` (:98), `BeginStop` (:116) | 현재 소스를 읽는 `activity/source.rs:30`, `activity/mod.rs:514`; tmux 초기 `turn_stop/claude_stop_foreground.rs`, Herdr `turn_stop/codex_stop_delivery.rs:701`. |
| `LoseForeground` (:123) | `activity/hooks.rs:77`, `activity/transcript.rs:45`, `activity/tools.rs:112,153`의 종료·임대·열린 호출 판정. |
| `ShowProtectedInput`, `HideProtectedInput` (:129–134) | `turn_stop/claude_stop_foreground.rs:51`, `turn_stop/claude_stop_pane.rs:3`의 capture 실패, 초안 및 모달 veto. |
| `ReplaceExecution` (:139) | `activity/mod.rs:280,301`의 소스·턴 대조, `turn_stop/claude_stop_delivery.rs:12,41`의 토큰/세대와 composer 경계. |
| `DecideEscape`, `StopDecided`, `ForegroundNext` (:144–154) | `turn_stop/claude_stop_foreground.rs`의 `ForegroundEvidence::still_active` 재검증과 `send_escape` 키 전달, Herdr `turn_stop/codex_stop_delivery.rs`의 `deliver` pin 검증·전송. 완료 뒤 후속 정리는 모델 밖이다. |

| 운영 진입점 | 판정·전달 경계 |
|---|---|
| Discord `/stop` | `commands/control.rs:724` 소유자 라우팅 → `commands/stop.rs:101` → `turn_stop/judged_stop.rs:303`; 응답 뒤 Native/Session/Stop 분기는 `commands/stop.rs:53–95`. |
| Discord `!stop` | `commands/text_commands.rs:99` → `commands/text_commands/native_stop.rs:4` → `commands/text_commands.rs:14` → `turn_stop/judged_stop.rs:293,388`. |
| HTTP agent stop | `src/server/routes/domains/runtime.rs:149` → `src/server/routes/agents_stop.rs:4,41–65,103`; Herdr는 `commands/stop.rs:137` → `turn_stop/judged_stop.rs:321`; 일반 경로는 `src/services/turn_lifecycle.rs:71,333`의 큐 보존 stop. |
| HTTP queue cancel / Discord `/cancel-queued` | `src/server/routes/domains/runtime.rs:116` → `src/server/routes/queued_inputs_api.rs:172` → `src/services/discord/health/waiting_inputs.rs:152`; Discord `commands/control.rs`의 `cmd_cancel_queued`. 대기 입력만 대상으로 하며 전경 stop이나 키 전달의 우회로가 아니다. |
| 토큰 없는 관측·세션 stop | `turn_stop/judged_stop.rs` (T3 이전 417–433행) → [T3 이전 owned input stop](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/discord/turn_stop/owned_input_stop.rs#L18-L65) 또는 `session_stop (T3 이전),66`, `turn_stop/mod.rs`의 `stop_active_turn_on` → `turn_stop/claude_stop_delivery.rs (T3 이전 151행),169,186`. 소유 소스와 현재 실행을 대조하며 확정되지 않은 관측은 전달 성공이 아니다. |
| Native/토큰 소유 | `turn_stop/judged_stop.rs:192,211,236` → [T3 이전 native stop](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/discord/turn_stop/native_stop.rs#L353-L382) 또는 `turn_stop/mod.rs` → [T3 이전 Claude 토큰·Native 전달](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/discord/turn_stop/claude_stop_delivery.rs#L133-L148). |
| Herdr holder / late delivery | `turn_stop/codex_stop_delivery.rs:378,388,459,493,568,576,701,808–838`; `src/services/session_host/herdr_host.rs:171`과 `herdr_gate.rs:666`의 pinned 키 전달. |
| 후속 작업 | `commands/stop.rs:203–240` 및 `commands/text_commands.rs:25`. 확인된 publish 뒤 정리, 보존된 대기 입력 재개; stop 키 재전송 경로가 아니다. |

tmux에서 처음 확인한 foreground가 사라지거나 composer 잠금 뒤
소스/턴이 바뀌면 `turn_stop/claude_stop_foreground.rs`에서
전송을 거절한다. 토큰 없는 stop은 열린 턴 재관측 실패도 거절한다
(`turn_stop/claude_stop_delivery.rs` (T3 이전 321–335행)). 전송 오류나 불확실한
호스트 응답은 성공이 아니며 SIGINT로 승격하지 않는다(:342–394).
Herdr는 pin 획득 뒤 소스·턴·holder·cancel switch 중 하나가 바뀌면
pin을 버리고 전송하지 않는다 (`turn_stop/codex_stop_delivery.rs:808–825`).
큐 취소는 별도 경로라 이 거절을 우회할 수 없다.

검증은 기존 13개 TLC 기대값과 함께 하는 편이 안전하다. 호스트 통합
시험에서는 같은 실행에 Esc가 한 번만 전달되고, 실행 교체·초안·모달·
캡처 실패에서는 전달되지 않으며, 큐 취소가 활성 입력이나 보존된
follow-up을 건드리지 않는지 별도로 확인해야 한다.


## #8081 조각 1: 화면을 중단의 권한으로 쓰지 않음

기준 `058dae38be02a80d51adb14df84c1209cb31fae3`, 조각 1 제품 코드 `87fca1741edcd60783393c00385415970c4160b2`. 위 화면 판정과 `EscapeRespectsInput`은 이전 계약을 재현하는 역사적 모델이다. 새 계약은 Claude의 명시적 `/stop`에만 적용한다. 같은 소유 실행의 구조화 활동 `Generating` 또는 `Tool`이 확인되면 화면에 글, 모달이 있거나 캡처가 없더라도 Esc를 보낸다. 이는 일반 입력・설정 명령의 모달 보호까지 없애는 변경이 아니다. 배경 하위 작업만 남았거나 제출 직후, 유휴, 종료, 출처 미확인, 소유 불일치이면 거절한다.

| 모델 전이 | 제품 대응 |
|---|---|
| `StructuredInit`, `StructuredPin` | `claude_stop_foreground.rs` `ForegroundEvidence::observe`, `phase`; `codex_stop_delivery.rs` `deliver`, `stop_restarted`의 소스 및 Cancel pin 확인 |
| `StructuredLose` | `claude_tui/activity`의 완료・도구・전경 상태 재관측 |
| `StructuredReplace` | `source_matches`, `ForegroundEvidence::still_active`의 실행/턴 확인 |
| `StructuredWrite` | 같은 전경 재확인 뒤 `send_escape` (실패하면 `discard_pin`) |

`StopReachesLiveTurn`은 소유가 확인된 전경을 화면으로 거절하지 않는다는 판정, `StructuredEscapeNeedsForeground`와 `StructuredEscapeStaysInExecution`은 Esc가 전경과 같은 소유 실행을 필요로 한다는 판정이다. `StructuredPin`과 `StructuredWrite`를 구분해 pin 사이에 전경을 잃거나 실행이 교체되는 반례를 직접 만든다. 모델의 `owned`는 검증된 현재 소스/턴을 추상화하며 실제 파일 판독, 훅 수신, pin의 물리적 원자성 및 전송 오류의 구현 시험을 대신하지 않는다.

| cfg | 기대 결과 | 반례 또는 규칙 |
|---|---|---|
| `ClaudeStopStructuredBefore` | RED | `StopReachesLiveTurn`: 전경 도구 + 캡처 실패 또는 모달 → 거절 |
| `ClaudeStopStructuredFixed` | GREEN | 위 세 규칙 모두 만족 |
| `ClaudeStopStructuredNoRecheck` | RED | pin 뒤 전경 종료 또는 실행 교체인데도 Esc 전송 |

[구조화 판정 차트](claude-stop-structured.chart.mmd). 역사적 13개 cfg를 유지하고 별도 초기・다음 상태로 새 정책을 검증한다.

TLC 1.7.4 실제 결과: `ClaudeStopStructuredBefore` 1.2초, `ClaudeStopStructuredFixed` 0.6초, `ClaudeStopStructuredNoRecheck` 1.9초로 모두 기대값 일치. 변경 대상 stop cfg만 별도 root에 복사해 `scripts/ci/statecharts_tlc.py --root <stop-only-root> --jobs 2` 실행: Claude 16개(이전 13개 + 신규 3개), Codex stop 9개(이전 5개 + 신규 4개), 총 25/25 PASS, 20.5초, `STEP_RC=0`. Codex 비-stop readiness cfg와 Rust 시험은 실행하지 않았다.

<!-- doc-path-refs: removed claude_stop_pane.rs turn_stop/claude_stop_pane.rs -->
