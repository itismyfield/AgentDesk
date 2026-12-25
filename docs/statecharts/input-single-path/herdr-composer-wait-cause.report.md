# Herdr composer wait cause (#8161 S0)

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

설정은 48개에서 29개로 줄었다. #7651에서 턴 행 되감기 설정 11개를 더 지워 지금은 18개이고, 모두 기대와 같다(TLC 1.7.4). 지운 설정의 표와 설명은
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

## #8441: the row of a start held before its first key (retired)

This part modelled how the in-flight row of a start held before its first key was rewound: policies
`Row` and `Unwind`, the `racer` and `keyed_hold` scenarios, four mutants and 11 configs. #7651 deleted
the row with the old Discord relay, so such a start leaves only the queue owner's held head, which the
`U` configs above cover. The last version is in the
[report before the removal](https://github.com/itismyfield/AgentDesk/blob/f14b651e980aadfe25982efb0bbdfc413c8b7d6e/docs/statecharts/input-single-path/herdr-composer-wait-cause.report.md).
