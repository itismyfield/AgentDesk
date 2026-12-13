# Native settlement: Before and After models (native-redesign P1, P2, P3a, P3b1, P4 S1)

Code SHA: Before `4c3b982d0c52e4b3f5da41d3cf768b27ceb566ff`, After `6ffc8d40b392a6d5357ee5b7c3c6d103d5228818`.

`ChannelSettlement.tla` is the central model of the native settlement redesign
(`design-native-redesign` §2.7). The constant `After` picks the structure. `After = FALSE`
is the current code. `After = TRUE` is the redesign: each channel's `ChannelSettlement` owns
its commit and its effect work, keeps one uncommitted candidate per channel, and leaves
NotSent and Abandoned siblings out of the receipt rival set.

The existing native control model leaves out the mutex and the flock
(`native-attribution-control.report.md`), so its GREEN result cannot show anything about
contention between channels. This model adds the two shared points:

- every channel's history commit takes one shared lock (the `Registry` cache Mutex plus the
  `injected_frames.lock` flock) and scans and publishes the whole file while holding it;
- one finalizer actor awaits each native cleanup, including its DB terminal receipt write,
  before it takes the next message.

Channel `c1` (`Stuck`) can stall forever inside its publish/fsync or its DB write. `c2` is
independent of `c1` and also runs `/clear`.

## Rules

| Rule | Kind | Meaning |
|---|---|---|
| `NoCrossChannelIoWait` | invariant | A channel waiting to commit never waits on another channel's stalled publish (R1). |
| `NoCrossChannelDbWait` | invariant | A queued native cleanup never waits on another channel's stalled DB write (R2). |
| `ClearCountKnown` | invariant | `/clear` never answers `count_unknown` because another channel is publishing (i8720). |
| `NoOvertakeUncommitted` | invariant | A channel's next event is not durable before its earlier commit, even while that commit is unconfirmed. |
| `NoNotSentRival` | invariant | A confirmed NoKey sibling never refuses the writer-confirmed attempt's receipt (R3, i8487). |
| `NoFalseInputNotSent` | invariant | No InputNotSent notice is raised for an original a sibling delivered (R3). |
| `IndependentChannelEventuallySettles` | liveness | With `c1` stuck forever and fairness only for the other channels, every commit and cleanup of those channels finishes. |
| `DurableRevisionNeverRegresses` | invariant (`StoreSpec`) | The channel file always holds the highest revision ever renamed onto it, across a crash and a successor store. |
| `NoOldEpochMutation` | invariant (`StoreSpec`) | No candidate of an older owner epoch is renamed over a newer owner's file. |
| `NoSuccessorOpenBeforePriorWorkerJoined` | invariant (`StoreSpec`) | An open store never has a predecessor's candidate still in flight. |
| `NoEpochReuse` | invariant (`StoreSpec`) | No owner gets an epoch an earlier owner of the channel had, even when that owner never committed. |
| `CommittedIsDurable` | invariant (`StoreSpec`) | An open owner's committed revision is never ahead of the file a crash keeps. |

`StoreSpec` (P3a) checks the channel store alone: `Issue` hands one candidate to the I/O worker,
`Rename` publishes it durably, `SyncFail` leaves it visible without a confirmed flush and keeps
the owner from issuing another candidate,
`FailRename` loses it, `Close` drops the store, `Reopen` opens a successor at the visible file's
revision with the file's epoch + 1, and `Crash` (once) closes every store, loses the unrenamed
candidates and the unflushed rename. Before, `Close` unlinks the store without joining its worker
(`registry_purge.rs` in-memory unlink) and `Reopen` only reads; After, `Close` waits for the
worker to join and `Reopen` republishes the file with its new epoch and a confirmed flush first.

## Results (TLC 1.7.4, `scripts/ci/statecharts_tlc.py`)

