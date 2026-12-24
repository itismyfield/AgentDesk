# Herdr composer wait cause (#8161 S0)
<!-- doc-path-refs: removed src/services/discord/recovery_engine/herdr_row_end.rs -->

Model: `HerdrComposerWaitCause.tla`. Code SHA: `a219f6c716` + S0.
Code path: `claude/herdr_turn/composer.rs` `when_idle` → `claude_tui/readiness/watched.rs` `expired`.

## #8081: 화면 갈래 삭제 (2026-12-24)

Claude에 글을 넣기 전의 대기는 이제 화면을 읽지 않는다. 화면이 있어야만 생기던 갈래를 모델에서 지웠다.
권한 창과 질문 창은 글을 막지 않으며, 그 규칙은 [Claude 입력 신호 모델](claude-input-signal.report.md)이 본다.

| 지운 것 | 지운 까닭 |
|---|---|
| 시나리오 `unread`, `dialog*`, `overlay`, `own_screen`, `session_paused`, `provider_wait`, `menu` | 모두 화면 판독 결과로만 갈리는 경우였다 |
| 정책 `S0b`, `SessionPaused`, `Inject`와 변이 `NoRewake`, `RetainScreen` | 위 시나리오에서만 쓰였다 |
| 변수 `screen`, `dialogs`, `look`, `seconds`, `message`, `edited` | 화면과 창의 상태였다 |

