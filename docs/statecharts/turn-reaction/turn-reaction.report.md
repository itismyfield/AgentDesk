# Input completion reaction on a Claude O channel

Code baseline: `c5d85a1c73d3007dd5e2143ecfb2a666fe510df6` (unchanged at `a52fb0312a`). The model is about one thing: who turns an input message's hourglass into a done mark when a native-custody Claude turn ends on an O-owned channel. Turn, row and queue transitions are inputs, not outputs.

Two serial turns share one channel. Each is either a user input (it gets an hourglass at start) or a relay-ownership-only continuation note (it gets none). The legacy tmux watcher may attach at any time or never.

Actions and their code:
- `Start`: the mailbox turn start, `router/message_handler/intake_turn.rs:1131-1136` and `:1664-1667`.
- `EndTui`: the native transcript terminator.
- `PathB`: watcher Path B, `tmux_watcher.rs:2262-2279`.
  - It reads the live row or its pre-relay copy, so it may also run after the row clear.
- `Record`: the native settlement record, `turn_finalizer/native_completion.rs:24`.
  - It is called live (`turn_finalizer/actor_state.rs:345`) and on restore (`turn_finalizer/native_restore.rs:224`), both before the row CAS.
  - In the `settle` design it captures the O pending entry here.
- `BridgeClear`: the bridge's early neutral clear, `turn_bridge/terminal_outcome_delivery.rs:203-217`.
  - A native-custody turn never reaches it: the bridge leaves at `turn_bridge/mod.rs:677-687`.
  - `BridgeClears` turns it on to check the r2 design and a bridge that would run for this turn.
- `Finalize`: the row clear.
  - On a native-custody turn it is `NativeCleanup::drive`, `turn_finalizer/terminal_handler.rs:784`.
  - With `BridgeMarks` it is the bridge's unguarded done, `delivery_epilogue.rs:335` or `o_pending.rs:121`.
- `Post`: O posts the run's last piece. The r2 `writer_end` owner arms its in-memory completion here.
- `React`: the owner's completion. In `settle` it runs only after `Post`.
- `Restart`: one dcserver restart. Reconciler memory and non-durable work are lost.
- `Evict`: the reconciler dropping a finished target, `turn_view_reconciler/store.rs:24-74`.

`Complete` follows `turn_view_reconciler/resolution.rs`:
- A pending target becomes done.
- A done target still in memory is a no-op.
- Any other target takes the cold terminal path: every reaction is removed and done is added again.
- A guarded call completes only a pending target.

`Clear` leaves a live done target alone. Any other target loses its reactions (`apply.rs:148-165`).

Rules:
- `DoneOnce`: at most one done add per input.
- `NoContinuationDone`: a continuation note never shows done.
- `DoneOnlyAfterOwnEnd`: done only after that turn's own native end.
- `HourglassEventuallyClears` (liveness): once the row is cleared, the hourglass eventually goes away.
- `SuccessfulInputEventuallyDone` (liveness): a user input's final reaction is done and stays done. Every modelled turn is an executed one.

| cfg | owner | broken (before → after) | counterexample, checked against code |
|---|---|---|---|
| Current | watcher Path B only | HourglassEventuallyClears, SuccessfulInputEventuallyDone | With no watcher, nothing completes after the native row clear. This matches production on 2026-11-28 11:20Z and 2026-11-29 01:31Z. |
| WriterEnd | r2: the writer's post, hook in memory | HourglassEventuallyClears, SuccessfulInputEventuallyDone | Review P1-2. O posts, then a restart before the reaction loses the hook. Replay drops Posted work (`tui_o/writer/owed.rs:273-284`, `replay.rs:25-48`). |
| WriterEndBridgeClear | r2 with the bridge's early clear | SuccessfulInputEventuallyDone | Review P1-1, both orders. Turn 1: the clear comes first, so the guarded completion is a no-op. Turn 2: done, evict, then the clear removes done. |
| Settle | native settlement capture, completed after O posts, guarded; Path B guarded; durable | none | — |
| SettleUnguarded | same, settle call unguarded (mutant) | DoneOnce | Path B completes, then a restart drops the in-memory target. The cold settle call removes and re-adds done. |
| SettlePathBUnguarded | same, Path B unguarded (mutant, slice 2 alone) | DoneOnce | Settle completes, then a restart drops the target. The late Path B takes the cold path. |
| SettleNotDurable | same, entry lost at restart (mutant) | HourglassEventuallyClears, SuccessfulInputEventuallyDone | The entry is captured and the row cleared, then a restart. Nothing completes turn 1. |
| SettleBridgeMarks | settle plus a bridge that also clears and marks (r2 BridgeMarks rerun) | DoneOnce | Done, restart, the bridge's clear removes it, then the bridge's unguarded done re-adds it. |

How the rules were checked:
- Each config was run with the `statechart` skill (TLC 1.7.4) into `lane-runs/hl-20260925/i8510/sc-out/r3`.
- Runs took a few seconds each and reached 248-4,302 states.
- `turn-reaction.chart.mmd` is the Current chart. `turn-reaction-writer-end-clear.chart.mmd` is the P1-1 bug paths.
- Settle has 1,418 states, above the chart budget, so it has no chart.

Not modelled:
- Non-native O turns. The bridge runs its own clear then done there, unchanged by this design.
- Cancelled, withdrawn, transferred and operator-released settlements. They capture nothing and never get done.
- Reaction call failure. The entry stays and is retried. Unit tests cover it.
- Watchdog clear, the 7-day intake sweep and joined followers.

These are in the #8510 design note.
