# Input completion reaction on a Claude O channel

Code baseline: `c5d85a1c73d3007dd5e2143ecfb2a666fe510df6` (product code unchanged at `373800efe3`). The model is about one thing: who turns an input message's hourglass into a done or failed mark when a Claude turn ends on an O-owned channel. Turn, row and queue transitions are inputs, not outputs.

Two serial turns share one channel. Each turn is one of two kinds:
- A user input (it gets an hourglass at start) or a relay-ownership-only continuation note (it gets none).
- A native-custody turn or a watcher-delegated non-native turn. A non-native turn exists only with the watcher relaying it.

Turn 1 may also end in an error, or have a run shape the proof has to accept (`Shapes`):
- `odd`: joined followers, no output, or a session over 64 MiB.
- `soft`: the run's closer is `system/turn_duration` or `system/stop_hook_summary`, with no `result` record.
- `raw`: the closer is the file's last record without a newline, so the capture cursor stops at its start.

Turn 1 may also have been queued one generation before the restart that starts it (`AllowPromote`). Its reaction owner then keeps the queued generation `og`, and its native episode carries the current generation `eg`.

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
  - `Ours` is the guarded call's episode check. Work written at the settlement (`owed`) pins the pending owner and its start attempt. Work rebuilt by the recovery scan (`owedR`) has only the generation rule `GenRule`.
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
| **SettleCloser** | r5: a `soft` or `raw` closer, with restart and capture failure | none | — |
| NativeCloserIgnored | native proof still drops `turn_duration` and `stop_hook_summary` from completion (d4, review d4 P1-1) | HourglassEventuallyClears, SuccessfulInputEventuallyDone | Every real Claude run ends on one of the two, so no run is ever proved. |
| RawCloserRequiresFullCursor | native proof demands the capture cursor past the run's end (d4, review d4 P1-2) | HourglassEventuallyClears, SuccessfulInputEventuallyDone | The cursor never passes a raw closer, so the run is never proved. |
| **SettlePromoted** | r5: a head queued at generation 1 and started after the restart, owner generation ≤ episode generation | none | — |
| PromotedForeignAttempt | owner generation must equal the episode generation (d4) | HourglassEventuallyClears, SuccessfulInputEventuallyDone | Queued at generation 1 → restart → promoted with owner 1 and episode 2 → the work ends as a foreign attempt and the hourglass stays. |
| RecoveredWorkRerun | open gap, not a mutant: recovered work and a later episode of the same message in the same generation (review d4 P2-1) | NoForeignEpisodeCompletion | The capture fails, the recovery scan rebuilds the work without an attempt, the message runs again in the same generation, and the old work completes the new hourglass. |
| SettleBridgeMarks | settle plus a bridge that clears and marks (mutant) | DoneOnce, DoneOnlyAfterWholePost, FailedRunNeverDone | — |

How the rules were checked:
- Each config was run with the `statechart` skill (TLC 1.7.4) into `lane-runs/hl-20260925/i8510/sc-out/r4b`.
- Settle reached 37,056 states; the two other GREEN configs 8,840 and 9,216.
- The r5 delta was checked with `scripts/ci/statecharts_tlc.py` only (22 configs, PASS). The two charts were not drawn again; their paths did not change.
- `turn-reaction.chart.mmd` shows Current's bug paths. `turn-reaction-writer-end-clear.chart.mmd` shows d2 P1-1.

## r5 delta

Three merge-blocking findings on the d4 design are closed here. None changes the owner contract.

1. Native completion (review d4 P1-1).
   - Code facts: a native run closes on its first strict closer (`tui_o/writer/input_facts/native/terminal.rs:8-10`), which for Claude is `result`, `turn_duration` or `stop_hook_summary` (`tui_turn_state/completion_scan.rs:196-213`). The settled range ends at that closer (`tui_o/writer/input_facts/native.rs:646-669`). The manifest drops the last two from completion when it follows the whole frame (`outbound/o_delivery_manifest.rs:559-571`).
   - Rule: in native proof mode the range is already the Executed settlement's range, so reading it to its end (`consumed == end - start`) is completion. `interrupted(value)` only sets `failed`. The early refusal at `:488-496` is off in native mode. Tail mode is unchanged.
   - Consequence: a body written after the closer lies outside the settled range and is not part of this proof. The d4 row "body after a Stop hook" holds only for a body inside the range.
