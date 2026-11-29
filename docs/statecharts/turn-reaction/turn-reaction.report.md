# Input completion reaction on a Claude TUI O channel

Code baseline: `c5d85a1c73d3007dd5e2143ecfb2a666fe510df6`. The model is about one thing: who turns an input message's hourglass into a done mark when a Claude TUI turn ends on an O-owned channel. Turn, inflight and queue transitions are inputs, not outputs.

Two serial turns share one channel. Each is either a user input (it gets an hourglass at start) or a relay-ownership-only continuation note (it gets none). The legacy tmux watcher may attach at any time or never. That is modelled because production shows it attaching at the end offset of an idle channel's first turn.

Actions and their code:
- `Start`: the mailbox turn start and `note_intake_turn_started*`.
- `EndTui`: the native transcript terminator.
- `PathB`: watcher Path B, `tmux_watcher.rs:2262`/`:2271`. It needs the live row and skips relay-ownership-only rows.
- `Finalize`: the row clear. It has two sources and neither marks the input:
  - A native-custody Claude turn: the bridge leaves at `turn_bridge/mod.rs:677-687` before terminal delivery, and `NativeCleanup::drive` (`turn_finalizer/terminal_handler.rs:784`) clears the row.
  - Any other turn: the turn_bridge clear. With `BridgeMarks` it is `delivery_epilogue.rs:335` or `o_pending.rs:121` first.
- `WriterEnd`: the O writer posting the anchor's answer and turn-end unit.
- `PresenceIdle`: a level-polled idle reading, `turn_presence/supervisor.rs:449`, which is published only for an `Idle` reading, `activity.rs:727`.
- `Evict`: the reconciler dropping a finished target, `turn_view_reconciler/store.rs:24-74`.

`Complete` follows `turn_view_reconciler/resolution.rs`:
- A pending target becomes done.
- A done target still in memory is a no-op (`:219-232`).
- Any other target takes the cold terminal path (`:240-276`, `apply.rs:16-33`): every reaction is removed and done is added again. A target that never had an hourglass is in this case too.
- `Guarded` is the proposed complete-only-if-pending call.

Rules:
- `DoneOnce`: at most one done add per input.
- `NoContinuationDone`: a continuation note never shows done.
- `DoneOnlyAfterOwnEnd`: done only after that turn's own native end.
- `HourglassEventuallyClears` (liveness): once a row is cleared, its hourglass eventually goes away.

| cfg | owner | broken (before → after) | counterexample, checked against code |
|---|---|---|---|
| Current | watcher Path B only (the bridge mark is never reached on a native-custody turn) | HourglassEventuallyClears | The row is cleared before Path B reads it, with or without an attached watcher. In the trace, `WriterEnd` also comes after `Finalize`, so the O answer is posted after the row is gone. This matches two production runs. On 2026-11-28 11:20Z the clear came at :35 and the watcher commit at :36. On 2026-11-29 01:31Z the native clear came at :06, the watcher found no row at :08 and the O reply was anchored at :09. Both targets stay pending. |
| BridgeMarks | Path B and the bridge both mark | DoneOnce | Path B completes, the target is evicted, then the bridge's completion runs on an unknown target. The cold path removes done and adds it again. |
| PresenceLast | presence idle completes the last started anchor | HourglassEventuallyClears | Turn 2 starts before a poll sees idle, so turn 1's anchor is never completed. |
| PresenceAllUnguarded | presence idle completes every O-ended anchor, unguarded | DoneOnce | Idle is re-read on every poll. After eviction, each later idle takes the cold path again. |
| PresenceAll | same, guarded | none | — |
| PresenceAllPathBGuarded | guarded presence with Path B still on | none | Guarded completion makes a second owner harmless. |
| WriterEnd | the writer's turn-end post completes its own anchor, guarded | none | — |

How the rules were checked:
- Each config was run with the `statechart` skill (TLC 1.7.4) into `lane-runs/hl-20260925/i8510/sc-out/r2`.
- Each run took a few seconds and reached 176-532 states.
- `turn-reaction.chart.mmd` is the Current chart. `turn-reaction-writer-end.chart.mmd` is the proposed owner.

Not modelled:
- Restart and re-adoption.
- Busy-injection `➕`/`✅` marks.
- Network failure of a reaction call.
- Delivery of the answer body.

These are covered in the design note for #8510, not by this model.