| Rule | `ChannelSettlementBefore` | `ChannelSettlementAfter` |
|---|---|---|
| `NoCrossChannelIoWait` | RED | GREEN |
| `NoCrossChannelDbWait` | RED | GREEN |
| `ClearCountKnown` | RED | GREEN |
| `NoNotSentRival` | RED | GREEN |
| `NoFalseInputNotSent` | RED | GREEN |
| `NoOvertakeUncommitted` | GREEN | GREEN |
| `IndependentChannelEventuallySettles` | RED | GREEN |

`NoOvertakeUncommitted` holds in both: Before, the same channel's next event waits behind the
shared lock; After, it waits behind its own channel's single uncommitted candidate.
Before the P4 S1 extension, After generated 14,151 states, 3,720 distinct.

| Rule | `ChannelSettlementStoreBefore` | `ChannelSettlementStoreAfter` |
|---|---|---|
| `DurableRevisionNeverRegresses` | RED | GREEN |
| `NoOldEpochMutation` | RED | GREEN |
| `NoSuccessorOpenBeforePriorWorkerJoined` | RED | GREEN |
| `NoEpochReuse` | RED | GREEN |
| `CommittedIsDurable` | RED | GREEN |

StoreAfter: 10,997 states, 2,725 distinct.

### P3b1 migration drain

On 2026-12-13, `scripts/ci/statecharts_tlc.py` ran `check_cfg` with TLC2 2.19
(revision `5a47802`) on `ChannelSettlement.tla` (Git blob
`22508dcfc464e1bbf12c92d5fdfeca87415fadf6`). Both configurations matched
`expected/native-settlement/ChannelSettlement.tsv`.

| Rule | `ChannelSettlementDrainBefore.cfg` | `ChannelSettlementDrainAfter.cfg` |
|---|---|---|
| `NoDebtLost` | GREEN | GREEN |
| `NoNewDrainSource` | RED | GREEN |
| `NoHeldCompletion` | RED | GREEN |
| `FrozenAcrossRestart` | RED | GREEN |
| `NormalInSameSnapshot` | GREEN | GREEN |
| `DrainReachesNormal` | RED | GREEN |

Before took five runs. TLC found three invariant violations, then explored 126 states
(56 distinct) for the remaining invariants and found a counterexample in the liveness run.
After took two runs, one for safety and one for liveness. Each generated 158 states
(88 distinct) from two initial states and exhausted its queue without errors.

The model counts space in units. Attempt 1 starts bound or awaits a frozen source.
Its binding and receipt bring its total cost to four units against a normal cap of three.
If attempt 2 finishes first without sending a key, the remaining snapshot fits today
but cannot fit attempt 1's receipt. `Finish` keeps the original quota of seven units.
If attempt 1 finishes first, attempt 2 can finish within three units. `DrainSettle`
continues after the return to normal, and `DrainReachesNormal` requires every imported
debt to settle under weak fairness for settlement and publication. The Rust tests
`migration_drain_reserves_receipts_and_reopens_without_reminting_quota` and
`migration_drain_binds_unbound_keyed_only_to_a_frozen_source_and_ordinal` cover
serialized byte sizes and source identity across reopen.

### P4 S1 supersession

On 2026-12-13, TLC 1.7.4 checked model blob
`f02f8fd2d83bb034ba548a823d059c2c75503fa4` on GCP. All six configurations
matched `expected/native-settlement/ChannelSettlement.tsv` across 23 runs.
The three After configurations had no violations. The three Before configurations
reproduced their listed counterexamples.

The After model follows an accepted membership receipt through barrier capture, outcome
commit and cleanup. The second row can already belong to another attempt. In that case
only its exact native receipt can supersede the member. An unowned row can be a pending
foreign prompt or a verified interrupt. Only the interrupt supplies a cancellation proof.
The model uses the proof kind for witness identity and a member ending at 1 with a closer
ending at 3. It tries an absent range, the incorrect span `<<0, 3>>` and `<<1, 3>>`.
A native receipt can also carry an absent range.