2. Raw closer (review d4 P1-2).
   - Code facts: `captured_through` counts only bytes consumed through a newline (`tui_o/shadow/capture.rs:303-315`); a raw closer keeps the cursor at its start and is proven by `RawWitness` (`native/terminal.rs:106-137`, `within` at `:171-180`).
   - Rule: a normal end needs `captured_through >= end`. A raw end needs the same checks as `RawWitness::seals` on the stored evidence and `captured_through >= raw.tail.through`. The raw closer is read with its real byte range and no newline is assumed; it is end evidence only and never a posted piece. The cursor is not advanced by hand.
3. Promoted queue head (cross review).
   - Code facts: a promoted head starts with its queued generation (`queue_marker.rs:9-15`, `:159-167`), and the reconciler lets a newer generation promote the same `turn_id` from `Queued` to `Pending` (`turn_view_reconciler/resolution.rs:174-178`). The native episode carries the generation that ran it.
   - Rule: the fast path captures the pending target's owner generation and start attempt with the work. The guarded call then requires that exact owner generation, the message's `turn_id`, and the start attempt when both sides have one. Work with nothing captured (the recovery scan) requires `Pending`, the message's `turn_id`, and `owner.generation <= episode.generation`.

The guarded call also keeps these two rules:
- A failed delete of the persisted pending record leaves the target pending in memory and returns a retryable failure, so the retry repeats the same idempotent application and the delete. A terminal target in memory deletes the persisted record before it answers.
- A message that Discord reports gone drops the target and answers as absent.

Review d4 P2 items:
- P2-1 (recovered work has no attempt): open. The fast path is exact. Recovered work is bounded by the generation rule only, as `RecoveredWorkRerun` shows; linking it to one execution needs an identity the settlement does not store. Next slice, first commit.
- P2-2 (store failure disposition): the reconciler half is closed by the delete rule above. The reaction store's half (missing against unreadable, fsync failure after the rename) is the next slice's first commit.
- P2-3 (recovery window by message creation time): next slice, first commit. The settlement has no time field (`tui_input/human_frame/history/v2/native.rs:82-101`), so a window by settlement time changes the registry format.
- P2-4 (custody and generation at real entry points): the generation half is closed by rule 3. The restart report's file-only guard is the activation slice's first commit.
- P2-5 (model abstracts the new contracts): narrowed by the closer shapes, the generation rule and the recovered-work config above. Custody hand-over, the durable proved state and a second restart stay with unit tests in the next two slices.

Not modelled:
- Permanent O posting failure. The work expires with a log, and the hourglass is left to the 7-day sweep.
- Reaction call failure and partial reconciler persistence. The work stays and retries; unit tests cover it.
- Cancelled and other non-Executed settlements. They owe no reaction.
- Non-native bridge-delivered turns, unchanged.
- Joined followers' `➕`.

## Native b2b activation

The same 27 configs ran against the pre-activation checkout `f604cbaae2` and the activation checkout `3e0081367fd29490a5cbbe9734c2c61c40be9dbf`. Both runs matched every checked-in expectation. The old code remains represented by Current and PathBBeforePosted.

| Config | Pre-activation | Activation |
| --- | --- | --- |
| Current | RED with both safety and liveness violations | Same historical RED |
| PathBBeforePosted | RED with DoneOnce, DoneOnlyAfterWholePost and FailedRunNeverDone | Same mutant RED |
| Settle, SettleRerun, SettleOutsideClear | GREEN | GREEN |
| SettleCloser, SettlePromoted | GREEN | GREEN |
| WorkLifecycle | GREEN | GREEN |
| WorkRecoveryTooLate, WorkTombstoneEarlyGc | Expected recovery-window and resurrection violations | Same expected violations |
| WorkLedgerOrFileOnly, WorkEvictsLive | Expected custody and capacity violations | Same expected violations |
| RecoveredWorkRerun | RED with NoForeignEpisodeCompletion | Same open counterexample |

The activation captures work from the authenticated Executed range before the inflight row CAS. The first Claude sweep and every tenth sweep rebuild missing work from the registry. A post or cleanup acknowledgement also wakes the affected channel. A wake can retry an owed posting proof while its polling backoff is active. Reaction application still follows the proved record's backoff and exact pending-owner check.