설정은 48개에서 29개로 줄었고 29개 모두 기대와 같다(TLC 1.7.4). 지운 설정의 표와 설명은
[이전 보고서](https://github.com/itismyfield/AgentDesk/blob/830c044c58fca0d95947d68dc61ed277869d5f74/docs/statecharts/input-single-path/herdr-composer-wait-cause.report.md)에 있다.
"Session paused" 창(#8888)은 신호가 없어 더는 알아보지 못한다. 한계는 새 모델의 보고서에 적었다.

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
| launch | before, this | binding context `created_at` vs daemon `STARTED` |

Actions: `Attempt` (the 10 s budget and its `expired` verdict), `InternalTurnEnd` (task-notification
turn; owner wake; clears no source or fence), `SourceAppears` (a launch of this run publishes
its source late), `WatchLook` (the held watch wakes a front whose proof appeared), `Quiet`.

## Rules
- `KeysNeedProof`, `SettleOnlyCauseless` (invariants).
- `Resolution == <>(queued ∈ {sent, settled})` — the input is eventually sent or settled with its notice.
- `LaunchDelivers == <>(queued = sent)` (launching configs) — S0 never settles a launch of this run.

## Results (TLC 1.7.4, `scripts/ci/statecharts_tlc.py`)
| cfg | broken | meaning |
|---|---|---|
| BeforeSourceNone | Resolution | current code holds a lost source for good |
| FixedSourceNone | - | S0 settles it with the retained notice |
| BeforeFence / FixedFence | Resolution | expected: an open fence still waits (S0 only names it) |
| Before/FixedHealthy | - | |
| Before/FixedLaunching | - | a late source of this run still delivers |
| MutantSettleAnyLaunching | LaunchDelivers | dropping the launch guard settles an input that would deliver |

## #8128 U: the session's own turn during the wait

11-21 adk-dash-cc: a front held in `Waits(Pending)` saw the session start its own turn (presence
idle→busy). The moved transcript ended `Unproven(Refused)` and the original was dropped with its
notice; the next input ended `Unproven(Retained)` with a resend ask and no retry.

Added: Policy `U`; scenarios `own_moved`, `own_restart`, `own_stop`, `own_clear`,
`quiet_idle`; variables `own`, `moved`, `restarts`; actions `OwnTurnEnd`, `StopCommand`, `Restart`,
`ClearCommand`; invariant `NoSilentLoss`; properties `OwnDelivers`, `ClearResolves`.

| Transition | Code |
|---|---|
| `Attempt` cause `Refused` (moved, windows spent), `Unproven` (unmoved) and `NoSource` settled for an older launch (`Unproven::Lost`) | `claude_tui/readiness/watched.rs` `expired` |
| U: `OwnTurn` from a moved transcript; held | `claude/herdr_turn/composer.rs` `when_idle` |
| held front keeps the preparation watch, no retained or refused record | `claude/herdr_turn/first_input.rs` `write` → `composer.rs` `retry_screen`; `queue_io/input_owner/effect.rs` (`hold_not_sent`) |
| `settled` (resend ask) / `refused` | `effect.rs:204-210` → `queued_head/v2/retained.rs:201` / `v2/refused.rs:12` |
| `OwnTurnEnd` wake (turn boundary, held watch) | `queue_io/input_owner/drive.rs`, `held_watch.rs`; probe `composer.rs` `retry_screen` |
| `StopCommand` | `discord/commands/stop.rs:191` (pending queue drain) |
| `Restart` | durable owner queue; boot recovery `queue_io/input_owner/recovery.rs:8` |
| `ClearCommand` | `discord/commands/control.rs:546` |

| cfg | Before | U | meaning |
|---|---|---|---|
| BeforeOwnMoved | NoSilentLoss, OwnDelivers | - | the incident: the moved wait is refused for good |
| UOwnMoved / UOwnRestart / UOwnStop | - | all hold | held, then delivered once after the turn |
| UOwnClear | - | all hold | `ClearResolves`: delivered or disposed of by /clear |
| UQuietIdle / USourceNone | - | all hold | no own turn: the resend ask stays |
| UOwnMovedNoWake | - | OwnDelivers | without a turn-boundary or watch wake the held front never delivers |
| UOwnMovedMutRefuseMoved | - | NoSilentLoss, OwnDelivers | U without the moved check |

## #8441: the inflight row of a start held before its first key

11-26: an AgentDesk start met a composer a person had just made Running (terminal input 0.24 s after
the start). The first input ended held before its first key, but its durable inflight row stayed
with a recorded Herdr turn start. No key followed that start, so the row's own end is never proven
and watcher and finalizer keep it. Every later idle gap restarted the same front and
`foreign_row::admit` refused it over its own earlier row (6 refusals in 13 min, never delivered).
Model code SHA: `c28732c52c06a73515c15a6895b331661dc62180`. A design contract check, not a test of
the code; the restart counterexample is not replayed against a restarted daemon.

Added: policies `Row` (U with the attempt's row modeled as main keeps it) and `Unwind` (the fix);
scenarios `racer`, `racer_restart`, `keyed_hold`; variables `row`, `sends`, `racers`, `blocked`,
`rewound`, `lost`; actions `RacerTurnStarts`, `OwnRowEnds`, `CrashMidAttempt`, and the
`FirstKeyHeld` rewind inside the held branch of `Attempt`; invariants `RetryNotRefusedByUntouched`,
`TouchedRowKept`, `NoAnswerLost`, `AtMostOnce`; property `HeldInputDelivers`; mutants `NoUnwind`,
`UnwindTouched`. `row` stays `none` in the earlier configs.

| Model | Code |
|---|---|
| `row = "untouched"`: the attempt ended Unsubmitted and FinishedUntouched, token still in this process | `provider/herdr_before_start.rs` `claude_observed_input`, `finish_input` |
| `row = "touched"`: Submitted or Unknown, or text typed without Enter | same; `claude/herdr_turn/first_input.rs` `herdr_input_hold_pending` |
| `row = "orphan"`: a row of an earlier daemon run, no token here | `recovery_engine/herdr_row_end.rs` `held_at_restore` |
| `Attempt` refused over a row (`blocked`) | `router/message_handler/foreign_row.rs` `admit` |
| `FirstKeyHeld` (`Rewinds("untouched")`) | `provider_dispatch/start_failure/herdr_unsent_unwind.rs` `unwind`, called from `Failure::finish` |
| an untouched row no path ends | `inflight/herdr_turn_evidence.rs` `own_terminal`; `turn_finalizer/cleanup/terminal_release.rs` (removed), [T3 이전 terminal commit epilogue](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/discord/tmux_watcher/terminal_commit_epilogue.rs) |
| `RacerTurnStarts` | a person's terminal input or a task-notification turn; composer Running at `claude/herdr_turn/composer.rs` |
| `OwnTurnEnd` wake for a racer | `queue_io/input_owner/drive.rs`, `held_watch.rs` |
| `OwnRowEnds` | the row's own terminal: watcher terminal commit, bridge epilogue |

| cfg | Row (main) | Unwind (fix) | meaning |
|---|---|---|---|
| RowRacer / UnwindRacer | RetryNotRefusedByUntouched, HeldInputDelivers | - | the incident: after one racer the front is refused for good; with the rewind it is delivered once in the next idle gap |
| RowKeyedHold / UnwindKeyedHold | - | - | a row whose key may have reached the pane stays and ends on its own terminal |
| RowRacerRestart / UnwindRacerRestart | RetryNotRefusedByUntouched, HeldInputDelivers | HeldInputDelivers | a daemon death mid-attempt leaves a row no token proves untouched; the fix does not cover it (hold cap backstop, #8430) |
| UnwindRacerMutNoUnwind | | RetryNotRefusedByUntouched, HeldInputDelivers | the fix without its rewind is main |
| UnwindKeyedHoldMutUnwindTouched | | TouchedRowKept, NoAnswerLost, AtMostOnce | a rewind that skips the Untouched check drops an answering row and lets the front send twice |

`AtMostOnce` in the last row shows the row's part only; the #8201 input hold is a second guard
outside this model.

### #8441 review fix: the exit order and the native producer's cleanup

Review of the first fixed head found two paths the atomic `FirstKeyHeld` hid. The native producer
unwinds a pre-key attempt itself and cancels its token as cleanup (`Producer::unwind`), which the
exit read as a stop, so it skipped the rewind. And the launch hook answered the owner as soon as its
reserve had spent the claim, before the exit rewound the row (`Failure::guard_reply`).

The held attempt now ends in two steps: `Attempt` (the producer returns) and `FinishUnwind` (the
exit rewinds the untouched row, then answers the owner); the owner retries only once answered
(`answer`, `unwinding`). Scenario `racer_native` adds the native producer; mutants `CleanupAsStop`
and `EarlyReply` are the first fixed head. Invariant `AnsweredAfterExit`: the owner hears a refusal
only after that attempt's exit ran.

| Model | Code |
|---|---|
| `FinishUnwind` | `provider_dispatch/start_failure.rs` `Failure::finish` → `start_failure/herdr_unsent_unwind.rs`, then `owner_input.rs` `execute_front`'s last reply |
| a cleanup cancel is no stop (`racer_native` without `CleanupAsStop`) | `Failure::finish`: a cancel with completion cleanup and no published cause; `/stop` publishes one (`provider/cancel_watchdog.rs`) |
| the owner waits for the answer (`answer # "pending"`) | `Failure::guard_reply` holds a refusal whose token shows no key reached the pane |

| cfg | first fixed head (mutant) | fix |
|---|---|---|
| UnwindRacerNativeMutCleanupAsStop / UnwindRacerNative | RetryNotRefusedByUntouched, HeldInputDelivers | - |
| UnwindRacerMutEarlyReply / UnwindRacer | AnsweredAfterExit, RetryNotRefusedByUntouched | - |

TLC 29/29 as expected (`scripts/ci/statecharts_tlc.py`).

<!-- doc-path-refs: removed provider_dispatch/start_failure/herdr_unsent_unwind.rs start_failure/herdr_unsent_unwind.rs -->