`TypeOK` checks `EvidencePreserved` in the existing configurations. Both terminal states
must retain the captured barrier, the original cancellation range and the same owners.
The Rust regression `legacy_interrupt_supersession_preserves_barrier_and_cancelled_range`
checks the full witness, stored source identity, missing transcript, forged proofs and
snapshot round trips. `owned_closer_requires_native_receipt_and_preserves_its_cancelled_range`
checks the opposite ownership case. Explicit retirement is outside this boundary.

Paths in this table start at `src/services/`. The phase file is
`turn_orchestrator/native_settlement/phase.rs` and the legacy validator is
`tui_input/human_frame/history/v2/native_barrier.rs`.

| Transition | Rust implementation |
|---|---|
| `Receipt` → `Receipted` | `turn_orchestrator/native_settlement.rs:317–339,359–362` checks and records the row owner. `phase.rs:479–494` retains the membership receipt. |
| `RecordBarrier` → `Barriered` | `native_barrier.rs:105–174` selects live or stored source validation and verifies the interrupt claim. `phase.rs:75–132` constructs the witness and checks ownership at `turn_orchestrator/native_settlement.rs:340`. `phase.rs:495–507` captures the barrier. |
| `CommitSuperseded` → `OutcomeCommitted` | `phase.rs:289–300,400–449` requires the captured proof, checks the foreign span and records the supplied range and barrier. |
| `AckCleanup` → `CleanupDone` | `phase.rs:527–537` carries the receipts, barrier and outcome into the cleaned snapshot. |

## Counterexamples

- R1: `c1` takes the lock (`Lock`) and stalls in fsync (`StallIo`). `c2` arrives and waits in
  `Want` for as long as `c1` is stalled. The `/clear` on `c2` meanwhile gets `ClearBusy` and
  answers `count_unknown`.
- R2: `c1` and `c2` commit and submit their cleanups. The actor takes `c1` and stalls in its DB
  write (`StallDb`). `c2` stays `Queued`.
- R3: the receipt of the writer-confirmed attempt is refused because the NotSent sibling still
  counts as a rival (`collision::rival`). A notice says the input was not sent.

- Late rename: the store of `c` issues candidate 1 and `Close` unlinks it while the worker still
  holds the candidate. The successor reopens at revision 0 with epoch 2, renames its own
  revisions 1 and 2, and then the old worker renames its revision 1 over them.
- Epoch reuse: a store opens at epoch 2 and closes without a commit; the next `Reopen` reads the
  same file and gets epoch 2 again, so an event of the first owner passes the epoch check.
- Unconfirmed promotion: revision 1 is renamed but its flush fails (`SyncFail`); the store
  closes and `Reopen` takes the visible revision 1 as committed while the durable file is still
  revision 0.

## Code mapping

After: `src/services/turn_orchestrator/native_settlement.rs` is not wired into the runtime yet (P6).

| Model (After) | Code |
|---|---|
| per-channel `writing`, one candidate | `ChannelSettlement::apply` refuses `CommitPending` until `commit_ack`/`commit_failed` |
| `Rivals` without NotSent/Abandoned | `rival` keeps only `AttemptPhase::unresolved` siblings |
| `Receipt` accepted | test `not_sent_sibling_never_contests_the_absorbed_attempts_receipt` |
| one fixed result | tests `control_and_result_race_fixes_one_outcome`, `duplicate_receipt_has_one_owner_and_commits_once` |
| `Issue` / `Rename` / `FailRename` | `ChannelStore::apply` hands the format 4 envelope to one `native-settlement-io` thread; `wait_commit` acks or drops the candidate |
| `Close` waits for the join | `Drop for ChannelStore` joins the worker before its `Slot` leaves the open set |
| `Reopen` | `ChannelStore::open` refuses `PredecessorLive`, loads the file, takes epoch + 1 and republishes it; a failed or unconfirmed republish refuses the open |
| `SyncFail` | `critical_publish_status` returns `FlushStatus::SyncFailed`; `wait_commit` keeps the candidate pending, so `apply` refuses `CommitPending` |
| byte budgets (not modelled) | `Budget::admits` holds a Plan over the debt count or `debt_bytes`; `Budget::prune` drops compressible passive over the count or `passive_bytes`; `ChannelStore::apply` refuses `OverBudget` for a growing candidate over `candidate_bytes` |
| P1 regressions | tests `a_reopen_without_a_commit_never_reuses_the_previous_epoch`, `an_unconfirmed_rename_is_not_committed_by_a_reopen`, `the_store_keeps_the_singleton_root_until_its_worker_joined`, `an_admission_over_the_byte_budget_is_held_and_debt_still_settles` |
| `Crash` | tests `a_crash_before_rename_reopens_at_the_last_durable_revision`, `a_successor_opens_only_after_the_late_rename_of_its_predecessor_joined` |

