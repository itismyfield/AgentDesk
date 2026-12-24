# Readiness wait whose transcript moves once and then stops (#8217)

Design base: `origin/main` fdd44b59c7. Implementation: ddf6590120, on the #8214 review head fc59e1199a (same judgment
files). Rows marked "base" keep the coordinates of the code before the fix; the others are of the implementation.
Model: `ReadinessRequiet.tla`, 18 configs. View: [readiness-requiet.view.mjs](readiness-requiet.view.mjs).
Design: [8217-unproven-stamp-settlement.design.md](../../design/8217-unproven-stamp-settlement.design.md).

#8081 (2026-12-24) removed every pane read before an input, so the model no longer has a pane: the rule
`NoRequietSettleOverBusyPane`, the mutant `IgnoreScreen` and its config are gone. Neither end of the wait can see a turn
that the transcript does not show yet; that is the recorded gap `SettleSeesUnrecordedTurn`. The removed tmux host's
configs are the `Cold*` ones (no restart proof).

`HerdrIdleMeta.tla` (#8214, not on main yet) fixes the transcript tail per config and has no Stamp, no budget and no
settlement, and `ClaudeReadiness.tla`'s `Unproven` reads no Stamp either. This model is the small one that adds them.

## What the model stands for

| Element | Meaning | Code it stands for |
|---|---|---|
| `restarted`, `proof = FALSE` | the daemon restarted; the ledger lost this source's evidence | `readiness/mod.rs:46-51` `Entry::restart` |
| `StartWait`, `moved = FALSE` | the wait's first look keeps the Stamp | `readiness/watched.rs:19-30` `watched`, [T3 이전 wait](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/claude_tui/readiness/wait.rs#L30), `claude/herdr_turn/composer.rs:145` |
| `MetaMoves` (`neutral`) | the idle pane appends session metadata (`ai-title`); the turn state stays Idle | `tui_turn_state.rs:635` (`_ => None`, the walk goes back to the terminal) |
| `MetaMoves` (`marker`) | a lone `permission-mode`; the turn state reads Unknown | `tui_turn_state.rs:630` |
| `Timeout`, `Policy = "Before"` | base: `Watched::unproven` is false once the Stamp differs, so the hold waits | base `readiness/mod.rs:385-389`, `input.rs` (pre-T3 lines 391–399), [base composer L192–L193](https://github.com/itismyfield/AgentDesk/blob/fdd44b59c72ef92bc83ccae81e8890a66eda9d30/src/services/claude/herdr_turn/composer.rs#L192-L193) |
| `held`, `Wake` | the held watch wakes the drive only when its probe reads a proof; an owned channel has no timed wake | `held_watch.rs:62-68`, `watch()` in `readiness/mod.rs`, `herdr_turn/first_input.rs:204-231`, `turn_presence/supervisor.rs:688-695` |
| `Retain`, `Notice` | the no-key settlement and its one notice: the unmoved end is the retained proven-unsent input, the end after windows is a refusal for good ([refused-disposition.report.md](refused-disposition.report.md)) | `input_owner/effect.rs` `run` and `held()`, `queued_head/v2/retained.rs` `retain_not_sent`, `queued_head/v2/refused.rs` `refuse_not_sent`, `input_owner/notice.rs` `owed` and `tell` |
| `requiet`, `WindowEnds`, `Rounds` | the same wait again on a fresh Stamp, at most `Rounds` short windows | `readiness/watched.rs` `WINDOW`, `WINDOWS`, `Watched::expired`, [T3 이전 wait](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/claude_tui/readiness/wait.rs#L51-L56), `src/services/claude/herdr_turn/composer.rs` `when_idle` |
| `turn = "running"`, `"fenced"` | a turn the transcript shows; a pending, continuation or compact fence in the ledger | `Expiry::Waits(Running)`, `Waits(Fenced)` and `open_cause` in `readiness/watched.rs` |
| `turn = "unrecorded"`, `PersonSubmits`, `LateRecord` | a person's Enter whose hook this run lost and whose record is not written yet: nothing shows it | the pane check that once saw it ([`shows_no_turn`](https://github.com/itismyfield/AgentDesk/blob/ddf659012080da2b4598eaa31fcedaf4702c9b66/src/services/claude_tui/readiness/idle.rs)) is deleted |
| `restorable` (Herdr) | the restart proof of the transcript's own end; neutral metadata keeps it, a marker ends it | `observe_restored` in `readiness/mod.rs` |
| `Churn` | metadata keeps arriving in every window | `Watched::expired` counts the windows, then settles |

Not modelled: a later input, Cancel, clear and a new incarnation (they end or replace the held front through paths this
design does not touch, design §2.3), and the composer's draft (nothing reads the pane).

## Results

Plain TLC 1.7.4 after the #8081 change: 18/18 configs match
`docs/statecharts/expected/input-single-path/ReadinessRequiet.tsv`.
Config names below leave out the `ReadinessRequiet` prefix.

| Config | Scenario | Result |
|---|---|---|
| `HerdrOnceBefore` | base code, metadata once, no restart proof | RED `InputEventuallyResolves`: held forever ([chart](readiness-requiet.herdr-before.chart.mmd)) |
| `HerdrOnceFixed` | design, metadata once | GREEN: one window, retained, noticed ([chart](readiness-requiet.herdr-fixed.chart.mmd)) |
| `HerdrRestoredFixed` | design, restart proof, metadata twice, a person may submit | GREEN: delivered, or ended with a notice |
| `ColdUnmovedBefore` | base code, nothing moves | GREEN: the existing unmoved settlement |
| `HerdrRunningFixed` | design, a turn runs while metadata arrives | GREEN: never retained, delivered after the turn ends ([chart](readiness-requiet.running.chart.mmd)) |
| `ColdFencedFixed` | design, a fence is open while metadata arrives | GREEN |
| `HerdrPersonFixed` | design, a person's Enter with no record yet | GREEN: the input still ends once, without a key |
| `HerdrChurnFixed` | design, metadata in every window | GREEN: settles when the windows are spent ([chart](readiness-requiet.churn.chart.mmd)) |
| `ColdOnceStampOnceKeeps` | mutant: a Stamp that differed once keeps the hold | RED `InputEventuallyResolves` |
| `ColdFencedIgnoreRunning` | mutant: the moved branch skips the turn and fence checks | RED `NoSettleOverOpenTurn` |
| `ColdOnceQuietSendsKey` | mutant: a quiet window sends the keys | RED `NoKeyWithoutEvidence` |
| `ColdOnceDeliverSkipsEvidence` | mutant: the ordinary delivery drops its evidence guard | RED `NoKeyWithoutEvidence` |
| `ColdChurnNoRoundCap` | mutant: no bound on the windows | RED `InputEventuallyResolves` |
| `ColdChurnExhaustHolds` | mutant: spent windows hold instead of settling | RED `InputEventuallyResolves` |
| `ColdMarkerBefore`, `ColdMarkerFixed` | a lone `permission-mode` arrives | RED `InputEventuallyResolves` before and after: the Unknown tail is another cause, left open (design §8) |
| `ColdKnownGapBefore`, `ColdKnownGapFixed` | nothing moves, a person's Enter with no record yet | RED `SettleSeesUnrecordedTurn` before and after: the settlement cannot see that turn (no key is sent) |

The charts [before](readiness-requiet.before.chart.mmd) and [fixed](readiness-requiet.fixed.chart.mmd) are the removed tmux host's runs of the first two rows.

Every config checks `TypeOK`, `NoKeyWithoutEvidence`, `NoSettleOverOpenTurn`, `OneEnd`, `RequietIsBounded`, no deadlock,
and the properties `ScenarioReached` and `InputEventuallyResolves` (`queued ~> delivered \/ explained`). The two
KnownGap configs add `SettleSeesUnrecordedTurn`.

## `NoKeyWithoutEvidence` reads the state

The rule was `"key" \notin bad`, and only the `QuietSendsKey` branch ever put `"key"` there, so a delivery that lost
its evidence guard stayed GREEN. It is now `keys = 0 \/ Deliverable`, read from the state; nothing in the model
withdraws the evidence once the input is done.

| Config | Rule before | Rule after |
|---|---|---|
| `ColdOnceDeliverSkipsEvidence` (then a new mutant) | GREEN: `keys = 1` with `proof = FALSE` passes | RED `NoKeyWithoutEvidence` |
| `ColdOnceQuietSendsKey` | RED `NoKeyWithoutEvidence` | RED `NoKeyWithoutEvidence` |
| the others | as in the expected rows | unchanged |

## Counterexample replayed against the code (base coordinates)

Metadata once, base code: restarted → owner input → wait starts (Stamp kept) → the pane appends metadata → the budget ends →
held, and nothing more happens. In the code: `input.rs` (pre-T3 line 375) keeps the Stamp, `readiness/mod.rs:385-389` returns false
for the moved Stamp, `input.rs` (pre-T3 lines 392–399) returns `Held(idle_evidence_pending, unproven = false)`, `effect.rs:184-189`
maps it to `Completion::Held`, `effect.rs:116-117` holds the front, `drive.rs:113-115` starts the held watch, and the
probe (`watch()` in `readiness/mod.rs`) needs `observe()` to be `Some`, which an idle source without new activity never is.
Herdr is the same through [base composer L192–L193](https://github.com/itismyfield/AgentDesk/blob/fdd44b59c72ef92bc83ccae81e8890a66eda9d30/src/services/claude/herdr_turn/composer.rs#L192-L193) and `first_input.rs:232-240`. The existing test
`a_timed_out_hold_tells_an_unmoved_idle_source_from_a_running_turn` (`readiness_tests.rs`) asserted the first half
at base: after one `ai-title` the kept look's `unproven()` was false. It now asserts the windows and their bound.

## What the mutants say about the tests

The model keeps two guards apart: a turn the transcript shows, and a fence the ledger holds (`ColdFencedIgnoreRunning`
is RED only through the fence). `a_timed_out_hold_tells_an_unmoved_idle_source_from_a_running_turn`
(`readiness_tests.rs`) covers the turn, the window bound and a relaunched source. The owner-boundary tests this section
once named, and their busy-pane case, were removed later; no test or code reads a pane for this judgment.
