# Herdr composer wait cause (#8161 S0)

Model: `HerdrComposerWaitCause.tla`. Code SHA: `a219f6c716` + S0.
Code path: `claude/herdr_turn/composer.rs` `when_idle` → `claude_tui/readiness/watched.rs` `expired`.

## #8081 일반 메시지와 권한·질문 대기

`provider_wait`는 현재 실행의 입력을 허용할 근거가 있는 상태에서 권한 또는 질문 창이 계속 열려 있는 경우다. 모델의 `screen` 값은 시험 조건을 나타낸다. 실제 일반 메시지 경로는 권한이나 질문을 화면에서 식별하지 않는다. 시작 시 신뢰 확인, 안전 일시 정지, 메뉴가 입력을 받는 상태는 계속 보호한다.

| TLC 설정 | 검사 결과 | 관찰한 전이 |
|---|---|---|
| `ProviderWaitBefore` | RED | `Attempt`가 `Modal`로 보류해 `ProviderWaitDoesNotHold`와 `HeldInputDelivers` 위반 |
| `ProviderWaitFixed` | GREEN | 두 초기 조건 모두 창을 닫지 않고 `Attempt`에서 한 번 전송 |
| `MenuFixed` | GREEN | 메뉴가 계속 열려 있으면 키를 보내지 않고 보류 사유를 유지 |

`claude_tui/owner_input.rs`의 `screen_refusal`을 첫 입력과 재시도, 진행 중인 턴의 입력에 함께 적용한다. 자동 입력은 권한·질문 창이 열려 있으면 유휴와 진행 중 모두 보류하고, 창이 닫히면 전달한다. 모델은 사용자 메시지만 다루며 입력 출처를 구분하지 않는다. Codex의 입력 정책은 유지한다. 기존 S0b의 권한 창 사례는 당시 동작을 기록한 것이다.

TLC 1.7.4에서 변경된 모델의 97개 설정이 모두 기대 결과와 일치했다. 이 중 48개는 `HerdrComposerWaitCause` 설정이다. #7651에서 턴 행 되감기 설정 11개를 지워 지금은 37개다.

## #8888 Safety pause

The `session_paused` scenario starts with a proven source and a held front. `DialogShown`
and `DialogDismissed` describe observations of the pane before and after a person's choice.
The before configuration models a pause without the legacy confirmation cues. The fixed
configuration maps that screen to `Modal` and waits for dismissal before waking the front.

Paths below are relative to `src/services/`.

| Transition or entry | Code | Observation or effect |
|---|---|---|
| `DialogShown` | `claude_tui/dialog.rs:9`, `claude_tui/dialog.rs:17` | The capture ends in the `Session paused` panel with the safeguard explanation and current choices. |
| `DialogDismissed` | `claude_tui/dialog.rs:17`, `claude/herdr_turn/first_input.rs:730` | The next capture drops the pause when the panel leaves the pane tail. |
| `Attempt` first key | `claude/herdr_turn/first_input.rs:349`, `claude/herdr_turn/composer.rs:146`, `claude/herdr_turn/composer.rs:179` | The reserved source is held as `WaitCause::Modal` before `send`. |
| `Attempt` after a settled stop | `claude/herdr_turn/composer.rs:178`, `claude/herdr_turn/composer.rs:215` | A screen with the panel cannot take the unread-composer exception. |
| `WatchLook` when the first key was held | `claude/herdr_turn/first_input.rs:390`, `claude/herdr_turn/first_input.rs:697`, `claude/herdr_turn/first_input.rs:731` | The watch uses the same classification including the settled-stop exception. |
| `WatchLook` verdict | `discord/queue_io/input_owner/held_watch.rs:160` | A ready probe wakes the same held front. |
| Shared host read | `session_host/traits.rs:65`, `session_host/herdr_host.rs:359` | The trait reads the visible pane through `capture_screen` and runs the same classifier. |

TLC 1.7.4 matched both configurations.

| Configuration | Invariants | `Resolution` |
|---|---|---|
| `BeforeSessionPaused` | `DialogNamed` and `PausedSendsNoKeys` fail after `DialogShown` → `Attempt`. | Passes because the input is sent under the dialog. |
| `FixedSessionPaused` | `DialogNamed`, `PausedSendsNoKeys` and `PausedWatchHolds` pass. | Passes through `DialogDismissed` → `WatchLook` → `Attempt`. |

The model starts with a readiness proof to exercise the pre-key screen veto. Its pause input
represents the parser's result. The Rust regression checks the text classification and the socket
rig's writes. The provisional pause fixture follows the issue description and Claude Code
2.1.337's renderer labels. The incident capture is still needed for the DoD. Discord notices,
control-key delivery and transcript settlement are separate slices.

