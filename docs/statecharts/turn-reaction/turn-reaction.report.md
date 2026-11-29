# Input completion reaction on a Claude O channel

Code baseline: `c5d85a1c73d3007dd5e2143ecfb2a666fe510df6` (product code unchanged at `373800efe3`). The model is about one thing: who turns an input message's hourglass into a done or failed mark when a Claude turn ends on an O-owned channel. Turn, row and queue transitions are inputs, not outputs.

Two serial turns share one channel. Each turn is one of two kinds:
- A user input (it gets an hourglass at start) or a relay-ownership-only continuation note (it gets none).
- A native-custody turn or a watcher-delegated non-native turn. A non-native turn exists only with the watcher relaying it.

Turn 1 may also end in an error, or have a run shape the old manifest cannot prove: joined followers, no output, a session over 64 MiB, or a body after a Stop hook.

Actions and their code:
- `Start`: the mailbox turn start, `router/message_handler/intake_turn.rs:1131-1136` and `:1664-1667`.
- `EndTui`: the transcript terminator.
- `PathB`: watcher Path B, `tmux_watcher.rs:2262-2279`.
  - It reads the live row or its pre-relay copy (`tmux_watcher/path_b_record.rs:53-78`), so it may run after the row clear.
  - With `NativeGuard`, a native turn's reaction is left to its settlement owner.
- `Record`: the durable native settlement before the row CAS.
  - The settlement is `turn_finalizer/native_completion.rs:24`, called from `actor_state.rs:345` and `native_restore.rs:224`.
  - Its owed-work write may fail (`CaptureCanFail`).
- `Recover`: the recovery scan rebuilds owed work from a durable Executed settlement that has no record.
- `BridgeClear` and `Finalize`: as before.
  - A native turn never reaches the bridge's clear (`turn_bridge/mod.rs:677-687`).
  - `BridgeClears` and `BridgeMarks` check designs that would run it.
- `PostPart` and `PostAll`: O posts some, then all, of a native run.
- `React`: the owner's completion. In `settle` it needs `Proved`: the whole run posted, and a proof mode that accepts the run's shape. It marks `failed` for an error run.
- `Rerun`, `RerunEnd` and `RerunDone`: a later episode of turn 1's message owns the same target.
- `Restart`: one dcserver restart.
- `Rollback`: one run of the previous binary's catch-up projection. It consumes a posted entry from a shared pending file.
- `OutsideClear`: the health watchdog (`health/recovery/watchdog_pass.rs:451-459`) or the 7-day intake sweep.
- `Evict`: the reconciler dropping a finished target.

`Complete(t, guarded, mark, ours)` follows `turn_view_reconciler/resolution.rs`:
- A foreign owner is refused.
- A pending target takes the mark.
- A live finished target is a no-op.
- Otherwise a cold terminal removes every reaction and adds the mark again.
- A guarded call changes only a pending target.

Rules:
- Safety:
  - `DoneOnce`: at most one mark add per execution.
  - `NoContinuationDone`
  - `DoneOnlyAfterOwnEnd`
  - `DoneOnlyAfterWholePost`: a native turn's mark only after O posted its whole run.
  - `FailedRunNeverDone`: a native error run is never marked done.
  - `NoMarkAfterOutsideClear`: once someone else removed a native turn's hourglass, nobody re-attaches a mark.
  - `NoForeignEpisodeCompletion`: an older episode never completes a newer episode's hourglass.
- Liveness:
  - `HourglassEventuallyClears`
  - `SuccessfulInputEventuallyDone`: a successful user input ends done and stays done, unless someone else cleared it.

| cfg | owner and change | broken (before → after) | counterexample, checked against code |
|---|---|---|---|
| Current | watcher Path B only | DoneOnlyAfterWholePost, FailedRunNeverDone, HourglassEventuallyClears, SuccessfulInputEventuallyDone | Path B marks a native turn before O posts, and marks an error run done (review d3 P1-3). With no watcher, nothing completes after the native row clear (#8510). |
| WriterEnd | r2: the writer's post, hook in memory | HourglassEventuallyClears, SuccessfulInputEventuallyDone | A restart after O posts loses the hook (d2 P1-2). |
| WriterEndBridgeClear | r2 with the bridge's early clear | SuccessfulInputEventuallyDone | The clear pre-empts or removes done (d2 P1-1). |
| **Settle** | settlement-owned work, separate durable store, recovery, whole-run proof, native guard on Path B, guarded and episode-checked; with restart, capture failure and rollback | none | — |
| **SettleRerun** | same, with a later episode of the same message | none | — |
| **SettleOutsideClear** | same, with a watchdog or sweep clear | none | — |
| SettleUnguarded | settle call unguarded (mutant) | NoMarkAfterOutsideClear | The watchdog clears, then settle's cold path re-attaches done. |
| PathBBeforePosted | no native guard on Path B (mutant, d3 P1-3) | DoneOnce, DoneOnlyAfterWholePost, FailedRunNeverDone | Path B marks before the post and on an error run. Settle then double-marks after an evict. |
| SettleNotDurable | owed work lost at restart, no recovery (mutant) | HourglassEventuallyClears, SuccessfulInputEventuallyDone | — |
| CaptureFailedButFinalized | owed-work write fails, no recovery (mutant, d3 P1-5) | HourglassEventuallyClears, SuccessfulInputEventuallyDone | The settlement is durable, the write fails, the row is cleared, and nothing owes the reaction. |
| RollbackConsumesOwed | work in the shared catch-up pending file, no recovery (mutant, d3 P1-4) | HourglassEventuallyClears, SuccessfulInputEventuallyDone | The rollback's projection consumes the posted entry. |
| ManifestRejectsValidRun | old manifest proof (mutant, d3 P1-1/P1-2) | HourglassEventuallyClears, SuccessfulInputEventuallyDone | A joined, no-output, large or Stop-hook run is never proved. |
| PartialPostCountsAsComplete | proof accepts a partial post (mutant) | DoneOnlyAfterWholePost | — |
| ErrorRunMarkedDone | proof ignores the run's error (mutant) | FailedRunNeverDone | — |
| WrongEpisodePending | no episode check (mutant, d3 P2-1) | NoForeignEpisodeCompletion | The old episode's work completes the new episode's hourglass while it runs. |
| SettleBridgeMarks | settle plus a bridge that clears and marks (mutant) | DoneOnce, DoneOnlyAfterWholePost, FailedRunNeverDone | — |

How the rules were checked:
- Each config was run with the `statechart` skill (TLC 1.7.4) into `lane-runs/hl-20260925/i8510/sc-out/r4b`.
- Settle reached 37,056 states; the two other GREEN configs 8,840 and 9,216.
- `turn-reaction.chart.mmd` shows Current's bug paths. `turn-reaction-writer-end-clear.chart.mmd` shows d2 P1-1.

Not modelled:
- Permanent O posting failure. The work expires with a log, and the hourglass is left to the 7-day sweep.
- Reaction call failure and partial reconciler persistence. The work stays and retries; unit tests cover it.
- Cancelled and other non-Executed settlements. They owe no reaction.
- Non-native bridge-delivered turns, unchanged.
- Joined followers' `➕`.