P3b1 paths are relative to `src/services/turn_orchestrator/`. The store and retention
files are under `native_settlement/`.

| Drain transition | Implementation |
|---|---|
| `DrainInit` | `store.rs:240–260` checks the opened snapshot. `native_settlement.rs:95–111` freezes identities and sets the initial quota. |
| `DrainSettle` / `DrainBind` | `native_settlement.rs:113–141` checks the frozen source and ordinal. `native_settlement.rs:298–365` checks the owner and floor and applies the phase transition. |
| `Stage` | `native_settlement.rs:177–223` stages one revision. `store.rs:263–305` encodes the candidate and checks the applicable limit. |
| `Finish` | `retention.rs:103–159` calculates remaining completion space and checks the normal budget. `store.rs:275–296` includes or removes the frozen metadata in that same candidate. |
| `DrainPublish` | `store.rs:118–141,166–183` publishes and confirms the write. `native_settlement.rs:225–235` commits the matching revision. |
| `DrainRestart` | `store.rs:100–102,307–340` reloads the durable state without a pending candidate. `store.rs:249–254` enforces the stored quota on reopen. |

| Model (Before) | Code (at the Before SHA) |
|---|---|
| `Lock` / `Publish` | `Registry::locked` (`history/v2.rs:347–421`): cache Mutex, flock, pending, `refresh`, apply, `prune_due`, `publish` |
| `StallIo` | the publication's parent-directory fsync (`durable_publish::flush_dir`); harness latch `flush_probe::Plan::block` |
| `ClearBusy` | `/clear` native custody admission refused as `native control cache busy` for its retry window (`queue_io.rs` `count_unknown`) |
| `Take` / `DbDone` | `handle_native` awaits `NativeCleanup::drive` (`turn_finalizer/actor_state.rs:406–408`) |
| `StallDb` | `record_native_terminal` → `receipt_settle::settle_terminal` (`terminal_handler.rs:816–818`); harness latch: an open transaction holding the `turns` row |
| `Receipt` | `try_scoped_native_receipt` → `collision::contested` (`native_receipt.rs:84–90`, `collision.rs:59–77`) |
| `Notice` | boot custody InputNotSent notice withdrawn only by `Delivered` (`custody_notice/input_evidence.rs`) |

## Code RED harness

`mod native_redesign_red` in `src/services/discord/turn_finalizer/native_input_tests.rs` replays each trace through
the real paths; every test is `#[ignore = "native-redesign RED — GREEN at P6"]`. P2 adds no
production caller, so they stay ignored until the cutover:

| Trace | Test |
|---|---|
| R1 + `/clear` | `r1_shared_history_publish_latch_of_one_channel_holds_no_other_channel` |
| R2 | `r2_finalizer_db_wait_of_one_channel_holds_no_other_native_settlement_pg` |
| R3 | `r3_not_sent_sibling_never_contests_the_absorbed_attempt_across_restart_pg` |
| cost | `handler_cost_and_latch_are_independent_of_another_channels_passive` |