## Why
11-19 adk-dash-cc: after the 11:28 restart every Discord input was held as
`Claude composer held before first key: Refused(Unknown)`, 10.2 s after its first key would have gone.
That is the composer's 10 s budget ending on `Expiry::Waits`, which named no branch.
Internal turns ended twice and the hold stayed. The pane, read once (read-only), showed a background
agent's Bash permission dialog where the composer is (design W2).

## Values (from the design entry tables only)
| Variable | Values | Code |
|---|---|---|
| source | ok, none | `Source::current` at the wait's first look |
| fence | none, open | `unread_continuations`/`continuations`, `pending`, `compact_*` |
| screen | empty, unread | `composer_owner` |
| launch | before, this | binding context `created_at` vs daemon `STARTED` |

Actions: `Attempt` (the 10 s budget and its `expired` verdict), `InternalTurnEnd` (task-notification
turn; owner wake; clears no source, fence or dialog), `SourceAppears` (a launch of this run publishes
its source late), `Quiet`.

## Rules
- `KeysNeedProof`, `SettleOnlyCauseless` (invariants).
- `Resolution == <>(queued ∈ {sent, settled})` — the input is eventually sent or settled with its notice.
- `LaunchDelivers == <>(queued = sent)` (launching configs) — S0 never settles a launch of this run.

## Results (TLC 1.7.4, `scripts/ci/statecharts_tlc.py`, 11/11 as expected)
| cfg | broken | meaning |
|---|---|---|
| BeforeSourceNone | Resolution | current code holds a lost source for good |
| FixedSourceNone | - | S0 settles it with the retained notice |
| BeforeFence / FixedFence | Resolution | expected: an open fence still waits (S0 only names it) |
| BeforeUnread / FixedUnread | Resolution | expected: W2 (dialog over composer) still waits; follow-up |
| Before/FixedHealthy | - | |
| Before/FixedLaunching | - | a late source of this run still delivers |
| MutantSettleAnyLaunching | LaunchDelivers | dropping the launch guard settles an input that would deliver |

## S0b: a permission dialog over the composer
Code: `composer.rs` `when_idle` read `composer_owner` before its modal check, so a background agent's
permission prompt that replaces the composer read Unread and waited out the budget (`Waits(Observed)`).
The modal check now runs first and holds at once as `Waits(Modal)`. The held watch already existed:
`first_input.rs` records a probe (empty composer, no modal) that `held_watch.rs` reads every 2 s and that
wakes the drive once; 11-19 14:47 production delivered the 12:10 original that way after the prompt closed.

Added: `screen = dialog`, `DialogShown` (only while held), `DialogDismissed` (wakes unless mutant
`NoRewake`), invariant `DialogNamed` (a front held under a dialog says Modal).

| cfg | broken | meaning |
|---|---|---|
| BeforeDialog | DialogNamed | before: the dialog hold is named an observed wait |
| FixedDialog | - | named Modal; dismissal wakes and delivers |
| BeforeDialogStays | DialogNamed, Resolution | |
| FixedDialogStays | Resolution | expected: a prompt nobody answers keeps the input held |
| MutantNoRewakeDialog | Resolution | without the held-watch wake the dismissed dialog never delivers |

TLC 16/16 as expected.

## Fix 1: dialog structure, unproven dialogs and the tmux caller
Policy `S0b` is the S0b head; `Fixed` is this fix.
- `composer.rs` `dialog_open` holds only for a dialog's structure: a question, numbered choices from
  `1.` and its `Esc to cancel` footer at the bottom with no composer below. A footer alone (an effort
  overlay, an answer that says "Press Esc to cancel") keeps base's screen reading.
- `when_idle` reads the screen on its first look even without a proof, and once more before a budget
  settles; `held_watch` uses the same `dialog_open`. The probe still needs a proof to wake.
- `Watched::settling_lost_source` opts the Herdr first input into settling an older execution's
  missing source; `wait.rs` (tmux warm follow-up) keeps `Waits`.

Added: `screen = overlay`, `proved`, `ProofAppears`, `WatchLook` (the held watch; mutant
`NoRewake` now removes it), and an internal turn end proves the source.

Entry points and the model:

| code | model |
|---|---|
| `composer.rs` `when_idle` first look, `dialog_open` | `Attempt` / `CauseOf` "Modal" |
| `composer.rs` `when_idle` before `expired` | `Attempt` with `proved = FALSE` |
| `first_input.rs` probe (`dialog_open`, proof) | `WatchLook` |
| `held_watch.rs` `LOOK` / `Verdict::Wake` | `WatchLook` `wake' = TRUE` |
| `watched.rs` `expired` NoSource, `settle_lost` | `Settles` with `caller` |
| `wait.rs` `prepare` (tmux) | `caller = "tmux"` |
| `first_input.rs` `before_payload` `modal`, `ingress.rs` `Hold::Dialog` | not modelled: notice text only |

| cfg | broken | meaning |
|---|---|---|
| S0bDialogUnproven | DialogDelivers | S0b never read the screen without a proof; the front settled |
| FixedDialogUnproven | - | held as Modal, delivered once dismissed and proven |
| S0bOverlay | OverlayNotModal, Resolution | S0b took the footer for a dialog and the watch re-woke it forever |
| FixedOverlay | - | the overlay answer screen takes its keys |
| S0bTmuxLost | TmuxKeepsWaits | S0b settled a tmux warm follow-up's lost source |
| FixedTmuxLost | Resolution | expected: tmux keeps waiting as in base |

TLC 22/22 as expected.

## #8128 U: the session's own turn during the wait

11-21 adk-dash-cc: a front held in `Waits(Pending)` saw the session start its own turn (presence
idle→busy). The moved transcript ended `Unproven(Refused)` and the original was dropped with its
notice; the next input ended `Unproven(Retained)` with a resend ask and no retry.

Added: Policy `U`; scenarios `own_moved`, `own_screen`, `own_restart`, `own_stop`, `own_clear`,
`quiet_idle`; variables `own`, `moved`, `restarts`; actions `OwnTurnEnd`, `StopCommand`, `Restart`,
`ClearCommand`; invariant `NoSilentLoss`; properties `OwnDelivers`, `ClearResolves`.

| Transition | Code |
|---|---|
| `Attempt` cause `Refused` (moved, windows spent, screen shows no turn) | `claude_tui/readiness/watched.rs:170` |
| `Attempt` cause `Unproven`/`UnprovenTurn` (unmoved, screen not read) | `watched.rs:159` |
| `Attempt` cause `NoSource` settled for an older launch (`Unproven::Lost`) | `watched.rs:100` |
| U: `OwnTurn` from a moved transcript or a busy screen; held | `claude/herdr_turn/composer.rs` `when_idle` → `own_turn` |
| held front keeps the preparation watch, no retained or refused record | `claude/herdr_turn/first_input.rs:232`, `:273`; `queue_io/input_owner/effect.rs:128` (`hold_not_sent`) |
| `settled` (resend ask) / `refused` | `effect.rs:204-210` → `queued_head/v2/retained.rs:201` / `v2/refused.rs:12` |
| `OwnTurnEnd` wake (turn boundary, held watch) | `queue_io/input_owner/drive.rs:113`, `held_watch.rs:65`; probe `first_input.rs:232-260` |
| `StopCommand` | `discord/commands/stop.rs:191` (pending queue drain) |
| `Restart` | durable owner queue; boot recovery `queue_io/input_owner/recovery.rs:8` |
| `ClearCommand` | `discord/commands/control.rs:546` |

| cfg | Before | U | meaning |
|---|---|---|---|
| BeforeOwnMoved | NoSilentLoss, OwnDelivers | - | the incident: the moved wait is refused for good |
| BeforeOwnScreen | NoSilentLoss, OwnDelivers | - | the incident's next input: retained with a resend ask |
| UOwnMoved / UOwnScreen / UOwnRestart / UOwnStop | - | all hold | held, then delivered once after the turn |
| UOwnClear | - | all hold | `ClearResolves`: delivered or disposed of by /clear |
| UQuietIdle / USourceNone | - | all hold | no own turn: the resend ask stays |
| UOwnMovedNoWake | - | OwnDelivers | without a turn-boundary or watch wake the held front never delivers |
| UOwnMovedMutRefuseMoved | - | NoSilentLoss, OwnDelivers | U without the moved check |
| UOwnScreenMutRetainScreen | - | NoSilentLoss, OwnDelivers | U without the screen check |

TLC 34/34 as expected (`scripts/ci/statecharts_tlc.py --base`).

## #8441: the row of a start held before its first key (retired)

This part modelled how the in-flight row of a start held before its first key was rewound: policies
`Row` and `Unwind`, the `racer` and `keyed_hold` scenarios, four mutants and 11 configs. #7651 deleted
the row with the old Discord relay, so such a start leaves only the queue owner's held head, which the
`U` configs above cover. The last version is in the
[report before the removal](https://github.com/itismyfield/AgentDesk/blob/f14b651e980aadfe25982efb0bbdfc413c8b7d6e/docs/statecharts/input-single-path/herdr-composer-wait-cause.report.md).
